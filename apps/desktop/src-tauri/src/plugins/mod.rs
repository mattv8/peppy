//! Desktop plugin host: broker, permissions, DTOs, storage, fetch, commands and lifecycle.

// The broker, storage and fetch are not wired to commands or lifecycle yet; those land with the
// runtime and lifecycle lanes. Until then their items are intentionally unreferenced.
#[allow(dead_code)]
mod broker;
mod commands;
#[allow(dead_code)]
mod data_source;
#[allow(dead_code)]
mod dto;
#[allow(dead_code)]
mod fetch;
mod lifecycle;
#[allow(dead_code)]
mod permissions;
#[allow(dead_code)]
mod storage;
