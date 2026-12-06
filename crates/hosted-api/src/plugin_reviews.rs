//! Hosted owner review queue wire contracts.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const MAX_REVISION: u64 = 9_007_199_254_740_991;

fn deserialize_revision<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u64, D::Error> {
    let value = u64::deserialize(deserializer)?;
    if (1..=MAX_REVISION).contains(&value) {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(
            "revision must be a positive JavaScript-safe integer",
        ))
    }
}

pub mod routes {
    pub const REVIEWS: &str = "/hosted/v1/web/admin/plugin-reviews";
    pub const ACCESS: &str = "/hosted/v1/web/admin/plugin-reviews/access";
    pub const CHALLENGE: &str = "/hosted/v1/web/admin/plugin-reviews/challenge";
    pub const DECIDE: &str = "/hosted/v1/web/admin/plugin-reviews/decide";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdminPluginSubmission {
    pub reference: Uuid,
    pub name: String,
    pub source_url: String,
    pub release_url: String,
    pub submitted_at: u64,
}

/// Exact release descriptor; field order matches the registry proof contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdminReleaseApproval {
    pub plugin_id: String,
    pub version: String,
    #[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
    pub archive_sha256: String,
    #[schemars(range(min = 1, max = 134217728))]
    pub archive_size: u64,
    #[schemars(range(min = 1))]
    pub source_repo_id: u64,
    #[schemars(regex(pattern = "^([0-9a-f]{40}|[0-9a-f]{64})$"))]
    pub source_commit: String,
    #[schemars(range(min = 1))]
    pub serial: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdminPluginReleaseState {
    Ready,
    Signing,
    Signed,
    Publishing,
    Published,
    Revoking,
    Revoked,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdminPluginAttemptResult {
    Signed,
    Published,
    Revoked,
    Rejected,
    Expired,
    Abandoned,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdminPluginRelease {
    pub id: Uuid,
    pub submission_reference: Uuid,
    #[serde(deserialize_with = "deserialize_revision")]
    #[schemars(range(min = 1, max = 9007199254740991u64))]
    pub revision: u64,
    pub approval: AdminReleaseApproval,
    pub state: AdminPluginReleaseState,
    pub latest_attempt: Option<AdminPluginAttemptResult>,
    pub permissions: Vec<String>,
    pub origins: Vec<String>,
    pub license: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdminPluginReviewsResponse {
    pub submissions: Vec<AdminPluginSubmission>,
    pub releases: Vec<AdminPluginRelease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_release_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_submission_cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdminPluginReviewOperation {
    Sign,
    Publish,
    Revoke,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdminPluginChallengeRequest {
    pub release_id: Uuid,
    #[serde(deserialize_with = "deserialize_revision")]
    #[schemars(range(min = 1, max = 9007199254740991u64))]
    pub revision: u64,
    pub operation: AdminPluginReviewOperation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdminPluginChallengeResponse {
    pub challenge_id: Uuid,
    #[schemars(regex(pattern = "^[A-Za-z0-9_-]+$"))]
    pub challenge: String,
    #[schemars(regex(pattern = "^[A-Za-z0-9_-]+$"))]
    pub credential_id: String,
    pub rp_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdminPluginAssertion {
    #[schemars(regex(pattern = "^[A-Za-z0-9_-]+$"))]
    pub credential_id: String,
    #[schemars(regex(pattern = "^[A-Za-z0-9_-]+$"))]
    pub client_data_json: String,
    #[schemars(regex(pattern = "^[A-Za-z0-9_-]+$"))]
    pub authenticator_data: String,
    #[schemars(regex(pattern = "^[A-Za-z0-9_-]+$"))]
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdminPluginDecisionRequest {
    pub release_id: Uuid,
    #[serde(deserialize_with = "deserialize_revision")]
    #[schemars(range(min = 1, max = 9007199254740991u64))]
    pub revision: u64,
    pub operation: AdminPluginReviewOperation,
    pub challenge_id: Uuid,
    pub assertion: AdminPluginAssertion,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn queue_cursors_are_optional_and_round_trip_as_strings() {
        let old = json!({"submissions": [], "releases": []});
        let mut response: AdminPluginReviewsResponse = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(&response).unwrap(), old);
        response.next_release_cursor = Some("9223372036854775807".into());
        response.next_submission_cursor = Some("123:00000000-0000-0000-0000-000000000001".into());
        let encoded = serde_json::to_value(&response).unwrap();
        assert_eq!(encoded["next_release_cursor"], "9223372036854775807");
        assert_eq!(
            serde_json::from_value::<AdminPluginReviewsResponse>(encoded).unwrap(),
            response
        );
    }

    #[test]
    fn revisions_require_positive_javascript_safe_integers_in_all_dtos() {
        for (revision, valid) in [
            (0u64, false),
            (1, true),
            (9_007_199_254_740_991, true),
            (9_007_199_254_740_992, false),
        ] {
            let request = json!({"release_id":Uuid::nil(),"revision":revision,"operation":"sign"});
            assert_eq!(
                serde_json::from_value::<AdminPluginChallengeRequest>(request.clone()).is_ok(),
                valid
            );
            let mut decision = request.clone();
            decision["challenge_id"] = json!(Uuid::nil());
            decision["assertion"] = json!({"credential_id":"YQ","client_data_json":"YQ","authenticator_data":"YQ","signature":"YQ"});
            assert_eq!(
                serde_json::from_value::<AdminPluginDecisionRequest>(decision).is_ok(),
                valid
            );
            let release = json!({"id":Uuid::nil(),"submission_reference":Uuid::nil(),"revision":revision,"approval":{"plugin_id":"a.b","version":"1.0.0","archive_sha256":"a".repeat(64),"archive_size":1,"source_repo_id":1,"source_commit":"a".repeat(40),"serial":1},"state":"ready","permissions":[],"origins":[],"license":"MIT"});
            assert_eq!(
                serde_json::from_value::<AdminPluginRelease>(release).is_ok(),
                valid
            );
        }
    }

    #[test]
    fn schema_exposes_wire_constraints() {
        let schema =
            serde_json::to_value(schemars::schema_for!(AdminPluginReviewsResponse)).unwrap();
        let release = &schema["$defs"]["AdminPluginRelease"]["properties"]["revision"];
        assert_eq!(release["minimum"], 1);
        assert_eq!(release["maximum"], 9_007_199_254_740_991u64);
        let approval = &schema["$defs"]["AdminReleaseApproval"]["properties"];
        assert_eq!(approval["archive_size"]["maximum"], 134_217_728);
        assert_eq!(approval["archive_sha256"]["pattern"], "^[0-9a-f]{64}$");
        let schema =
            serde_json::to_value(schemars::schema_for!(AdminPluginDecisionRequest)).unwrap();
        assert_eq!(
            schema["$defs"]["AdminPluginAssertion"]["properties"]["signature"]["pattern"],
            "^[A-Za-z0-9_-]+$"
        );
    }
}
