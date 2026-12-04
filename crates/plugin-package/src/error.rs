use thiserror::Error;

pub type Result<T> = std::result::Result<T, PackageError>;

/// Every failure the package store reports. `code()` returns the bridge error code.
#[derive(Debug, Error)]
pub enum PackageError {
    #[error("invalid plugin package: {0}")]
    Invalid(String),
    #[error("plugin package exceeds a limit: {0}")]
    Limit(String),
    #[error("plugin not found")]
    NotFound,
    #[error("install preview expired or already used")]
    PreviewExpired,
    #[error("version {candidate} is lower than the installed version {installed}")]
    Downgrade {
        candidate: String,
        installed: String,
    },
    #[error("installed files no longer match the approved tree hash")]
    TreeHashMismatch,
    #[error("the installed plugin's record is not authenticated; it needs approval again")]
    NotApproved,
    #[error("plugin registry is unreadable: {0}")]
    CorruptRegistry(String),
    #[error("plugin storage error: {0}")]
    Storage(#[from] std::io::Error),
}

impl PackageError {
    /// Bridge error code (`contracts-plugins.md` §6).
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_)
            | Self::TreeHashMismatch
            | Self::NotApproved
            | Self::CorruptRegistry(_) => "plugin-invalid-package",
            Self::Limit(_) => "plugin-limit",
            Self::NotFound => "plugin-not-found",
            Self::PreviewExpired => "plugin-preview-expired",
            Self::Downgrade { .. } => "plugin-downgrade",
            Self::Storage(_) => "plugin-storage",
        }
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> PackageError {
    PackageError::Invalid(message.into())
}

pub(crate) fn limit(message: impl Into<String>) -> PackageError {
    PackageError::Limit(message.into())
}
