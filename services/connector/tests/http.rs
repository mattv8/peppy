//! Internal worker HTTP API: auth, body caps, strict JSON and route mapping, with a fake service.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use peppy_connector::{
    http::{
        ConnectorService, ControlToken, ServiceError, ServiceResult, load_control_token, router,
    },
    login::{LoginError, STEPS_WAIT_MAX},
};
use peppy_hosted_api::connectors::{
    ConnectorStatusState, ConnectorWorkerAccountsRequest, ConnectorWorkerAccountsResponse,
    ConnectorWorkerActivateRequest, ConnectorWorkerActivateResponse, ConnectorWorkerCancelRequest,
    ConnectorWorkerCompleteRequest, ConnectorWorkerCompleteResponse, ConnectorWorkerEmptyRequest,
    ConnectorWorkerLoginCancelRequest, ConnectorWorkerLoginInputRequest,
    ConnectorWorkerLoginStartRequest, ConnectorWorkerLoginStartResponse,
    ConnectorWorkerLoginStepsRequest, ConnectorWorkerLoginStepsResponse,
    ConnectorWorkerLogoutRequest, ConnectorWorkerNetworksResponse, ConnectorWorkerPrepareRequest,
    ConnectorWorkerPrepareResponse, ConnectorWorkerRevokeRequest, ConnectorWorkerStatusRequest,
    ConnectorWorkerStatusResponse,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

#[derive(Clone, Default)]
struct Fake {
    calls: Arc<Mutex<Vec<String>>>,
    login_error: Option<fn() -> LoginError>,
    waits: Arc<Mutex<Vec<Duration>>>,
}

impl Fake {
    fn record(&self, name: &str) {
        self.calls.lock().unwrap().push(name.to_owned());
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn login(&self) -> ServiceResult<()> {
        match &self.login_error {
            Some(error) => Err(ServiceError::Login(error())),
            None => Ok(()),
        }
    }
}

impl ConnectorService for Fake {
    async fn networks(
        &self,
        _: ConnectorWorkerEmptyRequest,
    ) -> ServiceResult<ConnectorWorkerNetworksResponse> {
        self.record("networks");
        Ok(ConnectorWorkerNetworksResponse { networks: vec![] })
    }
    async fn prepare(
        &self,
        _: ConnectorWorkerPrepareRequest,
    ) -> ServiceResult<ConnectorWorkerPrepareResponse> {
        self.record("prepare");
        Err(ServiceError::Rejected {
            status: StatusCode::CONFLICT,
            code: "enrollment_active",
        })
    }
    async fn activate(
        &self,
        _: ConnectorWorkerActivateRequest,
    ) -> ServiceResult<ConnectorWorkerActivateResponse> {
        self.record("activate");
        Err(ServiceError::Rejected {
            status: StatusCode::CONFLICT,
            code: "enrollment_active",
        })
    }
    async fn complete(
        &self,
        _: ConnectorWorkerCompleteRequest,
    ) -> ServiceResult<ConnectorWorkerCompleteResponse> {
        self.record("complete");
        Err(ServiceError::Rejected {
            status: StatusCode::CONFLICT,
            code: "enrollment_active",
        })
    }
    async fn cancel(&self, _: ConnectorWorkerCancelRequest) -> ServiceResult<()> {
        self.record("cancel");
        Ok(())
    }
    async fn status(
        &self,
        _: ConnectorWorkerStatusRequest,
    ) -> ServiceResult<ConnectorWorkerStatusResponse> {
        self.record("status");
        Ok(ConnectorWorkerStatusResponse {
            state: ConnectorStatusState::WaitingForDevices,
            networks: vec![],
            waiting_devices: vec![],
            accounts: vec![],
        })
    }
    async fn revoke(&self, _: ConnectorWorkerRevokeRequest) -> ServiceResult<()> {
        self.record("revoke");
        Ok(())
    }
    async fn login_start(
        &self,
        _: ConnectorWorkerLoginStartRequest,
    ) -> ServiceResult<ConnectorWorkerLoginStartResponse> {
        self.record("login_start");
        self.login()?;
        Ok(ConnectorWorkerLoginStartResponse {
            login_id: Uuid::nil(),
        })
    }
    async fn login_input(&self, _: ConnectorWorkerLoginInputRequest) -> ServiceResult<()> {
        self.record("login_input");
        self.login()
    }
    async fn login_cancel(&self, _: ConnectorWorkerLoginCancelRequest) -> ServiceResult<()> {
        self.record("login_cancel");
        self.login()
    }
    async fn login_steps(
        &self,
        _: ConnectorWorkerLoginStepsRequest,
        wait: Duration,
    ) -> ServiceResult<ConnectorWorkerLoginStepsResponse> {
        self.record("login_steps");
        self.waits.lock().unwrap().push(wait);
        self.login()?;
        Ok(ConnectorWorkerLoginStepsResponse { steps: vec![] })
    }
    async fn accounts(
        &self,
        _: ConnectorWorkerAccountsRequest,
    ) -> ServiceResult<ConnectorWorkerAccountsResponse> {
        self.record("accounts");
        Ok(ConnectorWorkerAccountsResponse { accounts: vec![] })
    }
    async fn logout(&self, _: ConnectorWorkerLogoutRequest) -> ServiceResult<()> {
        self.record("logout");
        Ok(())
    }
}

struct Harness {
    base: String,
    client: reqwest::Client,
    fake: Fake,
}

async fn serve(fake: Fake) -> Harness {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = router(fake.clone(), ControlToken::new(TOKEN.to_owned()));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Harness {
        base,
        client: reqwest::Client::new(),
        fake,
    }
}

fn vault() -> String {
    Uuid::nil().to_string()
}

impl Harness {
    async fn post(&self, path: &str, token: Option<&str>, body: Value) -> (StatusCode, Value) {
        let mut request = self.client.post(format!("{}{path}", self.base)).json(&body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        let value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        (status, value)
    }
    async fn ok(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.post(path, Some(TOKEN), body).await
    }
}

fn device_body() -> Value {
    json!({ "vault_id": vault(), "device_id": vault() })
}

#[tokio::test]
async fn every_route_rejects_a_missing_or_wrong_bearer_before_touching_the_service() {
    let harness = serve(Fake::default()).await;
    for path in [
        "/internal/connector/networks",
        "/internal/connector/status",
        "/internal/connector/accounts",
        "/internal/connector/revoke",
        "/internal/connector/logout",
        "/internal/connector/login_start",
        "/internal/connector/login_steps",
    ] {
        let (status, _) = harness.post(path, None, json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} without bearer");
        let same_length = "X".repeat(TOKEN.len());
        let (status, _) = harness.post(path, Some(&same_length), json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} with wrong bearer");
        let (status, _) = harness.post(path, Some("short"), json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} with short bearer");
    }
    assert!(harness.fake.calls().is_empty());
}

#[tokio::test]
async fn unknown_paths_return_not_found() {
    let harness = serve(Fake::default()).await;
    let (status, _) = harness.ok("/internal/connector/unknown", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = harness.ok("/internal/mcp/status", device_body()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn status_answers_snake_case_and_rejects_unknown_fields() {
    let harness = serve(Fake::default()).await;
    let (status, value) = harness
        .ok("/internal/connector/status", device_body())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["state"], "waiting_for_devices");
    assert!(value.get("waiting_devices").is_some());
    assert!(value.get("waitingDevices").is_none());

    let (status, _) = harness
        .ok(
            "/internal/connector/status",
            json!({ "vault_id": vault(), "device_id": vault(), "extra": 1 }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = harness
        .ok("/internal/connector/status", json!({ "vault_id": vault() }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(harness.fake.calls(), vec!["status".to_owned()]);
}

#[tokio::test]
async fn bodies_over_64_kib_are_refused_before_the_service_runs() {
    let harness = serve(Fake::default()).await;
    let padding = "x".repeat(70 * 1024);
    let (status, _) = harness
        .ok(
            "/internal/connector/accounts",
            json!({ "vault_id": vault(), "device_id": vault(), "pad": padding }),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(harness.fake.calls().is_empty());
}

#[tokio::test]
async fn each_route_maps_to_its_service_call() {
    let harness = serve(Fake::default()).await;
    let cases = [
        ("/internal/connector/networks", json!({}), StatusCode::OK),
        (
            "/internal/connector/cancel",
            json!({ "vault_id": vault(), "owner_device_id": vault(), "invitation_id": vault() }),
            StatusCode::NO_CONTENT,
        ),
        (
            "/internal/connector/revoke",
            device_body(),
            StatusCode::NO_CONTENT,
        ),
        (
            "/internal/connector/accounts",
            device_body(),
            StatusCode::OK,
        ),
        (
            "/internal/connector/logout",
            json!({ "vault_id": vault(), "device_id": vault(), "network": "fake", "account_id": "a" }),
            StatusCode::NO_CONTENT,
        ),
        (
            "/internal/connector/login_start",
            json!({ "vault_id": vault(), "device_id": vault(), "network": "fake", "flow": "qr" }),
            StatusCode::OK,
        ),
        (
            "/internal/connector/login_input",
            json!({ "vault_id": vault(), "device_id": vault(), "login_id": vault(), "fields": {} }),
            StatusCode::NO_CONTENT,
        ),
        (
            "/internal/connector/login_cancel",
            json!({ "vault_id": vault(), "device_id": vault(), "login_id": vault() }),
            StatusCode::NO_CONTENT,
        ),
        (
            "/internal/connector/login_steps",
            json!({ "vault_id": vault(), "device_id": vault(), "login_id": vault(), "after": 0 }),
            StatusCode::OK,
        ),
    ];
    for (path, body, expected) in cases {
        let (status, _) = harness.ok(path, body).await;
        assert_eq!(status, expected, "{path}");
    }
    assert_eq!(
        harness.fake.calls(),
        vec![
            "networks",
            "cancel",
            "revoke",
            "accounts",
            "logout",
            "login_start",
            "login_input",
            "login_cancel",
            "login_steps"
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn enrollment_routes_reject_malformed_bodies_and_pass_service_rejections_through() {
    let harness = serve(Fake::default()).await;
    let (status, _) = harness
        .ok("/internal/connector/prepare", json!({ "vault_id": "nope" }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = harness
        .ok(
            "/internal/connector/prepare",
            json!({ "vault_id": vault(), "owner_device_id": vault() }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, value) = harness
        .ok(
            "/internal/connector/prepare",
            json!({ "vault_id": vault(), "owner_device_id": vault() }),
        )
        .await;
    assert_eq!(value["code"], "enrollment_active");
    assert_eq!(
        harness.fake.calls(),
        vec!["prepare".to_owned(), "prepare".to_owned()]
    );
}

#[tokio::test]
async fn an_open_login_refuses_a_second_start_with_409_login_active() {
    let fake = Fake {
        login_error: Some(|| LoginError::Busy),
        ..Fake::default()
    };
    let harness = serve(fake).await;
    let (status, value) = harness
        .ok(
            "/internal/connector/login_start",
            json!({ "vault_id": vault(), "device_id": vault(), "network": "fake", "flow": "qr" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["code"], "login_active");
}

#[tokio::test]
async fn login_steps_long_poll_is_capped_at_25_seconds_and_missing_logins_are_404() {
    let harness = serve(Fake::default()).await;
    let (status, _) = harness
        .ok(
            "/internal/connector/login_steps",
            json!({ "vault_id": vault(), "device_id": vault(), "login_id": vault(), "after": 3 }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        *harness.fake.waits.lock().unwrap(),
        vec![Duration::from_secs(25)]
    );
    assert_eq!(STEPS_WAIT_MAX, Duration::from_secs(25));

    let fake = Fake {
        login_error: Some(|| LoginError::NotFound),
        ..Fake::default()
    };
    let harness = serve(fake).await;
    let (status, value) = harness
        .ok(
            "/internal/connector/login_steps",
            json!({ "vault_id": vault(), "device_id": vault(), "login_id": vault(), "after": 0 }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["code"], "login_not_found");
}

#[test]
fn control_token_file_must_be_private_regular_and_bounded() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("control-token");
    std::fs::write(&path, format!("{TOKEN}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(load_control_token(&path).is_ok());

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        load_control_token(&path).is_err(),
        "group/world readable token accepted"
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();

    let link = dir.path().join("link");
    symlink(&path, &link).unwrap();
    assert!(load_control_token(&link).is_err(), "symlink accepted");

    let short = dir.path().join("short");
    std::fs::write(&short, "short").unwrap();
    std::fs::set_permissions(&short, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(load_control_token(&short).is_err(), "short token accepted");

    let big = dir.path().join("big");
    std::fs::write(&big, "x".repeat(8192)).unwrap();
    std::fs::set_permissions(&big, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(
        load_control_token(&big).is_err(),
        "oversized token accepted"
    );
}
