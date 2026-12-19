"""Trains a YOLOX detector on one dataset folder and exports it to ONNX.

Usage: train.py config.json. Progress goes to stdout as "@sc {json}" lines.
"""

import json
import math
import os
import random
import sys
import threading
import traceback

os.environ.setdefault("PYTORCH_ENABLE_MPS_FALLBACK", "1")


def emit(event, **fields):
    print("@sc " + json.dumps({"event": event, **fields}), flush=True)


def watch_parent():
    """The app holds stdin open. Its end means the app is gone."""
    def read():
        try:
            while os.read(0, 4096):
                pass
        finally:
            os._exit(1)

    def peek():
        # A pending read on a pipe can hang DLL loading on Windows: only look.
        import ctypes
        import msvcrt
        import time

        pipe = ctypes.c_void_p(msvcrt.get_osfhandle(0))
        while ctypes.windll.kernel32.PeekNamedPipe(pipe, None, 0, None, None, None):
            time.sleep(1)
        os._exit(1)

    threading.Thread(target=peek if os.name == "nt" else read, daemon=True).start()


class Stop(Exception):
    pass


def shim_mps(torch):
    """YOLOX converts with names like "torch.mps.FloatTensor", which torch refuses."""
    kinds = {
        "FloatTensor": torch.float32,
        "HalfTensor": torch.float16,
        "LongTensor": torch.int64,
        "BoolTensor": torch.bool,
    }
    original = torch.Tensor.type

    def convert(self, dtype=None, non_blocking=False):
        if isinstance(dtype, str) and dtype.startswith("torch.mps."):
            return self.to("mps", kinds[dtype.rsplit(".", 1)[1]])
        if dtype is None:
            return original(self)
        return original(self, dtype, non_blocking)

    torch.Tensor.type = convert


def read_dataset(folder, np, cv2, side):
    with open(os.path.join(folder, "annotations.json"), encoding="utf-8") as f:
        coco = json.load(f)
    categories = sorted(coco["categories"], key=lambda c: c["id"])
    classes = {c["id"]: i for i, c in enumerate(categories)}
    boxes = {}
    for a in coco["annotations"]:
        x, y, w, h = a["bbox"]
        boxes.setdefault(a["image_id"], []).append([x, y, x + w, y + h, classes[a["category_id"]]])
    frames = []
    for image in coco["images"]:
        path = os.path.join(folder, "images", image["file_name"])
        # imread cannot open non-ASCII paths on Windows.
        data = cv2.imdecode(np.fromfile(path, np.uint8), cv2.IMREAD_COLOR)
        if data is None:
            raise Stop(f"cannot read {image['file_name']}")
        r = min(side / data.shape[0], side / data.shape[1])
        data = cv2.resize(data, (max(1, int(data.shape[1] * r)), max(1, int(data.shape[0] * r))))
        labels = np.array(boxes.get(image["id"], []), dtype=np.float64).reshape(-1, 5)
        labels[:, :4] *= r
        frames.append((data, labels))
    return frames, len(categories)


def split(frames):
    """Every tenth labelled frame is held out once there are ten."""
    labelled = [i for i, (_, boxes) in enumerate(frames) if len(boxes)]
    held = set(labelled[9::10]) if len(labelled) >= 10 else set()
    train = [f for i, f in enumerate(frames) if i not in held]
    return train, [frames[i] for i in sorted(held)]


class Frames:
    """What YOLOX's mosaic wrapper reads."""

    def __init__(self, frames, side):
        self.frames = frames
        self.input_dim = (side, side)

    def __len__(self):
        return len(self.frames)

    def load_anno(self, i):
        return self.frames[i][1]

    def pull_item(self, i):
        image, labels = self.frames[i]
        return image.copy(), labels.copy(), image.shape[:2], i


def build(torch, config, classes):
    from yolox.models import YOLOPAFPN, YOLOX, YOLOXHead

    channels = [256, 512, 1024]
    depth, width, depthwise = config["depth"], config["width"], config["depthwise"]
    model = YOLOX(
        YOLOPAFPN(depth, width, in_channels=channels, depthwise=depthwise),
        YOLOXHead(classes, width, in_channels=channels, depthwise=depthwise),
    )
    for m in model.modules():
        if isinstance(m, torch.nn.BatchNorm2d):
            m.eps, m.momentum = 1e-3, 0.03
    model.head.initialize_biases(1e-2)
    if config["weights"]:
        saved = torch.load(config["weights"], map_location="cpu", weights_only=True)["model"]
        own = model.state_dict()
        # The class layers differ from COCO's and keep their fresh values.
        model.load_state_dict(
            {k: v for k, v in saved.items() if k in own and own[k].shape == v.shape},
            strict=False,
        )
    return model


def optimizer(torch, model, lr):
    plain, decayed = [], []
    for p in model.parameters():
        (decayed if p.ndim > 1 else plain).append(p)
    return torch.optim.SGD(
        [{"params": plain}, {"params": decayed, "weight_decay": 5e-4}],
        lr=lr,
        momentum=0.9,
        nesterov=True,
    )


def rate(step, total, base):
    warmup = max(1, min(total // 10, 1000))
    if step < warmup:
        return base * ((step + 1) / warmup) ** 2
    done = (step - warmup) / max(1, total - warmup)
    return base * (0.05 + 0.95 * 0.5 * (1 + math.cos(math.pi * done)))


def ap50(torch, model, frames, classes, side):
    from pycocotools.coco import COCO
    from pycocotools.cocoeval import COCOeval
    from yolox.data.data_augment import ValTransform
    from yolox.utils import postprocess

    prepare = ValTransform()
    truth = {"images": [], "annotations": [], "categories": [{"id": i} for i in range(classes)]}
    found = []
    model.head.decode_in_inference = True
    for n, (image, labels) in enumerate(frames, 1):
        truth["images"].append({"id": n})
        for x1, y1, x2, y2, c in labels.tolist():
            truth["annotations"].append({
                "id": len(truth["annotations"]) + 1,
                "image_id": n,
                "category_id": int(c),
                "bbox": [x1, y1, x2 - x1, y2 - y1],
                "area": (x2 - x1) * (y2 - y1),
                "iscrowd": 0,
            })
        data, _ = prepare(image, None, (side, side))
        with torch.no_grad():
            out = postprocess(model(torch.from_numpy(data)[None].float()), classes, 0.01, 0.65)[0]
        if out is None:
            continue
        for x1, y1, x2, y2, objectness, score, c in out.tolist():
            found.append({
                "image_id": n,
                "category_id": int(c),
                "bbox": [x1, y1, x2 - x1, y2 - y1],
                "score": objectness * score,
            })
    if not found:
        return 0.0
    coco = COCO()
    coco.dataset = truth
    coco.createIndex()
    result = COCOeval(coco, coco.loadRes(found), "bbox")
    result.evaluate()
    result.accumulate()
    result.summarize()
    return max(0.0, float(result.stats[1]))


def run(config):
    sys.path.insert(0, config["yolox"])
    import cv2
    import numpy as np
    import torch

    if torch.cuda.is_available():
        device = "cuda"
    elif torch.backends.mps.is_available():
        device = "mps"
        shim_mps(torch)
    else:
        device = "cpu"
    emit("device", name=device)

    from yolox.data.data_augment import TrainTransform
    from yolox.data.datasets.mosaicdetection import MosaicDetection
    from yolox.utils import ModelEMA

    random.seed(0)
    np.random.seed(0)
    torch.manual_seed(0)

    side, batch, epochs = config["input"], config["batch"], config["epochs"]
    frames, classes = read_dataset(config["dataset"], np, cv2, side)
    train, held = split(frames)
    data = MosaicDetection(
        Frames(train, side),
        (side, side),
        preproc=TrainTransform(max_labels=120),
        mosaic_scale=(0.5, 1.5),
        enable_mixup=False,
    )

    model = build(torch, config, classes).to(device).train()
    # A handful of frames still gets a useful number of steps.
    iters = max(10, math.ceil(len(train) / batch))
    total = iters * epochs
    base = 0.01 / 64 * batch
    if not config["weights"]:
        base = max(base, 0.01 / 8)
    sgd = optimizer(torch, model, base)
    ema = ModelEMA(model, 0.9998)
    plain_from = epochs - max(1, round(epochs * 0.15))

    order, step = [], 0
    for epoch in range(epochs):
        if epoch == plain_from:
            data.enable_mosaic = False
            model.head.use_l1 = True
        for i in range(iters):
            while len(order) < batch:
                order += random.sample(range(len(train)), len(train))
            picked, order = order[:batch], order[batch:]
            items = [data[n] for n in picked]
            images = torch.from_numpy(np.stack([item[0] for item in items])).to(device)
            targets = torch.from_numpy(np.stack([item[1] for item in items])).to(device)
            for group in sgd.param_groups:
                group["lr"] = rate(step, total, base)
            loss = model(images, targets)["total_loss"]
            value = float(loss.detach())
            if not math.isfinite(value):
                raise Stop("the loss is no longer a number")
            sgd.zero_grad()
            loss.backward()
            sgd.step()
            ema.update(model)
            step += 1
            emit("progress", epoch=epoch + 1, epochs=epochs, iter=i + 1, iters=iters,
                 loss=round(value, 4))

    final = ema.ema.cpu().eval()
    torch.save({"model": final.state_dict()}, os.path.join(config["out"], "last.pth"))
    checked = held or [f for f in train if len(f[1])][:50]
    emit("ap50", value=ap50(torch, final, checked, classes, side), heldout=bool(held))

    emit("export")
    final.head.decode_in_inference = False
    torch.onnx.export(
        final,
        torch.zeros(1, 3, side, side),
        os.path.join(config["out"], "model.onnx"),
        opset_version=13,
        input_names=["images"],
        output_names=["output"],
        dynamo=False,
    )


def main():
    watch_parent()
    try:
        with open(sys.argv[1], encoding="utf-8") as f:
            config = json.load(f)
        os.makedirs(config["out"], exist_ok=True)
        run(config)
    except Exception as e:
        traceback.print_exc()
        emit("error", message=str(e) or type(e).__name__)
        sys.stdout.flush()
        os._exit(1)
    emit("done")
    sys.stdout.flush()
    # The stdin watcher is blocked in a read; do not wait for it.
    os._exit(0)


if __name__ == "__main__":
    main()
