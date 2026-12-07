//! Desktop plugin host: broker, permissions, DTOs, storage, fetch, commands and lifecycle.

mod assets;
mod broker;
pub(crate) mod commands;
#[cfg(test)]
pub(crate) use data_source::PluginDataSource;
mod data_source;
#[cfg(test)]
pub(crate) use dto::PluginSafeMessage;
mod dto;
mod fetch;
pub(crate) mod lifecycle;
pub(crate) mod links;
mod permissions;
mod phone;
mod storage;
#[cfg(test)]
mod tests;
mod updates;
