//! Plugin package reader, staging, tree hash, registry and grants (spec §4 and §5.1).
//!
//! Entry points for the desktop host: [`PluginStore`] for previews, install, list, load,
//! enable/disable and remove; [`read_folder`] and [`read_zip`] for the raw readers.

mod clock;
mod commit;
mod error;
mod grant;
pub mod limits;
mod link;
mod package;
mod paths;
mod read;
mod registry;
mod signed;
mod store;

pub use clock::{Clock, SystemClock, iso_utc};
pub use error::{PackageError, Result};
pub use link::{GitHubLink, PluginLink, parse_github_link};
pub use package::{
    PackageFile, ValidatedPackage, icon_data_url, image_mime, tree_hash, validate_files,
};
pub use paths::check_entry_name;
pub use read::{read_folder, read_zip};
pub use registry::{VerifiedRegistryPackage, verify_registry_package};
pub use signed::{VerifiedSignedPackage, verify_signed_package};
pub use store::{
    Approval, GrantFreshness, InstallSource, InstalledEntry, InstalledPlugin, InstalledProvenance,
    PluginStore, RegistryBatch,
};
