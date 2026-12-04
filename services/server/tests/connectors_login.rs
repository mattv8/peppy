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
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    sync::{
        Arc, Mutex as StdMutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{net::TcpListener, sync::Mutex};
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;

const LOGIN_ID: &str = "7d2c1f7e-3b1a-4f5e-9a57-0c8e2a1b9d10";
const QR_SENTINEL: &str = "QR-SENTINEL-7f3a";
const INPUT_SENTINEL: &str = "INPUT-SENTINEL-91bc";
const CODE_SENTINEL: &str = "CODE-SENTINEL-2e6d";

fn worker_config_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct Fixture {
    admin: PgPool,
    pool: PgPool,
    schema: String,
    vault: Uuid,
    device: Uuid,
    owner_token: String,
    device_token: String,
}

impl Fixture {
    async fn new() -> Self {
        let database_url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required");
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await
            .unwrap();
        let schema = format!("peppy_connectors_login_{}", Uuid::new_v4().simple());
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
        Self {
            admin,
            pool,
            schema,
            vault,
            device,
            owner_token,
            device_token,
        }
    }

    async fn enable_connector(&self) {
        sqlx::query("INSERT INTO connector_devices(vault_id,device_id,networks) VALUES($1,$2,ARRAY['whatsapp'])")
            .bind(self.vault)
            .bind(self.device)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn cleanup(self) {
        self.pool.close().await;
        let drop = format!("DROP SCHEMA {} CASCADE", self.schema);
        // Parallel fixtures migrate and drop schemas concurrently; retry deadlock victims.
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
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    responses: Arc<Mutex<HashMap<String, (StatusCode, Value)>>>,
    steps_arrived: Arc<AtomicUsize>,
    steps_gate_open: Arc<AtomicBool>,
}

struct FakeWorker {
    url: String,
    token: NamedTempFile,
    state: WorkerState,
}

impl FakeWorker {
    async fn respond(&self, path: &str, status: StatusCode, body: Value) {
        self.state
            .responses
            .lock()
            .await
            .insert(path.to_owned(), (status, body));
    }

    async fn calls(&self, path: &str) -> Vec<Value> {
        self.state
            .calls
            .lock()
            .await
            .iter()
            .filter(|(recorded, _)| recorded == path)
            .map(|(_, body)| body.clone())
            .collect()
    }
}

async fn fake_worker() -> FakeWorker {
    let responses = HashMap::from([
        (
            "/internal/connector/login_start".to_owned(),
            (StatusCode::OK, json!({ "login_id": LOGIN_ID })),
        ),
        (
            "/internal/connector/login_input".to_owned(),
            (StatusCode::NO_CONTENT, Value::Null),
        ),
        (
            "/internal/connector/login_cancel".to_owned(),
            (StatusCode::NO_CONTENT, Value::Null),
        ),
        (
            "/internal/connector/login_steps".to_owned(),
            (
                StatusCode::OK,
                json!({ "steps": [{ "seq": 1, "step": {
                    "type": "display_qr", "data": QR_SENTINEL, "expiresAt": "2026-12-04T12:05:00Z"
                } }] }),
            ),
        ),
        (
            "/internal/connector/accounts".to_owned(),
            (
                StatusCode::OK,
                json!({ "accounts": [{
                    "network": "whatsapp", "accountId": "acc-1", "displayName": "Ada", "state": "connected"
                }] }),
            ),
        ),
        (
            "/internal/connector/logout".to_owned(),
            (StatusCode::NO_CONTENT, Value::Null),
        ),
    ]);
    let state = WorkerState {
        calls: Arc::new(Mutex::new(Vec::new())),
        responses: Arc::new(Mutex::new(responses)),
        steps_arrived: Arc::new(AtomicUsize::new(0)),
        steps_gate_open: Arc::new(AtomicBool::new(true)),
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
    std::fs::write(token.path(), "worker-token").unwrap();
    std::fs::set_permissions(token.path(), std::fs::Permissions::from_mode(0o400)).unwrap();
    FakeWorker {
        url: format!("http://{address}/"),
        token,
        state,
    }
}

async fn handle_worker_request(State(state): State<WorkerState>, request: AxumRequest) -> Response {
    let path = request.uri().path().to_string();
    let bytes = request.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    state.calls.lock().await.push((path.clone(), body));
    if path.ends_with("/login_steps") {
        state.steps_arrived.fetch_add(1, Ordering::SeqCst);
        while !state.steps_gate_open.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    let (status, value) = state
        .responses
        .lock()
        .await
        .get(&path)
        .cloned()
        .unwrap_or((StatusCode::NOT_FOUND, json!({ "code": "unexpected_path" })));
    if status == StatusCode::NO_CONTENT {
        return status.into_response();
    }
    (status, axum::Json(value)).into_response()
}

/// Builds the public router with the fake worker configured. The router reads the worker
/// environment while it is built, so the process-wide lock is held for that step only.
async fn router_for(pool: PgPool, worker: &FakeWorker) -> Router {
    let _guard = worker_config_lock().lock().await;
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

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

fn request(token: &str, method: Method, path: &str, body: Option<Vec<u8>>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"));
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    builder.body(Body::from(body.unwrap_or_default())).unwrap()
}

async fn send(router: &Router, request: Request<Body>) -> Reply {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

async fn post_json(router: &Router, token: &str, path: &str, body: &Value) -> Reply {
    send(
        router,
        request(
            token,
            Method::POST,
            path,
            Some(body.to_string().into_bytes()),
        ),
    )
    .await
}

fn start_body() -> Value {
    json!({ "network": "whatsapp", "flow": "qr" })
}

fn input_path() -> String {
    format!("/v1/connectors/login/{LOGIN_ID}/input")
}

fn steps_path(after: u64) -> String {
    format!("/v1/connectors/login/{LOGIN_ID}/steps?after={after}")
}

fn expected_scope(fixture: &Fixture) -> Value {
    json!({ "vault_id": fixture.vault, "device_id": fixture.device })
}

fn merge(base: &Value, extra: Value) -> Value {
    let mut merged = base.clone();
    merged
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    merged
}

#[tokio::test]
async fn owner_routes_proxy_the_exact_worker_bodies() {
    let fixture = Fixture::new().await;
    fixture.enable_connector().await;
    let worker = fake_worker().await;
    let router = router_for(fixture.pool.clone(), &worker).await;
    let scope = expected_scope(&fixture);
    let token = fixture.owner_token.clone();

    let start = post_json(&router, &token, "/v1/connectors/login/start", &start_body()).await;
    assert_eq!(start.status, StatusCode::OK);
    assert_eq!(start.json(), json!({ "loginId": LOGIN_ID }));
    assert_eq!(
        worker.calls("/internal/connector/login_start").await,
        vec![merge(&scope, start_body())]
    );

    let fields = json!({ "fields": { "phone": INPUT_SENTINEL } });
    let input = post_json(&router, &token, &input_path(), &fields).await;
    assert_eq!(input.status, StatusCode::NO_CONTENT);
    assert_eq!(
        worker.calls("/internal/connector/login_input").await,
        vec![merge(
            &scope,
            json!({ "login_id": LOGIN_ID, "fields": { "phone": INPUT_SENTINEL } })
        )]
    );

    let cancel = send(
        &router,
        request(
            &token,
            Method::POST,
            &format!("/v1/connectors/login/{LOGIN_ID}/cancel"),
            None,
        ),
    )
    .await;
    assert_eq!(cancel.status, StatusCode::NO_CONTENT);
    assert_eq!(
        worker.calls("/internal/connector/login_cancel").await,
        vec![merge(&scope, json!({ "login_id": LOGIN_ID }))]
    );

    let steps = send(&router, request(&token, Method::GET, &steps_path(7), None)).await;
    assert_eq!(steps.status, StatusCode::OK);
    assert_eq!(steps.json()["steps"][0]["seq"], json!(1));
    assert_eq!(
        worker.calls("/internal/connector/login_steps").await,
        vec![merge(&scope, json!({ "login_id": LOGIN_ID, "after": 7 }))]
    );

    let accounts = send(
        &router,
        request(&token, Method::GET, "/v1/connectors/accounts", None),
    )
    .await;
    assert_eq!(accounts.status, StatusCode::OK);
    assert_eq!(
        accounts.json(),
        json!({ "accounts": [{
            "network": "whatsapp", "accountId": "acc-1", "displayName": "Ada", "state": "connected"
        }] })
    );
    assert_eq!(
        worker.calls("/internal/connector/accounts").await,
        vec![scope.clone()]
    );

    let logout = send(
        &router,
        request(
            &token,
            Method::POST,
            "/v1/connectors/accounts/whatsapp/acc-1/logout",
            None,
        ),
    )
    .await;
    assert_eq!(logout.status, StatusCode::NO_CONTENT);
    assert_eq!(
        worker.calls("/internal/connector/logout").await,
        vec![merge(
            &scope,
            json!({ "network": "whatsapp", "account_id": "acc-1" })
        )]
    );

    fixture.cleanup().await;
}

#[tokio::test]
async fn every_connector_login_route_is_owner_only() {
    let fixture = Fixture::new().await;
    fixture.enable_connector().await;
    let worker = fake_worker().await;
    let router = router_for(fixture.pool.clone(), &worker).await;
    let token = fixture.device_token.clone();

    let replies = [
        post_json(&router, &token, "/v1/connectors/login/start", &start_body()).await,
        post_json(&router, &token, &input_path(), &json!({ "fields": {} })).await,
        send(
            &router,
            request(
                &token,
                Method::POST,
                &format!("/v1/connectors/login/{LOGIN_ID}/cancel"),
                None,
            ),
        )
        .await,
        send(&router, request(&token, Method::GET, &steps_path(0), None)).await,
        send(
            &router,
            request(&token, Method::GET, "/v1/connectors/accounts", None),
        )
        .await,
        send(
            &router,
            request(
                &token,
                Method::POST,
                "/v1/connectors/accounts/whatsapp/acc-1/logout",
                None,
            ),
        )
        .await,
    ];
    for reply in replies {
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(reply.json(), json!({ "code": "owner_required" }));
    }
    assert!(
        worker
            .calls("/internal/connector/login_start")
            .await
            .is_empty()
    );

    fixture.cleanup().await;
}

#[tokio::test]
async fn routes_refuse_when_no_connector_is_enabled() {
    let fixture = Fixture::new().await;
    let worker = fake_worker().await;
    let router = router_for(fixture.pool.clone(), &worker).await;
    let token = fixture.owner_token.clone();

    let start = post_json(&router, &token, "/v1/connectors/login/start", &start_body()).await;
    assert_eq!(start.status, StatusCode::CONFLICT);
    assert_eq!(start.json(), json!({ "code": "connector_not_enabled" }));
    let accounts = send(
        &router,
        request(&token, Method::GET, "/v1/connectors/accounts", None),
    )
    .await;
    assert_eq!(accounts.status, StatusCode::CONFLICT);
    assert_eq!(accounts.json(), json!({ "code": "connector_not_enabled" }));
    assert!(
        worker
            .calls("/internal/connector/accounts")
            .await
            .is_empty()
    );

    fixture.cleanup().await;
}

#[tokio::test]
async fn starts_are_rate_limited_separately_from_inputs() {
    let fixture = Fixture::new().await;
    fixture.enable_connector().await;
    let worker = fake_worker().await;
    let router = router_for(fixture.pool.clone(), &worker).await;
    let token = fixture.owner_token.clone();

    for _ in 0..10 {
        let start = post_json(&router, &token, "/v1/connectors/login/start", &start_body()).await;
        assert_eq!(start.status, StatusCode::OK);
    }
    let limited = post_json(&router, &token, "/v1/connectors/login/start", &start_body()).await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        limited.json(),
        json!({ "code": "connector_login_rate_limited" })
    );
    assert_eq!(
        worker.calls("/internal/connector/login_start").await.len(),
        10
    );

    let input = post_json(&router, &token, &input_path(), &json!({ "fields": {} })).await;
    assert_eq!(input.status, StatusCode::NO_CONTENT);

    fixture.cleanup().await;
}

#[tokio::test]
async fn inputs_are_rate_limited_after_ten_attempts() {
    let fixture = Fixture::new().await;
    fixture.enable_connector().await;
    let worker = fake_worker().await;
    let router = router_for(fixture.pool.clone(), &worker).await;
    let token = fixture.owner_token.clone();

    for _ in 0..10 {
        let input = post_json(&router, &token, &input_path(), &json!({ "fields": {} })).await;
        assert_eq!(input.status, StatusCode::NO_CONTENT);
    }
    let limited = post_json(&router, &token, &input_path(), &json!({ "fields": {} })).await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        limited.json(),
        json!({ "code": "connector_login_rate_limited" })
    );

    fixture.cleanup().await;
}

#[tokio::test]
async fn worker_login_active_passes_through_as_conflict() {
    let fixture = Fixture::new().await;
    fixture.enable_connector().await;
    let worker = fake_worker().await;
    worker
        .respond(
            "/internal/connector/login_start",
            StatusCode::CONFLICT,
            json!({ "code": "login_active" }),
        )
        .await;
    let router = router_for(fixture.pool.clone(), &worker).await;

    let start = post_json(
        &router,
        &fixture.owner_token,
        "/v1/connectors/login/start",
        &start_body(),
    )
    .await;
    assert_eq!(start.status, StatusCode::CONFLICT);
    assert_eq!(start.json(), json!({ "code": "login_active" }));

    fixture.cleanup().await;
}

#[tokio::test]
async fn concurrent_steps_polls_are_capped_per_vault() {
    let fixture = Fixture::new().await;
    fixture.enable_connector().await;
    let worker = fake_worker().await;
    worker.state.steps_gate_open.store(false, Ordering::SeqCst);
    let router = router_for(fixture.pool.clone(), &worker).await;
    let token = fixture.owner_token.clone();

    let first = tokio::spawn({
        let (router, token) = (router.clone(), token.clone());
        async move { send(&router, request(&token, Method::GET, &steps_path(0), None)).await }
    });
    let second = tokio::spawn({
        let (router, token) = (router.clone(), token.clone());
        async move { send(&router, request(&token, Method::GET, &steps_path(0), None)).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while worker.state.steps_arrived.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("two polls reach the worker");

    let third = send(&router, request(&token, Method::GET, &steps_path(0), None)).await;
    assert_eq!(third.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        third.json(),
        json!({ "code": "connector_login_polls_busy" })
    );

    worker.state.steps_gate_open.store(true, Ordering::SeqCst);
    assert_eq!(first.await.unwrap().status, StatusCode::OK);
    assert_eq!(second.await.unwrap().status, StatusCode::OK);

    let after_release = send(&router, request(&token, Method::GET, &steps_path(0), None)).await;
    assert_eq!(after_release.status, StatusCode::OK);

    fixture.cleanup().await;
}

#[tokio::test]
async fn oversized_bodies_are_refused_with_413() {
    let fixture = Fixture::new().await;
    fixture.enable_connector().await;
    let worker = fake_worker().await;
    let router = router_for(fixture.pool.clone(), &worker).await;
    let padding = "a".repeat(17 * 1024);
    let body = json!({ "network": "whatsapp", "flow": padding }).to_string();

    let reply = send(
        &router,
        request(
            &fixture.owner_token,
            Method::POST,
            "/v1/connectors/login/start",
            Some(body.into_bytes()),
        ),
    )
    .await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(
        worker
            .calls("/internal/connector/login_start")
            .await
            .is_empty()
    );

    fixture.cleanup().await;
}

#[tokio::test]
async fn every_connector_login_response_is_no_store() {
    let fixture = Fixture::new().await;
    fixture.enable_connector().await;
    let worker = fake_worker().await;
    let router = router_for(fixture.pool.clone(), &worker).await;
    let token = fixture.owner_token.clone();

    let ok = post_json(&router, &token, "/v1/connectors/login/start", &start_body()).await;
    let denied = post_json(
        &router,
        &fixture.device_token,
        "/v1/connectors/login/start",
        &start_body(),
    )
    .await;
    let accounts = send(
        &router,
        request(&token, Method::GET, "/v1/connectors/accounts", None),
    )
    .await;
    for reply in [&ok, &denied, &accounts] {
        assert_eq!(reply.headers.get("cache-control").unwrap(), "no-store");
    }

    fixture.cleanup().await;
}

#[derive(Clone, Default)]
struct Capture(Arc<StdMutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn logs_never_contain_inputs_qr_data_or_codes() {
    let fixture = Fixture::new().await;
    fixture.enable_connector().await;
    let worker = fake_worker().await;
    worker
        .respond(
            "/internal/connector/login_steps",
            StatusCode::OK,
            json!({ "steps": [{ "seq": 2, "step": {
                "type": "display_code", "code": CODE_SENTINEL
            } }] }),
        )
        .await;
    let router = router_for(fixture.pool.clone(), &worker).await;
    let token = fixture.owner_token.clone();
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer({
            let capture = capture.clone();
            move || capture.clone()
        })
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);

    let fields = json!({ "fields": { "phone": INPUT_SENTINEL } });
    assert_eq!(
        post_json(&router, &token, &input_path(), &fields)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&router, request(&token, Method::GET, &steps_path(0), None))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        send(
            &router,
            request(&token, Method::GET, "/v1/connectors/accounts", None)
        )
        .await
        .status,
        StatusCode::OK
    );

    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("connector request"),
        "route logs were not captured: {logs}"
    );
    assert!(
        logs.contains("/v1/connectors/login/{login_id}/steps"),
        "route template missing: {logs}"
    );
    for sentinel in [
        INPUT_SENTINEL,
        QR_SENTINEL,
        CODE_SENTINEL,
        LOGIN_ID,
        "acc-1",
    ] {
        assert!(!logs.contains(sentinel), "log leaked {sentinel}: {logs}");
    }

    fixture.cleanup().await;
}
