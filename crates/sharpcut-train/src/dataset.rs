//! A folder with `annotations.json` (COCO) and `images/`.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE: &str = "annotations.json";
const MIN_BOX: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BBox {
    pub class: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub file: String,
    pub width: u32,
    pub height: u32,
    pub boxes: Vec<BBox>,
}

#[derive(Debug)]
pub enum DatasetError {
    Io(io::Error),
    Unreadable,
    BadName,
    BadBox,
}

impl From<io::Error> for DatasetError {
    fn from(e: io::Error) -> DatasetError {
        DatasetError::Io(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotReady {
    NoClasses,
    NoBoxes,
}

#[derive(Serialize, Deserialize)]
struct Coco {
    images: Vec<CocoImage>,
    annotations: Vec<CocoBox>,
    categories: Vec<Category>,
}

#[derive(Serialize, Deserialize)]
struct CocoImage {
    id: u64,
    file_name: String,
    width: u32,
    height: u32,
}

#[derive(Serialize, Deserialize)]
struct CocoBox {
    id: u64,
    image_id: u64,
    category_id: u64,
    bbox: [f32; 4],
    #[serde(default)]
    area: f32,
    #[serde(default)]
    iscrowd: u8,
}

#[derive(Serialize, Deserialize)]
struct Category {
    id: u64,
    name: String,
}

#[derive(Debug)]
pub struct Dataset {
    dir: PathBuf,
    classes: Vec<String>,
    frames: Vec<Frame>,
    /// The file holds more than `save` writes back.
    foreign: bool,
}

/// Anything another tool wrote that a save would drop.
fn holds_more(text: &str) -> bool {
    use serde_json::Value;
    let known = |v: &Value, keys: &[&str]| {
        v.as_object()
            .is_some_and(|o| o.keys().all(|k| keys.contains(&k.as_str())))
    };
    let Ok(all) = serde_json::from_str::<Value>(text) else {
        return true;
    };
    let each = |key: &str, keys: &[&str]| {
        all[key]
            .as_array()
            .is_some_and(|a| a.iter().all(|v| known(v, keys)))
    };
    !(known(&all, &["images", "annotations", "categories"])
        && each("images", &["id", "file_name", "width", "height"])
        && each(
            "annotations",
            &["id", "image_id", "category_id", "bbox", "area", "iscrowd"],
        )
        && each("categories", &["id", "name"])
        && all["annotations"]
            .as_array()
            .is_some_and(|a| a.iter().all(|v| v["iscrowd"].as_u64().unwrap_or(0) == 0)))
}

fn plain(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
}

impl Dataset {
    /// A folder without the file is an empty dataset.
    pub fn open(dir: &Path) -> Result<Dataset, DatasetError> {
        let mut d = Dataset {
            dir: dir.to_owned(),
            classes: Vec::new(),
            frames: Vec::new(),
            foreign: false,
        };
        let text = match fs::read_to_string(dir.join(FILE)) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(d),
            Err(e) => return Err(e.into()),
        };
        let mut coco: Coco = serde_json::from_str(&text).map_err(|_| DatasetError::Unreadable)?;
        d.foreign = holds_more(&text);
        coco.categories.sort_by_key(|c| c.id);
        let classes: HashMap<u64, usize> = coco
            .categories
            .iter()
            .enumerate()
            .map(|(i, c)| (c.id, i))
            .collect();
        d.classes = coco.categories.into_iter().map(|c| c.name).collect();
        let mut at = HashMap::new();
        for image in coco.images {
            if !plain(&image.file_name) {
                return Err(DatasetError::Unreadable);
            }
            at.insert(image.id, d.frames.len());
            d.frames.push(Frame {
                file: image.file_name,
                width: image.width,
                height: image.height,
                boxes: Vec::new(),
            });
        }
        for a in coco.annotations {
            let (Some(&frame), Some(&class)) = (at.get(&a.image_id), classes.get(&a.category_id))
            else {
                return Err(DatasetError::Unreadable);
            };
            let [x, y, w, h] = a.bbox;
            d.frames[frame].boxes.push(BBox { class, x, y, w, h });
        }
        Ok(d)
    }

    pub fn save(&self) -> Result<(), DatasetError> {
        let mut annotations = Vec::new();
        for (i, frame) in self.frames.iter().enumerate() {
            for b in &frame.boxes {
                annotations.push(CocoBox {
                    id: annotations.len() as u64 + 1,
                    image_id: i as u64 + 1,
                    category_id: b.class as u64 + 1,
                    bbox: [b.x, b.y, b.w, b.h],
                    area: b.w * b.h,
                    iscrowd: 0,
                });
            }
        }
        let coco = Coco {
            images: self
                .frames
                .iter()
                .enumerate()
                .map(|(i, f)| CocoImage {
                    id: i as u64 + 1,
                    file_name: f.file.clone(),
                    width: f.width,
                    height: f.height,
                })
                .collect(),
            annotations,
            categories: self
                .classes
                .iter()
                .enumerate()
                .map(|(i, name)| Category {
                    id: i as u64 + 1,
                    name: name.clone(),
                })
                .collect(),
        };
        fs::create_dir_all(&self.dir)?;
        let original = self.dir.join("annotations.json.orig");
        if self.foreign && !original.exists() {
            fs::copy(self.dir.join(FILE), original)?;
        }
        let part = self.dir.join("annotations.json.part");
        let text = serde_json::to_vec(&coco).map_err(|_| DatasetError::Unreadable)?;
        let mut file = fs::File::create(&part)?;
        io::Write::write_all(&mut file, &text)?;
        file.sync_all()?;
        fs::rename(part, self.dir.join(FILE))?;
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn classes(&self) -> &[String] {
        &self.classes
    }

    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    pub fn frame_path(&self, frame: usize) -> Option<PathBuf> {
        Some(self.dir.join("images").join(&self.frames.get(frame)?.file))
    }

    fn name_for(&self, name: &str, but: Option<usize>) -> Result<String, DatasetError> {
        let name = name.trim();
        let taken = self
            .classes
            .iter()
            .enumerate()
            .any(|(i, c)| c == name && Some(i) != but);
        if name.is_empty() || taken {
            return Err(DatasetError::BadName);
        }
        Ok(name.to_owned())
    }

    pub fn add_class(&mut self, name: &str) -> Result<usize, DatasetError> {
        let name = self.name_for(name, None)?;
        self.classes.push(name);
        self.save()?;
        Ok(self.classes.len() - 1)
    }

    pub fn rename_class(&mut self, class: usize, name: &str) -> Result<(), DatasetError> {
        let name = self.name_for(name, Some(class))?;
        *self.classes.get_mut(class).ok_or(DatasetError::BadName)? = name;
        self.save()
    }

    /// Takes the class's boxes with it.
    pub fn remove_class(&mut self, class: usize) -> Result<(), DatasetError> {
        if class >= self.classes.len() {
            return Err(DatasetError::BadName);
        }
        self.classes.remove(class);
        for frame in &mut self.frames {
            frame.boxes.retain(|b| b.class != class);
            for b in &mut frame.boxes {
                if b.class > class {
                    b.class -= 1;
                }
            }
        }
        self.save()
    }

    /// Writes an upright RGBA picture with square pixels and returns its index.
    pub fn add_frame(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<usize, DatasetError> {
        let images = self.dir.join("images");
        fs::create_dir_all(&images)?;
        let mut number = self
            .frames
            .iter()
            .filter_map(|f| {
                f.file
                    .strip_prefix("frame-")?
                    .strip_suffix(".png")?
                    .parse::<u64>()
                    .ok()
            })
            .max()
            .unwrap_or(0);
        let (file, out) = loop {
            number += 1;
            let file = format!("frame-{number:04}.png");
            // A picture the file does not list is someone's: take the next name.
            match fs::File::create_new(images.join(&file)) {
                Ok(out) => break (file, out),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        };
        let mut encoder = png::Encoder::new(io::BufWriter::new(out), width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder
            .write_header()
            .and_then(|mut w| {
                w.write_image_data(rgba)?;
                w.finish()
            })
            .map_err(|e| DatasetError::Io(io::Error::other(e)))?;
        self.frames.push(Frame {
            file,
            width,
            height,
            boxes: Vec::new(),
        });
        self.save()?;
        Ok(self.frames.len() - 1)
    }

    /// RGBA, width and height of a frame saved as 8 bit PNG.
    pub fn read_frame(&self, frame: usize) -> Option<(Vec<u8>, u32, u32)> {
        let file = io::BufReader::new(fs::File::open(self.frame_path(frame)?).ok()?);
        let mut decoder = png::Decoder::new(file);
        decoder.set_transformations(
            png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
        );
        let mut reader = decoder.read_info().ok()?;
        let mut data = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut data).ok()?;
        data.truncate(info.buffer_size());
        (info.color_type == png::ColorType::Rgba).then_some((data, info.width, info.height))
    }

    pub fn remove_frame(&mut self, frame: usize) -> Result<(), DatasetError> {
        let path = self.frame_path(frame).ok_or(DatasetError::BadBox)?;
        self.frames.remove(frame);
        self.save()?;
        match fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub fn add_box(&mut self, frame: usize, b: BBox) -> Result<(), DatasetError> {
        let classes = self.classes.len();
        let f = self.frames.get_mut(frame).ok_or(DatasetError::BadBox)?;
        let (width, height) = (f.width as f32, f.height as f32);
        let (x, y) = (b.x.clamp(0.0, width), b.y.clamp(0.0, height));
        let w = (b.x + b.w).clamp(0.0, width) - x;
        let h = (b.y + b.h).clamp(0.0, height) - y;
        if b.class >= classes || !(w >= MIN_BOX && h >= MIN_BOX) {
            return Err(DatasetError::BadBox);
        }
        f.boxes.push(BBox {
            class: b.class,
            x,
            y,
            w,
            h,
        });
        self.save()
    }

    pub fn remove_box(&mut self, frame: usize, at: usize) -> Result<(), DatasetError> {
        let f = self.frames.get_mut(frame).ok_or(DatasetError::BadBox)?;
        if at >= f.boxes.len() {
            return Err(DatasetError::BadBox);
        }
        f.boxes.remove(at);
        self.save()
    }

    pub fn ready(&self) -> Result<(), NotReady> {
        if self.classes.is_empty() {
            Err(NotReady::NoClasses)
        } else if self.frames.iter().all(|f| f.boxes.is_empty()) {
            Err(NotReady::NoBoxes)
        } else {
            Ok(())
        }
    }
}
