//! Plugin contract types, UI tree validators and host-method DTOs shared by the desktop host.
//! The TypeScript mirror is generated into `packages/generated/src/plugins.ts`.

mod host;
mod management;
mod manifest;
mod render;
mod ui;
mod validation;

pub use host::*;
pub use management::*;
pub use manifest::*;
pub use render::*;
pub use ui::*;
