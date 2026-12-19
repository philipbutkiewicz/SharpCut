# Model format

A model is a folder with two files, the spec and the network:

```
manifest.toml
model.onnx
```

**Install .onnx** takes such a folder (either file), or a bare `.onnx` file. SharpCut copies the model into `<data dir>/SharpCut/models/<id>/`, where `<id>` is `name` and `version` lowercased, with every other character run replaced by `-`.

## Bare `.onnx` files

A manifest (the model spec) is drafted from the model and shown for correction before anything is installed. **Test on current frame** runs the spec as edited on the frame under the playhead. **Edit** reopens it; **Export spec** and **Import spec** move `manifest.toml` alone. A model whose outputs fit no draft still opens for setup. `<name>.onnx` beside an unrelated `manifest.toml` is treated as bare; `model.onnx` beside one uses it.

| Read from | Used for |
| --- | --- |
| Input shape, else the `imgsz` metadata, else 640 (asked) | `input.width`, `input.height` |
| `names` metadata, else numbered (asked) | `classes` |
| Output shapes and names | `output` |

| Output shapes | Draft |
| --- | --- |
| `[1, cells, 5 + classes]` | `yolox`, or `yolox-decoded` if the sizes are already pixels (BGR, 0 to 255) |
| `[1, 3 * cells, 5 + classes]` | `yolox-decoded` (YOLOv5/v7: RGB, 0 to 1) |
| `[1, N, 6]`, N up to 1000 | `xyxy-score-class` |
| `[1, 4 + classes, N]` | `yolov8` |
| `[1, N, columns]` and `[1, N, 4]`, N up to 1000 or `logits`, `pred_boxes` | `detr` |
| The same otherwise | `ssd` |
| `[1, columns]` or `[1, columns, 1, 1]` | `classify` |

`cells` is the grid of strides 8, 16 and 32. The input must be one `float32` `[1, 3, H, W]` tensor. `detr`, `ssd` and `classify` are drafted as stretched RGB from 0 to 1; check `mean` and `std`, which are not in the file.

## manifest.toml

A detector of road signs, DETR style:

```toml
format = 1
name = "Road signs"
version = "2"
task = "detect"
classes = ["stop", "yield", "speed limit"]

[input]
width = 640
height = 640
resize = "stretch"
channels = "rgb"
scale = 0.003921569
mean = [0.485, 0.456, 0.406]
std = [0.229, 0.224, 0.225]

[output]
layout = "detr"
scores = "softmax"
background = "last"

[thresholds]
confidence = 0.5
iou = 0.45
```

| Key | Required | Meaning |
| --- | --- | --- |
| `format` | yes | `1` |
| `name`, `version` | yes | Shown in the app; together they identify the model. At least one letter or digit. |
| `licence` | no | SPDX expression of the weights, e.g. `Apache-2.0` |
| `task` | yes | `"detect"` |
| `classes` | yes | Class names in output order, without a background column |
| `source` | no | Where the model came from |
| `sha256` | no | Hex SHA-256 of `model.onnx`. Checked on import and by Verify; added on import if absent. |
| `input.width`, `input.height` | yes | Network input; for `yolox`, multiples of the largest stride |
| `input.resize` | no | `"letterbox"` (default): aspect ratio kept, at the top left, the rest `pad`. `"stretch"`. |
| `input.channels` | no | `"bgr"` (default) or `"rgb"` |
| `input.scale`, `input.mean`, `input.std` | no | `(pixel * scale - mean) / std`, pixels 0 to 255, `mean` and `std` in `channels` order. Defaults 1, 0, 1. |
| `input.pad` | no | Fill value of the letterbox, default 114 |
| `output.layout` | no | See [Tensors](#tensors), default `"yolox"` |
| `output.strides` | no | `yolox` only, default `[8, 16, 32]` |
| `output.scores` | no | `"probability"`, `"sigmoid"` or `"softmax"`. Default `softmax` for `detr` and `classify`, `probability` for `ssd`. |
| `output.background` | no | Score column meaning no object: `"none"`, `"first"` or `"last"`. Default `last` for softmax `detr`, `first` for `ssd`, else `none`. |
| `output.boxes` | no | `detr`, `ssd`: `"cxcywh"` (default for `detr`) or `"xyxy"` (default for `ssd`) |
| `output.normalized` | no | `detr`, `ssd`: boxes are fractions of the input (default) or input pixels |
| `output.scores_name`, `output.boxes_name` | no | `detr`, `ssd`: output tensor names. Default: boxes is the four-wide one (preferring a name with `box`). |
| `thresholds.confidence`, `thresholds.iou` | no | Defaults 0.4 and 0.45: lowest score kept, overlap above which the weaker box of a class is dropped |

Unknown keys are ignored. `output.scores`, `background`, `boxes` and `normalized` do not apply to the YOLO layouts.

## Tensors

Input: one `float32` tensor `[1, 3, height, width]`, the picture with square pixels and rotation applied, resized as `input.resize` says.

Outputs are `float32`. The YOLO layouts read the first output, with scores already probabilities:

- `yolox`, `yolox-decoded`: `[1, N, 5 + classes]`, rows `x, y, w, h, objectness, class scores`. A detection scores `objectness * class score`.
- `yolox`: `N` is the sum over `strides`, in order, of `(height / s) * (width / s)`, rows then columns. Box values are relative to the grid, as in the official ONNX export (`decode_in_inference = False`): centre `(x + column) * s`, `(y + row) * s`; size `exp(w) * s`, `exp(h) * s`.
- `yolox-decoded`: any `N`; centre and size are in input pixels.
- `yolov8`: `[1, 4 + classes, N]`, columns `x, y, w, h, class scores`, centre and size in input pixels. No objectness.
- `xyxy-score-class`: `[1, N, 6]`, rows `x0, y0, x1, y1, score, class` in input pixels, suppression already done.

The others (`columns` is `classes`, plus one if there is a background):

- `detr`, `ssd`: scores `[1, N, columns]` and boxes `[1, N, 4]`. Boxes must be decoded in the graph: anchors are not applied. Each row gives its best class; overlaps are suppressed.
- `classify`: `[1, columns]` or `[1, columns, 1, 1]`. Every class at or above the confidence marks the whole frame.

Classes left unticked in **Detect Objects** are remembered in `excluded.txt` beside the model.

Weights may be embedded or in external files; external files are not copied, so embed them.
