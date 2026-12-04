/// Failures while preparing the sandbox engine. A running sandbox reports its failures as
/// `PluginRenderResult` / `PluginActionResult` values instead.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeError {
    #[error("plugin guest module is invalid: {0}")]
    InvalidGuest(String),
    #[error("plugin guest imports {0}, which is not on the ABI v1 allowlist")]
    ImportNotAllowed(String),
    #[error("plugin sandbox could not start: {0}")]
    Spawn(String),
}
