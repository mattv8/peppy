use axum::{
    Router,
    body::Body,
    extract::{Request as AxumRequest, State},
    http::{HeaderMap, Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use http_body_util::BodyExt;
use peppy_server::api::router;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{
    os::unix::fs::PermissionsExt,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{
    net::TcpListener,
    sync::{Mutex, Notify},
};
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;

type WorkerRequests = Arc<Mutex<Vec<(String, Value)>>>;

fn worker_config_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct Fixture {
    admin: PgPool,
    pool: PgPool,
    schema: String,
    vault: Uuid,
    owner: Uuid,
    device: Uuid,
    owner_token: String,
    device_token: String,
    session_token: String,
}

impl Fixture {
    async fn new() -> Self {
        let database_url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required");
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await
            .unwrap();
        let schema = format!("peppy_connectors_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await
            .unwrap();
        let mut url: Url = database_url.parse().unwrap();
        url.query_pairs_mut()
            .append_pair("options", &format!("-csearch_path={schema}"));
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .connect(url.as_str())
            .await
            .unwrap();
        peppy_server::MIGRATOR.run(&pool).await.unwrap();
        let vault = Uuid::new_v4();
        let owner = Uuid::new_v4();
        let device = Uuid::new_v4();
        let owner_token = "a".repeat(96);
        let device_token = "b".repeat(96);
        let session_token = "session-token".to_string();
        sqlx::query("INSERT INTO vaults(vault_id,public_key_profile,encrypted_vault_check_header,key_epoch,profile_fingerprint) VALUES($1,'{}',$2,1,$3)").bind(vault).bind(vec![1u8]).bind("11".repeat(32)).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch,name,kind) VALUES($1,$2,'owner','{}',$4,1,'owner','desktop'),($1,$3,'device','{}',$4,1,'device','desktop')").bind(vault).bind(owner).bind(device).bind("11".repeat(32)).execute(&pool).await.unwrap();
        for (token, id) in [(&owner_token, owner), (&device_token, device)] {
            sqlx::query(
                "INSERT INTO device_credentials(token_digest,vault_id,device_id) VALUES($1,$2,$3)",
            )
            .bind(Sha256::digest(token.as_bytes()).as_slice())
            .bind(vault)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("INSERT INTO vault_owners(vault_id,username,password_hash,is_admin,operation_id,request_digest) VALUES($1,'owner','hash',TRUE,$2,$3)").bind(vault).bind(Uuid::new_v4()).bind(vec![1u8; 32]).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO instance_sessions(token_digest,vault_id,expires_at) VALUES($1,$2,now()+interval '1 hour')").bind(Sha256::digest(session_token.as_bytes()).as_slice()).bind(vault).execute(&pool).await.unwrap();
        Self {
            admin,
            pool,
            schema,
            vault,
            owner,
            device,
            owner_token,
            device_token,
            session_token,
        }
    }

    async fn cleanup(self) {
        self.pool.close().await;
        let drop = format!("DROP SCHEMA {} CASCADE", self.schema);
        // Parallel fixtures migrate and drop schemas concurrently; Postgres may pick this DROP as a
        // deadlock victim, which rolls it back cleanly and is safe to retry.
        for attempt in 1.. {
            match sqlx::query(&drop).execute(&self.admin).await {
                Ok(_) => return,
                Err(sqlx::Error::Database(error))
                    if error.code().as_deref() == Some("40P01") && attempt < 5 =>
                {
                    tokio::time::sleep(Duration::from_millis(50 * attempt)).await;
                }
                Err(error) => panic!("drop test schema: {error}"),
            }
        }
    }
}

#[derive(Clone)]
struct WorkerState {
    requests: WorkerRequests,
    prepared_device: Arc<Mutex<Option<Uuid>>>,
    // One-shot: the next call to this path is recorded, then parks until `release` is notified.
    held_path: Arc<Mutex<Option<&'static str>>>,
    reached: Arc<Notify>,
    release: Arc<Notify>,
    // Answers cancel and revoke with 503 while set, as an unreachable worker would.
    refuse_cleanup: Arc<AtomicBool>,
}

struct FakeWorker {
    url: String,
    token: NamedTempFile,
    state: WorkerState,
}

impl FakeWorker {
    /// Parks the next call to `path` after it is recorded, until [`FakeWorker::release_held`].
    async fn hold(&self, path: &'static str) {
        *self.state.held_path.lock().await = Some(path);
    }

    async fn wait_until_held(&self) {
        tokio::time::timeout(Duration::from_secs(10), self.state.reached.notified())
            .await
            .expect("the held worker call must be reached");
    }

    fn release_held(&self) {
        self.state.release.notify_one();
    }

    fn refuse_cleanup(&self, refuse: bool) {
        self.state.refuse_cleanup.store(refuse, Ordering::SeqCst);
    }

    async fn bodies(&self, path: &str) -> Vec<Value> {
        self.state
            .requests
            .lock()
            .await
            .iter()
            .filter(|(recorded, _)| recorded.as_str() == path)
            .map(|(_, body)| body.clone())
            .collect()
    }
}

async fn fake_worker() -> FakeWorker {
    let state = WorkerState {
        requests: Arc::new(Mutex::new(Vec::new())),
        prepared_device: Arc::new(Mutex::new(None)),
        held_path: Arc::new(Mutex::new(None)),
        reached: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
        refuse_cleanup: Arc::new(AtomicBool::new(false)),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .fallback(any(handle_worker_request))
        .with_state(state.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let token = NamedTempFile::new().unwrap();
    std::fs::write(token.path(), "worker-token\n").unwrap();
    // The server refuses any control token file that is not exactly mode 0400.
    std::fs::set_permissions(token.path(), std::fs::Permissions::from_mode(0o400)).unwrap();
    FakeWorker {
        url: format!("http://{address}/"),
        token,
        state,
    }
}

fn network() -> Value {
    json!({"id":"fake","name":"Fake network","login_flows":[],"send_supported":true})
}

async fn handle_worker_request(State(state): State<WorkerState>, request: AxumRequest) -> Response {
    let path = request.uri().path().to_string();
    let bytes = request.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    state.requests.lock().await.push((path.clone(), body));
    let held = state.held_path.lock().await.take();
    if held == Some(path.as_str()) {
        state.reached.notify_one();
        state.release.notified().await;
    }
    match path.as_str() {
        "/internal/connector/networks" => axum::Json(json!({"networks":[network()]})).into_response(),
        "/internal/connector/prepare" => {
            let device_id = Uuid::new_v4();
            *state.prepared_device.lock().await = Some(device_id);
            axum::Json(json!({
                "operation_id": Uuid::new_v4(),
                "pairing": {
                    "version": 1,
                    "purpose": "connect_computer",
                    "origin": "https://peppy.test",
                    "invitation_id": Uuid::new_v4(),
                    "invitation_secret": "secret",
                    "recipient": {
                        "device": {
                            "device_id": device_id,
                            "kind": "desktop",
                            "name": "Peppy connector",
                            "signing_public_key": "key"
                        },
                        "credential_digest": "digest",
                        "requested_role": "device"
                    },
                    "recipient_transfer_public_key": "key",
                    "recipient_commitment": "commitment"
                }
            }))
            .into_response()
        }
        "/internal/connector/activate" => axum::Json(json!({"confirm":{"claim_token":"claim","device_signature":"signature","admission_signature":"admission"}})).into_response(),
        "/internal/connector/complete" => {
            let device_id = (*state.prepared_device.lock().await).expect("prepared before complete");
            axum::Json(json!({"device_id": device_id, "networks": ["fake"]})).into_response()
        }
        "/internal/connector/status" => axum::Json(json!({
            "state": "ready",
            "networks": [network()],
            "waiting_devices": [],
            "accounts": []
        }))
        .into_response(),
        "/internal/connector/cancel" | "/internal/connector/revoke"
            if state.refuse_cleanup.load(Ordering::SeqCst) =>
        {
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
        "/internal/connector/cancel" | "/internal/connector/revoke" => {
            StatusCode::NO_CONTENT.into_response()
        }
        "/internal/connector/login_cancel" | "/internal/connector/logout" => {
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

struct ReadOnlyPolicy;

impl peppy_server::api::AccessPolicy for ReadOnlyPolicy {
    fn authorize(
        &self,
        _principal: peppy_server::api::AccessPrincipal,
        operation: peppy_server::api::Operation,
    ) -> peppy_server::api::PolicyFuture<'_, bool> {
        use peppy_server::api::Operation;
        Box::pin(async move {
            matches!(
                operation,
                Operation::Read
                    | Operation::Sync
                    | Operation::Export
                    | Operation::Revoke
                    | Operation::AttachmentDelete
            )
        })
    }
}

#[tokio::test]
async fn read_only_policy_blocks_account_link_but_allows_cleanup() {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    sqlx::query(
        "INSERT INTO connector_devices(vault_id,device_id,networks) VALUES($1,$2,ARRAY['fake'])",
    )
    .bind(fixture.vault)
    .bind(fixture.device)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let config = peppy_server::config::Config {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_url: String::new(),
        release_identity: "connector-policy-test".into(),
        s3: None,
        public_api_url: None,
        vault_attachment_quota_bytes: 1,
        trusted_proxy_cidrs: vec![],
        replay_retention: Duration::from_secs(1),
        relay_url: None,
        mcp_worker_url: None,
        mcp_worker_token_file: None,
        connector_worker_url: Some(worker.url.parse().unwrap()),
        connector_worker_token_file: Some(worker.token.path().to_owned()),
        web_client: None,
        web_live_trusted_origin: None,
    };
    let server = peppy_server::ServerBuilder::new(config, fixture.pool.clone())
        .access_policy(Arc::new(ReadOnlyPolicy))
        .build()
        .await
        .unwrap();
    let router = server.router();
    let login = Uuid::new_v4();
    for (path, body, worker_path) in [
        (
            "/v1/connectors/login/start".to_string(),
            json!({"network":"fake","flow":"qr"}),
            "/internal/connector/login_start",
        ),
        (
            format!("/v1/connectors/login/{login}/input"),
            json!({"fields":{"code":"1234"}}),
            "/internal/connector/login_input",
        ),
    ] {
        let reply = owner_send(router.clone(), &fixture, Method::POST, &path, Some(body)).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
        assert_eq!(json_body(&reply)["code"], "operation_not_permitted");
        assert!(worker.bodies(worker_path).await.is_empty());
    }
    let status = owner_send(
        router.clone(),
        &fixture,
        Method::GET,
        "/v1/connectors",
        None,
    )
    .await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    assert_eq!(worker.bodies("/internal/connector/status").await.len(), 1);
    for (path, worker_path) in [
        (
            format!("/v1/connectors/login/{login}/cancel"),
            "/internal/connector/login_cancel",
        ),
        (
            "/v1/connectors/accounts/fake/account-1/logout".to_string(),
            "/internal/connector/logout",
        ),
    ] {
        let reply = owner_send(router.clone(), &fixture, Method::POST, &path, None).await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
        assert_eq!(worker.bodies(worker_path).await.len(), 1);
    }
    let reply = owner_send(
        router,
        &fixture,
        Method::POST,
        &format!("/v1/devices/{}/revoke", fixture.device),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    let revoked: bool = sqlx::query_scalar(
        "SELECT revoked_at IS NOT NULL FROM devices WHERE vault_id=$1 AND device_id=$2",
    )
    .bind(fixture.vault)
    .bind(fixture.device)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(revoked);
    fixture.cleanup().await;
}

/// Builds a router with the connector worker configured. The caller must hold the config lock.
fn router_for_worker(pool: PgPool, worker: &FakeWorker) -> Router {
    unsafe {
        std::env::set_var("PEPPY_CONNECTOR_WORKER_URL", &worker.url);
        std::env::set_var("PEPPY_CONNECTOR_WORKER_TOKEN_FILE", worker.token.path());
    }
    let router = router(pool);
    unsafe {
        std::env::remove_var("PEPPY_CONNECTOR_WORKER_URL");
        std::env::remove_var("PEPPY_CONNECTOR_WORKER_TOKEN_FILE");
    }
    router
}

/// Builds a router with no connector worker. The caller must hold the config lock.
fn router_without_worker(pool: PgPool) -> Router {
    unsafe {
        std::env::remove_var("PEPPY_CONNECTOR_WORKER_URL");
        std::env::remove_var("PEPPY_CONNECTOR_WORKER_TOKEN_FILE");
    }
    router(pool)
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

async fn send(
    router: Router,
    token: &str,
    session: Option<&str>,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Reply {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"));
    if let Some(session) = session {
        builder = builder.header("peppy-instance-session", session);
    }
    let body = match body {
        Some(body) => {
            builder = builder.header("content-type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response = router.oneshot(builder.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).into(),
    }
}

async fn owner_send(
    router: Router,
    fixture: &Fixture,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Reply {
    send(
        router,
        &fixture.owner_token,
        Some(&fixture.session_token),
        method,
        path,
        body,
    )
    .await
}

fn json_body(reply: &Reply) -> Value {
    serde_json::from_str(&reply.body).unwrap_or_else(|_| panic!("not JSON: {}", reply.body))
}

fn completion_request(operation: &str, vault: Uuid, device: &str) -> Value {
    json!({"operation_id": operation, "admission": {"vault_id": vault, "device_id": device, "role": "device", "material": {"profile": {}, "check_header": "check", "fingerprint": "11".repeat(32), "key_epoch": 1, "admission_public_key": "key"}}})
}

/// Inserts the consumed enrollment and worker device rows that completion checks for.
async fn install_worker_device(fixture: &Fixture, worker_device: &str) {
    let worker_device: Uuid = worker_device.parse().unwrap();
    sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch,name,kind) VALUES($1,$2,'device','{}',$3,1,'worker','desktop')")
        .bind(fixture.vault)
        .bind(worker_device)
        .bind("11".repeat(32))
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO computer_enrollments(id,vault_id,owner_device_id,origin,claim_token_digest,server_nonce,recipient_device_id,recipient_kind,recipient_name,recipient_signing_public_key,recipient_transfer_public_key,recipient_credential_digest,recipient_commitment,profile_fingerprint,key_epoch,state,expires_at) VALUES($1,$2,$3,'https://peppy.test',$4,$4,$5,'desktop','worker',$4,$4,$4,$4,$6,1,'consumed',now()+interval '1 hour')")
        .bind(Uuid::new_v4())
        .bind(fixture.vault)
        .bind(fixture.owner)
        .bind(vec![2u8; 32])
        .bind(worker_device)
        .bind("11".repeat(32))
        .execute(&fixture.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn unconfigured_worker_reports_unavailable_and_refuses_enablement() {
    let fixture = Fixture::new().await;
    let _config = worker_config_lock().lock().await;
    let router = router_without_worker(fixture.pool.clone());

    let status = owner_send(
        router.clone(),
        &fixture,
        Method::GET,
        "/v1/connectors",
        None,
    )
    .await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    let body = json_body(&status);
    assert_eq!(body["available"], json!(false));
    assert_eq!(body["workerReachable"], json!(false));
    assert_eq!(body["enabled"], json!(false));
    assert_eq!(body["networks"], json!([]));

    let prepare = owner_send(
        router,
        &fixture,
        Method::POST,
        "/v1/connectors/device/prepare",
        None,
    )
    .await;
    assert_eq!(
        prepare.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        prepare.body
    );
    assert!(
        prepare.body.contains("connector_unavailable"),
        "{}",
        prepare.body
    );
    fixture.cleanup().await;
}

#[tokio::test]
async fn only_the_owner_may_read_status_or_enable() {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    let config = worker_config_lock().lock().await;
    let router = router_for_worker(fixture.pool.clone(), &worker);
    drop(config);

    for (method, path) in [
        (Method::GET, "/v1/connectors"),
        (Method::POST, "/v1/connectors/device/prepare"),
    ] {
        let reply = send(
            router.clone(),
            &fixture.device_token,
            Some(&fixture.session_token),
            method,
            path,
            None,
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::FORBIDDEN,
            "{path}: {}",
            reply.body
        );
        assert!(
            reply.body.contains("owner_required"),
            "{path}: {}",
            reply.body
        );
    }
    assert!(
        worker
            .bodies("/internal/connector/prepare")
            .await
            .is_empty()
    );
    fixture.cleanup().await;
}

#[tokio::test]
async fn enable_flow_proxies_each_step_and_records_the_device() {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    let config = worker_config_lock().lock().await;
    let router = router_for_worker(fixture.pool.clone(), &worker);
    drop(config);

    let prepare = owner_send(
        router.clone(),
        &fixture,
        Method::POST,
        "/v1/connectors/device/prepare",
        Some(json!({})),
    )
    .await;
    assert_eq!(prepare.status, StatusCode::OK, "{}", prepare.body);
    let prepared = json_body(&prepare);
    let operation = prepared["operation_id"].as_str().unwrap().to_string();
    let worker_device = prepared["pairing"]["recipient"]["device"]["device_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        worker.bodies("/internal/connector/prepare").await,
        vec![json!({"vault_id": fixture.vault, "owner_device_id": fixture.owner})]
    );
    let state: String = sqlx::query_scalar("SELECT state FROM connector_operations WHERE id=$1")
        .bind(Uuid::parse_str(&operation).unwrap())
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(state, "prepared");

    let status = json!({"state":"approved","expires_in_seconds":60,"transcript":null,"encrypted_key_package":null,"transfer_nonce":null,"owner_proof":null});
    let activate = owner_send(
        router.clone(),
        &fixture,
        Method::POST,
        "/v1/connectors/device/activate",
        Some(json!({"operation_id": operation, "status": status})),
    )
    .await;
    assert_eq!(activate.status, StatusCode::OK, "{}", activate.body);
    assert_eq!(
        json_body(&activate)["confirm"]["claim_token"],
        json!("claim")
    );
    let activation = worker.bodies("/internal/connector/activate").await;
    assert_eq!(activation.len(), 1);
    assert_eq!(activation[0]["vault_id"], json!(fixture.vault));
    assert_eq!(activation[0]["operation_id"], json!(operation));
    assert_eq!(activation[0]["status"]["state"], json!("approved"));

    install_worker_device(&fixture, &worker_device).await;
    let complete = owner_send(
        router.clone(),
        &fixture,
        Method::POST,
        "/v1/connectors/device/complete",
        Some(completion_request(
            &operation,
            fixture.vault,
            &worker_device,
        )),
    )
    .await;
    assert_eq!(complete.status, StatusCode::OK, "{}", complete.body);
    let completed = json_body(&complete);
    assert_eq!(completed["enabled"], json!(true));
    assert_eq!(completed["deviceId"], json!(worker_device));
    let completion = worker.bodies("/internal/connector/complete").await;
    assert_eq!(completion.len(), 1);
    assert_eq!(completion[0]["vault_id"], json!(fixture.vault));
    assert_eq!(completion[0]["operation_id"], json!(operation));
    assert_eq!(
        completion[0]["admission"]["device_id"],
        json!(worker_device)
    );
    let (state, networks): (String, Vec<String>) = sqlx::query_as(
        "SELECT o.state,d.networks FROM connector_operations o JOIN connector_devices d ON d.vault_id=o.vault_id AND d.device_id=o.worker_device_id WHERE o.id=$1",
    )
    .bind(Uuid::parse_str(&operation).unwrap())
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(state, "completed");
    assert_eq!(networks, vec!["fake".to_string()]);
    fixture.cleanup().await;
}

#[tokio::test]
async fn status_proxies_the_enabled_device_and_marks_responses_no_store() {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    let config = worker_config_lock().lock().await;
    let router = router_for_worker(fixture.pool.clone(), &worker);
    drop(config);
    let worker_device = Uuid::new_v4();
    sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch,name,kind) VALUES($1,$2,'device','{}',$3,1,'worker','desktop')")
        .bind(fixture.vault)
        .bind(worker_device)
        .bind("11".repeat(32))
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO connector_devices(vault_id,device_id,networks) VALUES($1,$2,ARRAY['fake'])",
    )
    .bind(fixture.vault)
    .bind(worker_device)
    .execute(&fixture.pool)
    .await
    .unwrap();

    let reply = owner_send(router, &fixture, Method::GET, "/v1/connectors", None).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.headers["cache-control"], "no-store");
    let body = json_body(&reply);
    assert_eq!(body["available"], json!(true));
    assert_eq!(body["enabled"], json!(true));
    assert_eq!(body["deviceId"], json!(worker_device));
    assert_eq!(body["workerReachable"], json!(true));
    assert_eq!(body["status"], json!("ready"));
    assert_eq!(body["networks"][0]["id"], json!("fake"));
    assert_eq!(
        worker.bodies("/internal/connector/status").await,
        vec![json!({"vault_id": fixture.vault, "device_id": worker_device})]
    );
    fixture.cleanup().await;
}

#[tokio::test]
async fn oversized_device_bodies_are_refused_and_not_cached() {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    let config = worker_config_lock().lock().await;
    let router = router_for_worker(fixture.pool.clone(), &worker);
    drop(config);

    let padded = json!({"operation_id": Uuid::new_v4(), "pad": "x".repeat(17 * 1024)});
    let reply = owner_send(
        router,
        &fixture,
        Method::POST,
        "/v1/connectors/device/complete",
        Some(padded),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
    assert_eq!(reply.headers["cache-control"], "no-store");
    assert!(
        worker
            .bodies("/internal/connector/complete")
            .await
            .is_empty()
    );
    fixture.cleanup().await;
}

#[tokio::test]
async fn device_revocation_marks_the_connector_device_for_cleanup() {
    let fixture = Fixture::new().await;
    sqlx::query(
        "INSERT INTO connector_devices(vault_id,device_id,networks) VALUES($1,$2,ARRAY['fake'])",
    )
    .bind(fixture.vault)
    .bind(fixture.device)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let config = worker_config_lock().lock().await;
    // Without a worker there is no cleanup loop, so the pending flag stays where revocation set it.
    let router = router_without_worker(fixture.pool.clone());
    drop(config);

    let reply = owner_send(
        router,
        &fixture,
        Method::POST,
        &format!("/v1/devices/{}/revoke", fixture.device),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    let pending: bool = sqlx::query_scalar(
        "SELECT cleanup_pending FROM connector_devices WHERE vault_id=$1 AND device_id=$2",
    )
    .bind(fixture.vault)
    .bind(fixture.device)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(pending, "revocation must set cleanup_pending");
    fixture.cleanup().await;
}

#[tokio::test]
async fn cleanup_loop_asks_the_worker_to_revoke_pending_devices() {
    let fixture = Fixture::new().await;
    sqlx::query("INSERT INTO connector_devices(vault_id,device_id,networks,cleanup_pending) VALUES($1,$2,ARRAY['fake'],TRUE)")
        .bind(fixture.vault)
        .bind(fixture.device)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let worker = fake_worker().await;
    let config = worker_config_lock().lock().await;
    // The maintenance loop starts with the router and runs its first sweep immediately.
    let _router = router_for_worker(fixture.pool.clone(), &worker);
    drop(config);

    let expected = vec![json!({"vault_id": fixture.vault, "device_id": fixture.device})];
    tokio::time::timeout(Duration::from_secs(5), async {
        while worker.bodies("/internal/connector/revoke").await != expected {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the cleanup loop should ask the worker to revoke the device");
    let pending = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let pending: bool = sqlx::query_scalar(
                "SELECT cleanup_pending FROM connector_devices WHERE vault_id=$1 AND device_id=$2",
            )
            .bind(fixture.vault)
            .bind(fixture.device)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
            if !pending {
                return pending;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("a 204 revoke should clear cleanup_pending");
    assert!(!pending);
    fixture.cleanup().await;
}

#[tokio::test]
async fn deleting_an_enabled_vault_queues_connector_cleanup() {
    let fixture = Fixture::new().await;
    sqlx::query(
        "INSERT INTO connector_devices(vault_id,device_id,networks) VALUES($1,$2,ARRAY['fake'])",
    )
    .bind(fixture.vault)
    .bind(fixture.device)
    .execute(&fixture.pool)
    .await
    .unwrap();

    delete_vault(&fixture).await;
    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM connector_cleanup_jobs WHERE vault_id=$1")
            .bind(fixture.vault)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(queued, 1, "the enabled device's revoke is owed");
    fixture.cleanup().await;
}

/// Deletes the vault the way the server does: devices first, so their cascades run the connector
/// before-delete triggers, then the vault row.
async fn delete_vault(fixture: &Fixture) {
    for statement in [
        "DELETE FROM computer_enrollments WHERE vault_id=$1",
        "DELETE FROM device_credentials WHERE vault_id=$1",
        "DELETE FROM devices WHERE vault_id=$1",
        "DELETE FROM vaults WHERE vault_id=$1",
    ] {
        sqlx::query(statement)
            .bind(fixture.vault)
            .execute(&fixture.pool)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
}

const ACTIVATE: &str = "/internal/connector/activate";
const COMPLETE: &str = "/internal/connector/complete";
const CANCEL: &str = "/internal/connector/cancel";
const REVOKE: &str = "/internal/connector/revoke";

/// Parks a worker call, deletes the vault while it is parked, releases it, and checks that the
/// obligation survives until a sweep with the worker restored acknowledges cancel and revoke.
async fn vault_deleted_during_held_call(held: &'static str) {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    let config = worker_config_lock().lock().await;
    let router = router_for_worker(fixture.pool.clone(), &worker);
    drop(config);

    let prepare = owner_send(
        router.clone(),
        &fixture,
        Method::POST,
        "/v1/connectors/device/prepare",
        Some(json!({})),
    )
    .await;
    assert_eq!(prepare.status, StatusCode::OK, "{}", prepare.body);
    let prepared = json_body(&prepare);
    let operation = prepared["operation_id"].as_str().unwrap().to_string();
    let worker_device = prepared["pairing"]["recipient"]["device"]["device_id"]
        .as_str()
        .unwrap()
        .to_string();
    let status = json!({"state":"approved","expires_in_seconds":60,"transcript":null,"encrypted_key_package":null,"transfer_nonce":null,"owner_proof":null});
    if held == COMPLETE {
        let activate = owner_send(
            router.clone(),
            &fixture,
            Method::POST,
            "/v1/connectors/device/activate",
            Some(json!({"operation_id": operation, "status": status})),
        )
        .await;
        assert_eq!(activate.status, StatusCode::OK, "{}", activate.body);
        install_worker_device(&fixture, &worker_device).await;
    }

    // Refuse cleanup while the call is parked, so no sweep can clear the obligation early.
    worker.refuse_cleanup(true);
    worker.hold(held).await;
    let (path, body) = if held == ACTIVATE {
        (
            "/v1/connectors/device/activate",
            json!({"operation_id": operation, "status": status}),
        )
    } else {
        (
            "/v1/connectors/device/complete",
            completion_request(&operation, fixture.vault, &worker_device),
        )
    };
    let call = {
        let router = router.clone();
        let token = fixture.owner_token.clone();
        let session = fixture.session_token.clone();
        tokio::spawn(async move {
            send(
                router,
                &token,
                Some(&session),
                Method::POST,
                path,
                Some(body),
            )
            .await
        })
    };
    worker.wait_until_held().await;
    delete_vault(&fixture).await;
    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM connector_cleanup_jobs WHERE vault_id=$1")
            .bind(fixture.vault)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert!(
        queued >= 1,
        "the deletion must queue the owed cancel and revoke"
    );

    worker.release_held();
    let reply = call.await.unwrap();
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    let surviving: i64 =
        sqlx::query_scalar("SELECT count(*) FROM connector_cleanup_jobs WHERE vault_id=$1")
            .bind(fixture.vault)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert!(surviving >= 1, "the obligation outlives the vault");

    worker.refuse_cleanup(false);
    // A new router starts a maintenance loop whose first sweep runs immediately.
    let _router = router_for_worker(fixture.pool.clone(), &worker);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let remaining: i64 =
                sqlx::query_scalar("SELECT count(*) FROM connector_cleanup_jobs WHERE vault_id=$1")
                    .bind(fixture.vault)
                    .fetch_one(&fixture.pool)
                    .await
                    .unwrap();
            if remaining == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("a sweep with the worker restored must clear the obligation");
    let cancelled = worker
        .bodies("/internal/connector/cancel")
        .await
        .contains(&json!({"vault_id": fixture.vault, "owner_device_id": fixture.owner, "invitation_id": operation}));
    let revoked = worker
        .bodies("/internal/connector/revoke")
        .await
        .contains(&json!({"vault_id": fixture.vault, "device_id": worker_device}));
    assert!(cancelled, "cancel must reach the worker");
    assert!(revoked, "revoke must reach the worker");
    fixture.cleanup().await;
}

#[tokio::test]
async fn vault_deleted_during_activation_leaves_cleanup_for_the_sweep() {
    vault_deleted_during_held_call(ACTIVATE).await;
}

#[tokio::test]
async fn vault_deleted_during_completion_leaves_cleanup_for_the_sweep() {
    vault_deleted_during_held_call(COMPLETE).await;
}

/// Posts a bodyless request whose oversized body streams in without a content length, so the
/// limit must be enforced while the body arrives. The owner is authenticated, so only the body
/// limit can refuse it.
async fn assert_oversized_chunked_post_refused(router: Router, fixture: &Fixture, path: &str) {
    let chunks = futures_util::stream::iter(vec![Ok::<_, std::io::Error>(
        axum::body::Bytes::from(vec![b'x'; 17 * 1024]),
    )]);
    let request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("authorization", format!("Bearer {}", fixture.owner_token))
        .header("peppy-instance-session", fixture.session_token.as_str())
        .body(Body::from_stream(chunks))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE, "{path}");
}

#[tokio::test]
async fn oversized_chunked_bodyless_prepare_is_refused_before_the_worker() {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    let config = worker_config_lock().lock().await;
    let router = router_for_worker(fixture.pool.clone(), &worker);
    drop(config);

    assert_oversized_chunked_post_refused(router, &fixture, "/v1/connectors/device/prepare").await;
    assert!(
        worker
            .bodies("/internal/connector/prepare")
            .await
            .is_empty()
    );
    fixture.cleanup().await;
}

#[tokio::test]
async fn oversized_chunked_bodyless_login_cancel_is_refused_before_the_worker() {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    let config = worker_config_lock().lock().await;
    let router = router_for_worker(fixture.pool.clone(), &worker);
    drop(config);

    let path = format!("/v1/connectors/login/{}/cancel", Uuid::new_v4());
    assert_oversized_chunked_post_refused(router, &fixture, &path).await;
    assert!(
        worker
            .bodies("/internal/connector/login_cancel")
            .await
            .is_empty()
    );
    fixture.cleanup().await;
}

#[tokio::test]
async fn oversized_chunked_bodyless_logout_is_refused_before_the_worker() {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    let config = worker_config_lock().lock().await;
    let router = router_for_worker(fixture.pool.clone(), &worker);
    drop(config);

    let path = "/v1/connectors/accounts/fake/account-1/logout";
    assert_oversized_chunked_post_refused(router, &fixture, path).await;
    assert!(worker.bodies("/internal/connector/logout").await.is_empty());
    fixture.cleanup().await;
}

/// Runs prepare through the router and returns the operation id and the worker device id.
async fn prepare_operation(router: &Router, fixture: &Fixture) -> (String, String) {
    let prepare = owner_send(
        router.clone(),
        fixture,
        Method::POST,
        "/v1/connectors/device/prepare",
        Some(json!({})),
    )
    .await;
    assert_eq!(prepare.status, StatusCode::OK, "{}", prepare.body);
    let prepared = json_body(&prepare);
    (
        prepared["operation_id"].as_str().unwrap().to_string(),
        prepared["pairing"]["recipient"]["device"]["device_id"]
            .as_str()
            .unwrap()
            .to_string(),
    )
}

fn approved_status() -> Value {
    json!({"state":"approved","expires_in_seconds":60,"transcript":null,"encrypted_key_package":null,"transfer_nonce":null,"owner_proof":null})
}

/// Waits for a sweep to drain every cleanup job of the vault.
async fn wait_for_cleanup_drain(fixture: &Fixture) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let remaining: i64 =
                sqlx::query_scalar("SELECT count(*) FROM connector_cleanup_jobs WHERE vault_id=$1")
                    .bind(fixture.vault)
                    .fetch_one(&fixture.pool)
                    .await
                    .unwrap();
            if remaining == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("a sweep with the worker restored must drain the cleanup job");
}

#[tokio::test]
async fn deleting_a_vault_with_only_a_prepared_operation_queues_a_cancel_job() {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    let config = worker_config_lock().lock().await;
    let router = router_for_worker(fixture.pool.clone(), &worker);
    drop(config);

    let (operation, _) = prepare_operation(&router, &fixture).await;
    // Refuse cleanup so no sweep runs before the job's shape is checked.
    worker.refuse_cleanup(true);
    delete_vault(&fixture).await;
    let (revoke_device, operation_id): (bool, Option<Uuid>) = sqlx::query_as(
        "SELECT revoke_device,operation_id FROM connector_cleanup_jobs WHERE vault_id=$1",
    )
    .bind(fixture.vault)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(
        !revoke_device,
        "no device was installed, so only cancel is owed"
    );
    assert_eq!(operation_id, Some(Uuid::parse_str(&operation).unwrap()));

    worker.refuse_cleanup(false);
    let _router = router_for_worker(fixture.pool.clone(), &worker);
    wait_for_cleanup_drain(&fixture).await;
    assert!(
        worker
            .bodies(CANCEL)
            .await
            .contains(&json!({"vault_id": fixture.vault, "owner_device_id": fixture.owner, "invitation_id": operation}))
    );
    assert!(worker.bodies(REVOKE).await.is_empty(), "no revoke is owed");
    fixture.cleanup().await;
}

#[tokio::test]
async fn activation_is_refused_while_another_activation_or_completion_is_in_flight() {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    let config = worker_config_lock().lock().await;
    let router = router_for_worker(fixture.pool.clone(), &worker);
    drop(config);

    let (operation, worker_device) = prepare_operation(&router, &fixture).await;
    install_worker_device(&fixture, &worker_device).await;
    let activate_body = json!({"operation_id": operation, "status": approved_status()});
    let complete_body = completion_request(&operation, fixture.vault, &worker_device);

    worker.hold(ACTIVATE).await;
    let first = {
        let router = router.clone();
        let token = fixture.owner_token.clone();
        let session = fixture.session_token.clone();
        let body = activate_body.clone();
        tokio::spawn(async move {
            send(
                router,
                &token,
                Some(&session),
                Method::POST,
                "/v1/connectors/device/activate",
                Some(body),
            )
            .await
        })
    };
    worker.wait_until_held().await;

    let second = owner_send(
        router.clone(),
        &fixture,
        Method::POST,
        "/v1/connectors/device/activate",
        Some(activate_body),
    )
    .await;
    assert_eq!(second.status, StatusCode::CONFLICT, "{}", second.body);
    let completion = owner_send(
        router.clone(),
        &fixture,
        Method::POST,
        "/v1/connectors/device/complete",
        Some(complete_body.clone()),
    )
    .await;
    assert_eq!(
        completion.status,
        StatusCode::CONFLICT,
        "{}",
        completion.body
    );
    assert_eq!(
        worker.bodies(ACTIVATE).await.len(),
        1,
        "only the first call reaches the worker"
    );
    assert!(
        worker.bodies(COMPLETE).await.is_empty(),
        "complete waits for activate's worker call"
    );

    worker.release_held();
    let first = first.await.unwrap();
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);

    let complete = owner_send(
        router.clone(),
        &fixture,
        Method::POST,
        "/v1/connectors/device/complete",
        Some(complete_body),
    )
    .await;
    assert_eq!(complete.status, StatusCode::OK, "{}", complete.body);
    fixture.cleanup().await;
}
