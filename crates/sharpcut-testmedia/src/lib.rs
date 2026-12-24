//! Dev-only fixture generator and golden verifier.
mod crop;
mod fields;
mod r#gen;
mod layers;
mod scratch;
mod verify;

pub use crop::*;
pub use fields::field_clip;
pub use r#gen::*;
pub use layers::*;
#[cfg(target_os = "macos")]
pub use scratch::hdiutil;
pub use scratch::process_dir;
pub use verify::*;

pub mod net;
