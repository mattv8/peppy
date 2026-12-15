//! Shared wire contracts for diagnostic grants and uploads.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Project identifier used for Peppy diagnostics.
pub const PEPPY_DIAGNOSTICS_PROJECT: &str = "peppy";
/// Prefix used for user-visible diagnostic report IDs.
pub const PEPPY_REPORT_ID_PREFIX: &str = "PEPPY";
/// Lifetime of a diagnostic grant in seconds.
pub const DEFAULT_GRANT_LIFETIME_SECONDS: i64 = 604_800;
/// Unauthenticated report ingestion path.
pub const REPORT_LOGS_PATH: &str = "/report/v1/logs";
/// Authenticated continuous ingestion path.
pub const AUTHENTICATED_LOGS_PATH: &str = "/v1/logs";
/// Hosted diagnostic grant endpoint.
pub const GRANT_ROUTE: &str = "/hosted/v1/diagnostics/grant";
pub mod error_codes {
    pub const UNSUPPORTED: &str = "unsupported";
    pub const INVALID_REQUEST: &str = "invalid_request";
    pub const FORBIDDEN: &str = "forbidden";
    pub const RATE_LIMITED: &str = "rate_limited";
    pub const UNAVAILABLE: &str = "unavailable";
}
/// Maximum decompressed report body size.
pub const MAX_REPORT_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum size of the continuous-upload spool.
pub const AUTO_SHARE_SPOOL_BYTES: usize = 512 * 1024;

/// User-selected category for a diagnostic report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCategory {
    Sending,
    Receiving,
    RcsLink,
    Typing,
    Contacts,
    Notifications,
    SyncPerformance,
    Other,
}

impl DiagnosticCategory {
    /// Returns the category's wire representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sending => "sending",
            Self::Receiving => "receiving",
            Self::RcsLink => "rcs_link",
            Self::Typing => "typing",
            Self::Contacts => "contacts",
            Self::Notifications => "notifications",
            Self::SyncPerformance => "sync_performance",
            Self::Other => "other",
        }
    }
}

impl fmt::Display for DiagnosticCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Request for a hosted diagnostic upload grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsGrantRequest {
    #[serde(default)]
    pub project: Option<String>,
}

/// Hosted diagnostic upload grant and ingestion configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DiagnosticsGrantResponse {
    pub grant_token: String,
    pub expires_at: i64,
    pub daily_bytes: u64,
    pub ingest_url: String,
}

/// Checks a report ID against its fixed prefix and character alphabet.
pub fn is_valid_report_id(value: &str) -> bool {
    let Some(suffix) = value.strip_prefix("PEPPY-") else {
        return false;
    };
    suffix.len() == 8
        && suffix
            .bytes()
            .all(|byte| b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ".contains(&byte))
}

/// Checks a diagnostic identifier token's length and ASCII alphabet.
pub fn is_valid_identifier_token(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:/-".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn categories_use_the_wire_names() {
        for (category, name) in [
            (DiagnosticCategory::Sending, "sending"),
            (DiagnosticCategory::Receiving, "receiving"),
            (DiagnosticCategory::RcsLink, "rcs_link"),
            (DiagnosticCategory::Typing, "typing"),
            (DiagnosticCategory::Contacts, "contacts"),
            (DiagnosticCategory::Notifications, "notifications"),
            (DiagnosticCategory::SyncPerformance, "sync_performance"),
            (DiagnosticCategory::Other, "other"),
        ] {
            assert_eq!(serde_json::to_value(category).unwrap(), json!(name));
            assert_eq!(
                serde_json::from_value::<DiagnosticCategory>(json!(name)).unwrap(),
                category
            );
            assert_eq!(category.as_str(), name);
            assert_eq!(category.to_string(), name);
        }
        assert!(serde_json::from_value::<DiagnosticCategory>(json!("unknown")).is_err());
    }

    #[test]
    fn grant_request_defaults_and_rejects_unknown_fields() {
        let empty: DiagnosticsGrantRequest = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty.project, None);
        let request = DiagnosticsGrantRequest {
            project: Some("peppy".into()),
        };
        assert_eq!(
            serde_json::from_value::<DiagnosticsGrantRequest>(
                serde_json::to_value(&request).unwrap()
            )
            .unwrap(),
            request
        );
        assert!(serde_json::from_value::<DiagnosticsGrantRequest>(json!({"extra": true})).is_err());
    }

    #[test]
    fn grant_response_round_trips_and_accepts_future_fields() {
        let response = DiagnosticsGrantResponse {
            grant_token: "token".into(),
            expires_at: 123,
            daily_bytes: 456,
            ingest_url: "https://example.com".into(),
        };
        let mut value = serde_json::to_value(&response).unwrap();
        assert_eq!(
            serde_json::from_value::<DiagnosticsGrantResponse>(value.clone()).unwrap(),
            response
        );
        value["future"] = json!(true);
        assert_eq!(
            serde_json::from_value::<DiagnosticsGrantResponse>(value).unwrap(),
            response
        );
    }

    #[test]
    fn constants_match_the_wire_contract() {
        assert_eq!(PEPPY_DIAGNOSTICS_PROJECT, "peppy");
        assert_eq!(PEPPY_REPORT_ID_PREFIX, "PEPPY");
        assert_eq!(DEFAULT_GRANT_LIFETIME_SECONDS, 604_800);
        assert_eq!(REPORT_LOGS_PATH, "/report/v1/logs");
        assert_eq!(AUTHENTICATED_LOGS_PATH, "/v1/logs");
        assert_eq!(GRANT_ROUTE, "/hosted/v1/diagnostics/grant");
        assert_eq!(MAX_REPORT_BODY_BYTES, 4 * 1024 * 1024);
        assert_eq!(AUTO_SHARE_SPOOL_BYTES, 512 * 1024);
    }

    #[test]
    fn report_ids_require_the_exact_prefix_length_and_alphabet() {
        assert!(is_valid_report_id("PEPPY-23456789"));
        assert!(is_valid_report_id("PEPPY-ABCDEFGH"));
        assert!(is_valid_report_id("PEPPY-JKLMNPQR"));
        assert!(is_valid_report_id("PEPPY-STUVWXYZ"));
        for invalid in [
            "",
            "peppy-23456789",
            "PEPPY-2345678",
            "PEPPY-234567890",
            "PEPPY-12345678",
            "PEPPY-02345678",
            "PEPPY-I2345678",
            "PEPPY-O2345678",
            "PEPPY-2345678é",
        ] {
            assert!(!is_valid_report_id(invalid), "{invalid}");
        }
    }

    #[test]
    fn identifier_tokens_are_bounded_ascii() {
        assert!(is_valid_identifier_token("Az09_.:/-"));
        assert!(is_valid_identifier_token(&"x".repeat(64)));
        for invalid in ["", "has space", "é", "a+b", &"x".repeat(65)] {
            assert!(!is_valid_identifier_token(invalid), "{invalid}");
        }
    }
}
