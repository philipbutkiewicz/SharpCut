//! Dev-only fixture generator and golden verifier.
mod r#gen;
mod scratch;
mod verify;

pub use r#gen::*;
pub use scratch::process_dir;
pub use verify::*;

pub mod net;
