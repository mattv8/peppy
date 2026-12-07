//! Private client for the connector worker's `/internal/connector/*` control API.
//!
//! The worker holds vault keys and third-party session keys, so every call is server-to-worker
//! only: a fixed path allowlist, a Bearer control token, no redirects, bounded bodies and a
//! per-path timeout. Renderers never see these wire shapes; routes map errors through
//! [`map_worker_error`].

use std::{path::Path, time::Duration};

use axum::http::StatusCode;
use futures_util::StreamExt;
use peppy_hosted_api::mcp::MCP_COMPLETE_REQUEST_TIMEOUT_MS;
use serde::{Serialize, de::DeserializeOwned};
use url::Url;

use crate::{
    api::ApiError,
    config::{Config, ConfigError},
};

const WORKER_BODY_LIMIT: usize = 64 * 1024;
const WORKER_ERROR_BODY_LIMIT: usize = 4 * 1024;
const WORKER_TOKEN_MAX_BYTES: usize = 4096;
const WORKER_URL_NAME: &str = "PEPPY_CONNECTOR_WORKER_URL";
const WORKER_TOKEN_FILE_NAME: &str = "PEPPY_CONNECTOR_WORKER_TOKEN_FILE";

/// Client errors that a route may pass through, by worker code. Anything else is a bad gateway.
const PASSTHROUGH_REJECTIONS: &[(&str, StatusCode)] = &[
    ("login_active", StatusCode::CONFLICT),
    // A worker serves one vault; another vault's enablement is refused.
    ("connector_in_use", StatusCode::CONFLICT),
    ("connector_at_capacity", StatusCode::CONFLICT),
    ("login_not_found", StatusCode::NOT_FOUND),
    ("login_input_invalid", StatusCode::BAD_REQUEST),
];

/// The closed set of worker endpoints. Adding a path requires a variant here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkerPath {
    Networks,
    Prepare,
    Activate,
    Complete,
    Cancel,
    Status,
    Revoke,
    LoginStart,
    LoginInput,
    LoginCancel,
    LoginSteps,
    Accounts,
    Logout,
}

impl WorkerPath {
    pub(crate) fn path(self) -> &'static str {
        match self {
            Self::Networks => "/internal/connector/networks",
            Self::Prepare => "/internal/connector/prepare",
            Self::Activate => "/internal/connector/activate",
            Self::Complete => "/internal/connector/complete",
            Self::Cancel => "/internal/connector/cancel",
            Self::Status => "/internal/connector/status",
            Self::Revoke => "/internal/connector/revoke",
            Self::LoginStart => "/internal/connector/login_start",
            Self::LoginInput => "/internal/connector/login_input",
            Self::LoginCancel => "/internal/connector/login_cancel",
            Self::LoginSteps => "/internal/connector/login_steps",
            Self::Accounts => "/internal/connector/accounts",
            Self::Logout => "/internal/connector/logout",
        }
    }

    pub(crate) fn timeout(self) -> Duration {
        match self {
            Self::LoginSteps => Duration::from_secs(30),
            Self::Complete => Duration::from_millis(MCP_COMPLETE_REQUEST_TIMEOUT_MS),
            // The worker waits up to 30 s for the bridge to confirm an account's erase.
            Self::Logout => Duration::from_secs(35),
            // Revocation logs out every account within the worker's 50 s budget.
            Self::Revoke => Duration::from_secs(60),
            Self::Networks
            | Self::Prepare
            | Self::Activate
            | Self::Cancel
            | Self::Status
            | Self::LoginStart
            | Self::LoginInput
            | Self::LoginCancel
            | Self::Accounts => Duration::from_secs(5),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WorkerError {
    /// Transport failure or a worker 5xx or 3xx response. Retryable by the client.
    Unavailable,
    Timeout,
    /// A body or header breaks the wire contract or a size cap.
    Invalid,
    /// A 4xx answer. `code` is the worker's short snake_case code, when it sent one.
    Rejected {
        status: u16,
        code: Option<String>,
    },
}

#[derive(Clone)]
pub(crate) struct ConnectorWorkerClient {
    url: Url,
    token: String,
    client: reqwest::Client,
}

impl ConnectorWorkerClient {
    /// Returns `None` when the connector worker is not configured.
    pub(crate) fn from_config(config: &Config) -> Result<Option<Self>, ConfigError> {
        let (url, token_file) = match (
            &config.connector_worker_url,
            &config.connector_worker_token_file,
        ) {
            (None, None) => return Ok(None),
            (Some(url), Some(token_file)) => (url.clone(), token_file.as_path()),
            _ => return Err(ConfigError::IncompleteConnectorWorker),
        };
        let token = read_control_token(token_file)?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| ConfigError::Invalid {
                name: WORKER_URL_NAME,
                message: "worker client could not be built".into(),
            })?;
        Ok(Some(Self { url, token, client }))
    }

    pub(crate) async fn post<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        path: WorkerPath,
        body: &Req,
    ) -> Result<Resp, WorkerError> {
        let response = self.send(path, body).await?;
        let bytes = read_bounded(response, WORKER_BODY_LIMIT).await?;
        serde_json::from_slice(&bytes).map_err(|_| WorkerError::Invalid)
    }

    pub(crate) async fn post_no_content<Req: Serialize>(
        &self,
        path: WorkerPath,
        body: &Req,
    ) -> Result<(), WorkerError> {
        let response = self.send(path, body).await?;
        if response.status() != StatusCode::NO_CONTENT {
            return Err(WorkerError::Invalid);
        }
        let bytes = read_bounded(response, WORKER_BODY_LIMIT).await?;
        if bytes.is_empty() {
            Ok(())
        } else {
            Err(WorkerError::Invalid)
        }
    }

    async fn send<Req: Serialize>(
        &self,
        path: WorkerPath,
        body: &Req,
    ) -> Result<reqwest::Response, WorkerError> {
        let body = serde_json::to_vec(body).map_err(|_| WorkerError::Invalid)?;
        if body.len() > WORKER_BODY_LIMIT {
            return Err(WorkerError::Invalid);
        }
        let url = self
            .url
            .join(path.path().trim_start_matches('/'))
            .map_err(|_| WorkerError::Invalid)?;
        let response = self
            .client
            .post(url)
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .timeout(path.timeout())
            .send()
            .await
            .map_err(|source| {
                if source.is_timeout() {
                    WorkerError::Timeout
                } else {
                    WorkerError::Unavailable
                }
            })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        if status.is_client_error() {
            let code = read_bounded(response, WORKER_ERROR_BODY_LIMIT)
                .await
                .ok()
                .and_then(|bytes| worker_error_code(&bytes));
            return Err(WorkerError::Rejected {
                status: status.as_u16(),
                code,
            });
        }
        Err(WorkerError::Unavailable)
    }
}

/// Maps a worker failure to the public response. Only allowlisted codes reach the client.
pub(crate) fn map_worker_error(error: WorkerError) -> ApiError {
    match error {
        // The worker is saturated; the code and detail stay private.
        WorkerError::Rejected { status: 429, .. } => {
            ApiError(StatusCode::TOO_MANY_REQUESTS, "connector_busy")
        }
        WorkerError::Unavailable => {
            ApiError(StatusCode::BAD_GATEWAY, "connector_worker_unavailable")
        }
        WorkerError::Timeout => ApiError(StatusCode::GATEWAY_TIMEOUT, "connector_worker_timeout"),
        WorkerError::Invalid => ApiError(StatusCode::BAD_GATEWAY, "connector_worker_invalid"),
        WorkerError::Rejected { status, code } => {
            let passthrough = code.as_deref().and_then(|code| {
                PASSTHROUGH_REJECTIONS
                    .iter()
                    .find(|(allowed, _)| *allowed == code)
            });
            match passthrough {
                Some((code, expected)) if expected.as_u16() == status => ApiError(*expected, code),
                _ => ApiError(StatusCode::BAD_GATEWAY, "connector_worker_rejected"),
            }
        }
    }
}

/// Reads the control token through one descriptor: open without following symlinks, then check
/// that very descriptor (regular file, no permission bits beyond 0400, owned by this process),
/// then read at most one byte past the cap from it. Nothing is re-resolved by path after open.
fn read_control_token(path: &Path) -> Result<String, ConfigError> {
    use std::io::Read;

    let invalid = |message: &'static str| ConfigError::Invalid {
        name: WORKER_TOKEN_FILE_NAME,
        message: message.into(),
    };
    let file = open_token_file(path).map_err(|_| invalid("must reference a readable file"))?;
    let metadata = file
        .metadata()
        .map_err(|_| invalid("must reference a readable file"))?;
    if !metadata.is_file() || !token_file_is_private(&metadata) {
        return Err(invalid(
            "must be a regular file with mode 0400 owned by the server",
        ));
    }
    let mut bytes = Vec::new();
    file.take(WORKER_TOKEN_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid("must be readable"))?;
    if bytes.len() > WORKER_TOKEN_MAX_BYTES {
        return Err(invalid("must contain a control token"));
    }
    let token = String::from_utf8(bytes).map_err(|_| invalid("must contain a control token"))?;
    let token = token.trim();
    if token.is_empty() {
        return Err(invalid("must contain a control token"));
    }
    Ok(token.to_owned())
}

#[cfg(unix)]
fn open_token_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(not(unix))]
fn open_token_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

#[cfg(unix)]
fn token_file_is_private(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // Only the owner read bit may be set, and the file must belong to this process's user.
    metadata.mode() & 0o7777 & !0o400 == 0 && metadata.uid() == effective_uid()
}

#[cfg(not(unix))]
fn token_file_is_private(_metadata: &std::fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn effective_uid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid takes no arguments, cannot fail, and reads no caller-owned memory.
    unsafe { geteuid() }
}

async fn read_bounded(response: reqwest::Response, limit: usize) -> Result<Vec<u8>, WorkerError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(WorkerError::Invalid);
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|source| {
            if source.is_timeout() {
                WorkerError::Timeout
            } else {
                WorkerError::Invalid
            }
        })?;
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(WorkerError::Invalid);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn worker_error_code(bytes: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let code = value.get("code")?.as_str()?;
    (code.len() <= 64
        && code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'_'))
    .then(|| code.to_owned())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    use peppy_hosted_api::connectors::{
        ConnectorWorkerEmptyRequest, ConnectorWorkerLoginInputRequest,
        ConnectorWorkerNetworksResponse, ConnectorWorkerRevokeRequest,
        ConnectorWorkerStatusRequest,
    };

    use super::*;

    const TOKEN: &str = "test-control-token";
    const VAULT: &str = "00000000-0000-0000-0000-000000000001";
    const DEVICE: &str = "00000000-0000-0000-0000-000000000002";

    fn client(url: Url) -> ConnectorWorkerClient {
        ConnectorWorkerClient {
            url,
            token: TOKEN.into(),
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }

    fn response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn no_content() -> String {
        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
    }

    /// Serves one canned response per connection and records each raw request.
    async fn fake_worker(responses: Vec<String>) -> (Url, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        tokio::spawn(async move {
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_request(&mut socket).await;
                recorded.lock().unwrap().push(request);
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.ok();
            }
        });
        (url, seen)
    }

    async fn read_request(socket: &mut TcpStream) -> String {
        let mut buffer = Vec::new();
        loop {
            let mut chunk = [0_u8; 1024];
            let read = socket.read(&mut chunk).await.unwrap();
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buffer[..end]).to_lowercase();
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if buffer.len() >= end + 4 + length {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buffer).into_owned()
    }

    fn unreachable_url() -> Url {
        Url::parse("http://127.0.0.1:1/").unwrap()
    }

    fn networks_body() -> ConnectorWorkerEmptyRequest {
        ConnectorWorkerEmptyRequest {}
    }

    #[test]
    fn worker_paths_are_the_internal_allowlist_with_documented_timeouts() {
        let cases = [
            (WorkerPath::Networks, "/internal/connector/networks", 5),
            (WorkerPath::Prepare, "/internal/connector/prepare", 5),
            (WorkerPath::Activate, "/internal/connector/activate", 5),
            (WorkerPath::Complete, "/internal/connector/complete", 45),
            (WorkerPath::Cancel, "/internal/connector/cancel", 5),
            (WorkerPath::Status, "/internal/connector/status", 5),
            (WorkerPath::Revoke, "/internal/connector/revoke", 60),
            (WorkerPath::LoginStart, "/internal/connector/login_start", 5),
            (WorkerPath::LoginInput, "/internal/connector/login_input", 5),
            (
                WorkerPath::LoginCancel,
                "/internal/connector/login_cancel",
                5,
            ),
            (
                WorkerPath::LoginSteps,
                "/internal/connector/login_steps",
                30,
            ),
            (WorkerPath::Accounts, "/internal/connector/accounts", 5),
            (WorkerPath::Logout, "/internal/connector/logout", 35),
        ];
        for (path, expected, seconds) in cases {
            assert_eq!(path.path(), expected);
            assert_eq!(path.timeout(), Duration::from_secs(seconds), "{expected}");
        }
    }

    #[tokio::test]
    async fn post_sends_bearer_token_and_parses_the_response() {
        let (url, seen) = fake_worker(vec![response("200 OK", r#"{"networks":[]}"#)]).await;
        let parsed: ConnectorWorkerNetworksResponse = client(url)
            .post(WorkerPath::Networks, &networks_body())
            .await
            .unwrap();
        assert!(parsed.networks.is_empty());
        let request = seen.lock().unwrap()[0].clone();
        assert!(request.starts_with("POST /internal/connector/networks HTTP/1.1"));
        assert!(
            request
                .to_lowercase()
                .contains(&format!("authorization: bearer {TOKEN}"))
        );
        assert!(request.ends_with("{}"));
    }

    #[tokio::test]
    async fn post_no_content_accepts_only_an_empty_204() {
        let (url, _) = fake_worker(vec![no_content()]).await;
        let body = ConnectorWorkerRevokeRequest {
            vault_id: VAULT.parse().unwrap(),
            device_id: DEVICE.parse().unwrap(),
        };
        client(url)
            .post_no_content(WorkerPath::Revoke, &body)
            .await
            .unwrap();

        let (url, _) = fake_worker(vec![response("200 OK", "{}")]).await;
        let error = client(url)
            .post_no_content(WorkerPath::Revoke, &body)
            .await
            .unwrap_err();
        assert_eq!(error, WorkerError::Invalid);
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let (url, seen) = fake_worker(vec![
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into(),
        ])
        .await;
        let error = client(url)
            .post::<_, ConnectorWorkerNetworksResponse>(WorkerPath::Networks, &networks_body())
            .await
            .unwrap_err();
        assert_eq!(error, WorkerError::Unavailable);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn client_errors_keep_only_the_worker_code() {
        let (url, _) =
            fake_worker(vec![response("409 Conflict", r#"{"code":"login_active"}"#)]).await;
        let error = client(url)
            .post::<_, ConnectorWorkerNetworksResponse>(WorkerPath::Networks, &networks_body())
            .await
            .unwrap_err();
        assert_eq!(
            error,
            WorkerError::Rejected {
                status: 409,
                code: Some("login_active".into())
            }
        );
        let (url, _) = fake_worker(vec![response(
            "400 Bad Request",
            r#"{"code":"Not Safe!","detail":"secret"}"#,
        )])
        .await;
        let error = client(url)
            .post::<_, ConnectorWorkerNetworksResponse>(WorkerPath::Networks, &networks_body())
            .await
            .unwrap_err();
        assert_eq!(
            error,
            WorkerError::Rejected {
                status: 400,
                code: None
            }
        );
    }

    #[tokio::test]
    async fn capacity_conflict_is_passed_through_without_worker_detail() {
        let (url, seen) = fake_worker(vec![
            response(
                "409 Conflict",
                r#"{"code":"connector_at_capacity","detail":"private"}"#,
            ),
            response(
                "409 Conflict",
                r#"{"code":"worker_private","detail":"secret"}"#,
            ),
        ])
        .await;
        let worker = client(url);
        let error = worker
            .post::<_, ConnectorWorkerNetworksResponse>(WorkerPath::Prepare, &networks_body())
            .await
            .unwrap_err();
        let ApiError(status, code) = map_worker_error(error);
        assert_eq!(
            (status, code),
            (StatusCode::CONFLICT, "connector_at_capacity")
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
        let error = worker
            .post::<_, ConnectorWorkerNetworksResponse>(WorkerPath::Prepare, &networks_body())
            .await
            .unwrap_err();
        let ApiError(status, code) = map_worker_error(error);
        assert_eq!(
            (status, code),
            (StatusCode::BAD_GATEWAY, "connector_worker_rejected")
        );
        assert_eq!(seen.lock().unwrap().len(), 2);
        let ApiError(status, code) = map_worker_error(WorkerError::Rejected {
            status: 400,
            code: Some("connector_at_capacity".into()),
        });
        assert_eq!(
            (status, code),
            (StatusCode::BAD_GATEWAY, "connector_worker_rejected")
        );
    }

    #[tokio::test]
    async fn server_errors_are_unavailable() {
        let (url, _) = fake_worker(vec![response("500 Internal Server Error", "{}")]).await;
        let error = client(url)
            .post::<_, ConnectorWorkerNetworksResponse>(WorkerPath::Networks, &networks_body())
            .await
            .unwrap_err();
        assert_eq!(error, WorkerError::Unavailable);
    }

    #[tokio::test]
    async fn oversized_responses_are_invalid_before_being_read() {
        let body = "a".repeat(WORKER_BODY_LIMIT + 1);
        let (url, _) = fake_worker(vec![response("200 OK", &body)]).await;
        let error = client(url)
            .post::<_, ConnectorWorkerNetworksResponse>(WorkerPath::Networks, &networks_body())
            .await
            .unwrap_err();
        assert_eq!(error, WorkerError::Invalid);
    }

    #[tokio::test]
    async fn oversized_requests_are_refused_without_contacting_the_worker() {
        let body = ConnectorWorkerLoginInputRequest {
            vault_id: VAULT.parse().unwrap(),
            device_id: DEVICE.parse().unwrap(),
            login_id: DEVICE.parse().unwrap(),
            fields: [("code".to_owned(), "x".repeat(WORKER_BODY_LIMIT))].into(),
        };
        let error = client(unreachable_url())
            .post_no_content(WorkerPath::LoginInput, &body)
            .await
            .unwrap_err();
        assert_eq!(error, WorkerError::Invalid);
    }

    #[tokio::test]
    async fn unreachable_worker_is_unavailable() {
        let error = client(unreachable_url())
            .post::<_, ConnectorWorkerNetworksResponse>(WorkerPath::Networks, &networks_body())
            .await
            .unwrap_err();
        assert_eq!(error, WorkerError::Unavailable);
    }

    #[tokio::test]
    async fn worker_rate_limits_are_busy_and_redacted() {
        let (url, _) = fake_worker(vec![response(
            "429 Too Many Requests",
            r#"{"code":"login_active","detail":"secret"}"#,
        )])
        .await;
        let error = client(url)
            .post::<_, ConnectorWorkerNetworksResponse>(WorkerPath::Networks, &networks_body())
            .await
            .unwrap_err();
        assert_eq!(
            error,
            WorkerError::Rejected {
                status: 429,
                code: Some("login_active".into())
            }
        );
        let ApiError(status, code) = map_worker_error(error);
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(code, "connector_busy");
    }

    #[tokio::test]
    async fn stalled_response_bodies_are_gateway_timeouts() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{",
                )
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let error = client(url)
            .post::<_, ConnectorWorkerNetworksResponse>(WorkerPath::Networks, &networks_body())
            .await
            .unwrap_err();
        assert_eq!(error, WorkerError::Timeout);
        let ApiError(status, code) = map_worker_error(error);
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(code, "connector_worker_timeout");
    }

    #[test]
    fn worker_errors_map_to_bounded_api_errors() {
        let cases = [
            (
                WorkerError::Rejected {
                    status: 429,
                    code: None,
                },
                StatusCode::TOO_MANY_REQUESTS,
                "connector_busy",
            ),
            (
                WorkerError::Unavailable,
                StatusCode::BAD_GATEWAY,
                "connector_worker_unavailable",
            ),
            (
                WorkerError::Timeout,
                StatusCode::GATEWAY_TIMEOUT,
                "connector_worker_timeout",
            ),
            (
                WorkerError::Invalid,
                StatusCode::BAD_GATEWAY,
                "connector_worker_invalid",
            ),
            (
                WorkerError::Rejected {
                    status: 409,
                    code: Some("login_active".into()),
                },
                StatusCode::CONFLICT,
                "login_active",
            ),
            (
                WorkerError::Rejected {
                    status: 409,
                    code: Some("connector_in_use".into()),
                },
                StatusCode::CONFLICT,
                "connector_in_use",
            ),
            (
                WorkerError::Rejected {
                    status: 409,
                    code: Some("unlisted".into()),
                },
                StatusCode::BAD_GATEWAY,
                "connector_worker_rejected",
            ),
            (
                WorkerError::Rejected {
                    status: 404,
                    code: Some("login_active".into()),
                },
                StatusCode::BAD_GATEWAY,
                "connector_worker_rejected",
            ),
        ];
        for (error, status, code) in cases {
            let ApiError(actual_status, actual_code) = map_worker_error(error.clone());
            assert_eq!(actual_status, status, "{error:?}");
            assert_eq!(actual_code, code, "{error:?}");
        }
    }

    fn config(url: Option<Url>, token_file: Option<std::path::PathBuf>) -> Config {
        Config {
            bind_addr: "127.0.0.1:8080".parse().unwrap(),
            database_url: String::new(),
            release_identity: "test".into(),
            s3: None,
            public_api_url: None,
            vault_attachment_quota_bytes: 1,
            trusted_proxy_cidrs: vec![],
            replay_retention: Duration::from_secs(1),
            relay_url: None,
            mcp_worker_url: None,
            mcp_worker_token_file: None,
            connector_worker_url: url,
            connector_worker_token_file: token_file,
            web_client: None,
            web_live_trusted_origin: None,
        }
    }

    #[test]
    fn client_is_absent_unless_configured() {
        assert!(
            ConnectorWorkerClient::from_config(&config(None, None))
                .unwrap()
                .is_none()
        );
        let error = ConnectorWorkerClient::from_config(&config(Some(unreachable_url()), None))
            .err()
            .unwrap();
        assert!(matches!(error, ConfigError::IncompleteConnectorWorker));
    }

    #[cfg(unix)]
    #[test]
    fn token_file_must_be_mode_0400_and_is_trimmed() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("connector-token");
        std::fs::write(&path, format!("{TOKEN}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let error = ConnectorWorkerClient::from_config(&config(
            Some(unreachable_url()),
            Some(path.clone()),
        ))
        .err()
        .unwrap();
        assert!(matches!(
            error,
            ConfigError::Invalid {
                name: WORKER_TOKEN_FILE_NAME,
                ..
            }
        ));

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        let loaded =
            ConnectorWorkerClient::from_config(&config(Some(unreachable_url()), Some(path)))
                .unwrap()
                .unwrap();
        assert_eq!(loaded.token, TOKEN);
    }

    #[cfg(unix)]
    #[test]
    fn token_file_refuses_symlinks_loose_modes_and_oversized_files() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let refused = |path: std::path::PathBuf| {
            matches!(
                ConnectorWorkerClient::from_config(&config(Some(unreachable_url()), Some(path))),
                Err(ConfigError::Invalid {
                    name: WORKER_TOKEN_FILE_NAME,
                    ..
                })
            )
        };
        let directory = tempfile::tempdir().unwrap();
        let real = directory.path().join("real-token");
        std::fs::write(&real, format!("{TOKEN}\n")).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o400)).unwrap();
        let link = directory.path().join("linked-token");
        symlink(&real, &link).unwrap();
        assert!(refused(link), "a symlink must not be followed");

        let loose = directory.path().join("loose-token");
        std::fs::write(&loose, format!("{TOKEN}\n")).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(refused(loose), "group-readable tokens must be refused");

        let oversized = directory.path().join("oversized-token");
        std::fs::write(&oversized, "x".repeat(WORKER_TOKEN_MAX_BYTES + 1)).unwrap();
        std::fs::set_permissions(&oversized, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(refused(oversized), "oversized token files must be refused");
    }

    #[test]
    fn wire_requests_serialize_as_snake_case_json() {
        let body = serde_json::to_value(ConnectorWorkerStatusRequest {
            vault_id: VAULT.parse().unwrap(),
            device_id: DEVICE.parse().unwrap(),
        })
        .unwrap();
        assert_eq!(body, json!({"vault_id": VAULT, "device_id": DEVICE}));
    }
}
