//! Tauri command groups moved out of `lib.rs`. Names, signatures and registration are unchanged;
//! `lib.rs` brings them into scope for `command_handler!`.

mod app_lock;
mod compose;
mod contacts;
mod media;

pub(crate) use app_lock::*;
pub(crate) use compose::*;
pub(crate) use contacts::*;
pub(crate) use media::*;
