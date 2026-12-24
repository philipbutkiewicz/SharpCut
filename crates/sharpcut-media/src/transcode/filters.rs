//! Picture filters and interlaced output, in the order they run: detelecine,
//! deinterlace, deblock, denoise, turn and crop, chroma smooth, (scale), sharpen,
//! grayscale, (pad, frame rate), interlace.

use serde::{Deserialize, Serialize};

use super::VideoTarget;
use crate::error::MediaError;
use crate::time::Rational;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filters {
    pub detelecine: Option<Detelecine>,
    pub deinterlace: Option<Deinterlace>,
    pub deblock: Option<Strength>,
    pub denoise: Option<Denoise>,
    pub chroma_smooth: Option<Strength>,
    pub sharpen: Option<Sharpen>,
    /// Cut from the picture as shown, after `rotate` and the flips.
    pub crop: Crop,
    pub rotate: Rotate,
    pub hflip: bool,
    pub vflip: bool,
    pub grayscale: bool,
    /// Encode interlaced, with this field first.
    pub interlace: Option<FieldOrder>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Detelecine {
    Pullup,
    FieldMatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DeinterlaceMethod {
    Yadif,
    #[default]
    Bwdif,
    W3fdif,
    Estdif,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Deinterlace {
    pub method: DeinterlaceMethod,
    /// One picture per field, at twice the frame rate.
    pub bob: bool,
    /// Decomb: only pictures that show combing.
    pub combed_only: bool,
    /// Only pictures the source marks as interlaced.
    pub flagged_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Strength {
    Light,
    #[default]
    Medium,
    Strong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DenoiseMethod {
    Hqdn3d,
    Nlmeans,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Denoise {
    pub method: DenoiseMethod,
    pub strength: Strength,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SharpenMethod {
    Unsharp,
    Cas,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sharpen {
    pub method: SharpenMethod,
    pub strength: Strength,
}

/// Pixels removed from each side, rounded down to what the chroma allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Crop {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
}

/// Clockwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Rotate {
    #[default]
    None,
    Quarter,
    Half,
    ThreeQuarters,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldOrder {
    Top,
    Bottom,
}

/// Encoders that code fields. The others only tag the file.
pub fn interlaced_coding(encoder: &str) -> bool {
    matches!(
        encoder,
        "libx264" | "mpeg2video" | "mpeg4" | "prores_ks" | "ffv1"
    )
}

impl Filters {
    /// Interlaced input comes out progressive.
    pub fn deinterlaces(&self) -> bool {
        self.deinterlace.is_some() || self.detelecine.is_some()
    }

    pub fn quarter_turn(&self) -> bool {
        matches!(self.rotate, Rotate::Quarter | Rotate::ThreeQuarters)
    }

    /// The size a `w`x`h` picture has after turning and cropping.
    pub fn shape(&self, (w, h): (u32, u32)) -> (u32, u32) {
        let (w, h) = if self.quarter_turn() { (h, w) } else { (w, h) };
        let cut = |v: u32, a: u32, b: u32| v.saturating_sub((a & !1).saturating_add(b & !1)).max(2);
        let c = self.crop;
        (cut(w, c.left, c.right), cut(h, c.top, c.bottom))
    }
}

/// The filters of one graph.
pub(super) struct Plan<'a> {
    filters: &'a Filters,
    deinterlace: Option<Deinterlace>,
    /// The pictures are interlaced and stay so.
    pub kept_interlaced: bool,
    top_first: bool,
    /// Film carried at video rate, so a repeat in every five pictures.
    pulled_down: bool,
    fps: Option<Rational>,
    /// Pictures per second after detelecine and deinterlacing.
    rate: Rational,
}

impl<'a> Plan<'a> {
    pub fn new(
        target: &'a VideoTarget,
        interlaced: bool,
        top_first: bool,
        source_rate: Rational,
        auto: bool,
        fps: Option<Rational>,
    ) -> Plan<'a> {
        let filters = &target.filters;
        // The plain flag sends fields when the output rate has room for them,
        // or half the pictures would be repeats.
        let fields = interlaced && fps.is_some_and(|fps| seconds(fps) > seconds(source_rate) * 1.5);
        let deinterlace = filters
            .deinterlace
            .or_else(|| {
                target.deinterlace.then(|| Deinterlace {
                    bob: fields,
                    ..Deinterlace::default()
                })
            })
            .or_else(|| {
                auto.then(|| Deinterlace {
                    flagged_only: true,
                    bob: fields,
                    ..Default::default()
                })
            });
        let kept_interlaced = interlaced && deinterlace.is_none() && filters.detelecine.is_none();
        let mut rate = source_rate;
        // Soft telecine decodes at film rate already.
        let pulled_down = filters.detelecine.is_some() && seconds(source_rate) > 27.0;
        if pulled_down {
            rate = scaled(rate, 4, 5);
        }
        if deinterlace.is_some_and(|d| d.bob) {
            rate = scaled(rate, 2, 1);
        }
        Plan {
            filters,
            deinterlace,
            kept_interlaced,
            top_first,
            pulled_down,
            fps,
            rate,
        }
    }

    /// Progressive pictures are woven in pairs; slow ones are only marked, so
    /// that no motion is lost.
    fn weaves(&self) -> bool {
        if self.filters.interlace.is_none() || self.kept_interlaced {
            return false;
        }
        let rate = seconds(self.rate);
        match self.fps {
            Some(fps) => rate > seconds(fps) * 1.5,
            None => rate > 30.5,
        }
    }

    pub fn output_rate(&self) -> Rational {
        match self.fps {
            Some(fps) => fps,
            None if self.weaves() => scaled(self.rate, 1, 2),
            None => self.rate,
        }
    }

    /// Runs `filters` on each field by itself when the picture is interlaced.
    fn per_field(&self, chain: &mut Vec<String>, filters: Vec<String>) {
        if filters.is_empty() {
            return;
        }
        let wrap = self.kept_interlaced;
        if wrap {
            chain.push("il=l=d:c=d".into());
        }
        chain.extend(filters);
        if wrap {
            chain.push("il=l=i:c=i".into());
        }
    }

    /// Everything that works on the picture as coded.
    pub fn prepare(&self, chain: &mut Vec<String>) {
        let f = self.filters;
        if let Some(method) = f.detelecine {
            match method {
                Detelecine::Pullup => chain.push("pullup".into()),
                Detelecine::FieldMatch => {
                    chain.push("fieldmatch=order=auto:combmatch=full".into());
                    chain.push("yadif=deint=interlaced".into());
                    if self.pulled_down {
                        chain.push("decimate".into());
                    }
                }
            }
            chain.push("setfield=prog".into());
            // pullup leaves uneven times.
            if method == Detelecine::Pullup && self.rate.num > 0 {
                let mut rate = self.rate;
                if self.deinterlace.is_some_and(|d| d.bob) {
                    rate = scaled(rate, 1, 2);
                }
                chain.push(format!("fps=fps={}/{}", rate.num, rate.den));
            }
        }
        if let Some(d) = self.deinterlace {
            if d.combed_only {
                // Flags the combed pictures; the others pass untouched.
                chain.push("fieldmatch=mode=pc:combmatch=full".into());
            }
            let name = match d.method {
                DeinterlaceMethod::Yadif => "yadif",
                DeinterlaceMethod::Bwdif => "bwdif",
                DeinterlaceMethod::W3fdif => "w3fdif",
                DeinterlaceMethod::Estdif => "estdif",
            };
            let mode = if d.bob { "field" } else { "frame" };
            let mode = match d.method {
                DeinterlaceMethod::Yadif | DeinterlaceMethod::Bwdif => format!("send_{mode}"),
                _ => mode.into(),
            };
            let deint = if d.combed_only || d.flagged_only {
                "interlaced"
            } else {
                "all"
            };
            chain.push(format!("{name}=mode={mode}:deint={deint}"));
        }

        let mut clean = Vec::new();
        if let Some(strength) = f.deblock {
            clean.push(
                match strength {
                    Strength::Light => "deblock=filter=weak",
                    Strength::Medium => "deblock=filter=strong",
                    Strength::Strong => {
                        "deblock=filter=strong:alpha=0.25:beta=0.15:gamma=0.15:delta=0.15"
                    }
                }
                .into(),
            );
        }
        if let Some(d) = f.denoise {
            clean.push(
                match (d.method, d.strength) {
                    (DenoiseMethod::Hqdn3d, Strength::Light) => "hqdn3d=2:1:2:3",
                    (DenoiseMethod::Hqdn3d, Strength::Medium) => "hqdn3d=3:2:2:3",
                    (DenoiseMethod::Hqdn3d, Strength::Strong) => "hqdn3d=7:7:5:5",
                    (DenoiseMethod::Nlmeans, Strength::Light) => "nlmeans=s=1.5:p=7:r=9",
                    (DenoiseMethod::Nlmeans, Strength::Medium) => "nlmeans=s=3:p=7:r=9",
                    (DenoiseMethod::Nlmeans, Strength::Strong) => "nlmeans=s=6:p=7:r=9",
                }
                .into(),
            );
        }
        self.per_field(chain, clean);
    }

    /// The picture was flipped before `reshape`, so what was the bottom field is on top.
    pub fn flipped(&mut self, chain: &mut Vec<String>) {
        if self.kept_interlaced {
            self.top_first = !self.top_first;
            chain.push(set_order(self.top_first));
        }
    }

    /// Turns, flips and crops what the viewer sees, then smooths its chroma.
    pub fn reshape(
        &self,
        chain: &mut Vec<String>,
        size: &mut (u32, u32),
        sar: &mut (i32, i32),
    ) -> Result<(), MediaError> {
        let f = self.filters;
        if f.quarter_turn() {
            // Turned fields would be columns.
            if self.kept_interlaced {
                return Err(MediaError::Unsupported);
            }
            let dir = if f.rotate == Rotate::Quarter {
                "clock"
            } else {
                "cclock"
            };
            chain.push(format!("transpose={dir}"));
            *size = (size.1, size.0);
            *sar = (sar.1, sar.0);
        }
        let half = f.rotate == Rotate::Half;
        if f.hflip != half {
            chain.push("hflip".into());
        }
        if f.vflip != half {
            chain.push("vflip".into());
            if self.kept_interlaced {
                // The bottom field is now on top.
                chain.push(set_order(!self.top_first));
            }
        }
        let c = f.crop;
        if c != Crop::default() {
            // Field chroma repeats every four lines.
            let rows = if self.kept_interlaced { !3 } else { !1 };
            let (left, right) = (c.left & !1, c.right & !1);
            let (top, bottom) = (c.top & rows, c.bottom & rows);
            let rest = |v: u32, a: u32, b: u32| {
                v.checked_sub(a.saturating_add(b))
                    .filter(|&rest| rest >= 2)
                    .ok_or(MediaError::Unsupported)
            };
            *size = (rest(size.0, left, right)?, rest(size.1, top, bottom)?);
            chain.push(format!("crop={}:{}:{left}:{top}:exact=1", size.0, size.1));
        }
        if let Some(strength) = f.chroma_smooth {
            let amount = match strength {
                Strength::Light => -0.4,
                Strength::Medium => -0.8,
                Strength::Strong => -1.5,
            };
            self.per_field(chain, vec![format!("unsharp=la=0:cx=7:cy=7:ca={amount}")]);
        }
        Ok(())
    }

    /// Runs on the scaled picture.
    pub fn finish(&self, chain: &mut Vec<String>) {
        if let Some(s) = self.filters.sharpen {
            let amount = match s.strength {
                Strength::Light => 0.4,
                Strength::Medium => 0.8,
                Strength::Strong => 1.4,
            };
            let filter = match s.method {
                SharpenMethod::Unsharp => format!("unsharp=la={amount}:ca=0"),
                SharpenMethod::Cas => format!("cas=strength={}", amount / 1.5),
            };
            self.per_field(chain, vec![filter]);
        }
        if self.filters.grayscale {
            chain.push("hue=s=0".into());
        }
    }

    pub fn frame_rate(&self, chain: &mut Vec<String>) {
        if let Some(fps) = self.fps {
            let times = if self.weaves() { 2 } else { 1 };
            chain.push(format!(
                "fps=fps={}/{}",
                i64::from(fps.num) * times,
                fps.den
            ));
        }
    }

    /// The order of pictures kept interlaced, after any flip.
    fn order_now(&self) -> FieldOrder {
        let flipped = self.filters.vflip != (self.filters.rotate == Rotate::Half);
        if self.top_first != flipped {
            FieldOrder::Top
        } else {
            FieldOrder::Bottom
        }
    }

    /// Runs on the encoder's pixel format.
    pub fn interlace(&self, chain: &mut Vec<String>) {
        let Some(first) = self.filters.interlace else {
            return;
        };
        let order = match first {
            FieldOrder::Top => "tff",
            FieldOrder::Bottom => "bff",
        };
        if !self.kept_interlaced {
            chain.push(if self.weaves() {
                format!("interlace=scan={order}")
            } else {
                format!("setfield={order}")
            });
        } else if self.order_now() != first {
            // Pairs each field with its other neighbour; `fieldorder` takes no 4:2:0.
            // The extra picture keeps the count.
            let bottom_or_top = match first {
                FieldOrder::Top => "top",
                FieldOrder::Bottom => "bottom",
            };
            chain.extend([
                "tpad=stop=1:stop_mode=clone".into(),
                "separatefields".into(),
                "select=gte(n\\,1)".into(),
                format!("weave=first_field={bottom_or_top}"),
            ]);
        }
    }
}

fn set_order(top_first: bool) -> String {
    let order = if top_first { "tff" } else { "bff" };
    format!("setfield={order}")
}

fn seconds(rate: Rational) -> f64 {
    if rate.num > 0 && rate.den > 0 {
        f64::from(rate.num) / f64::from(rate.den)
    } else {
        0.0
    }
}

fn scaled(rate: Rational, num: i32, den: i32) -> Rational {
    let (mut n, mut d) = (
        i64::from(rate.num) * i64::from(num),
        i64::from(rate.den) * i64::from(den),
    );
    let (mut a, mut b) = (n.abs(), d.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    if a > 1 {
        (n, d) = (n / a, d / a);
    }
    match (i32::try_from(n), i32::try_from(d)) {
        (Ok(n), Ok(d)) => Rational::new(n, d),
        _ => rate,
    }
}
