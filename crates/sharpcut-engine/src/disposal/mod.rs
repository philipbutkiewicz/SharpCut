//! After a job finishes: which source files may be listed or deleted, and doing it.
//! No UI. Nothing here deletes unless asked, and a doubt keeps the file.

mod assess;
#[cfg(target_os = "linux")]
mod linux;
mod list;
mod remove;

pub use assess::{Assessment, Candidate, Keep, Outcome, World, assess};
pub use list::{list_target, write_list};
pub use remove::{Removal, RemovalResult, SystemTrash, Trasher, remove};

pub use crate::settings::AfterMode;
