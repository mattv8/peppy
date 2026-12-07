//! Retrieval of a single asset from a pinned public GitHub release, and
//! discovery of the latest stable release version for a plugin package.

use serde::{Deserialize, Serialize};

pub const ASSET_PATH: &str = "/v1/plugin-releases/asset";
pub const RESOLVE_PATH: &str = "/v1/plugin-releases/resolve";
pub const REQUEST_LIMIT: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveRequest {
    pub owner: String,
    pub repo: String,
    pub package: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveResponse {
    pub version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Asset {
    Zip,
    Signature,
    PublisherKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetRequest {
    pub owner: String,
    pub repo: String,
    pub package: String,
    pub version: String,
    pub asset: Asset,
}
