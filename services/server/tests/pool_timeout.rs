use std::{
    io,
    process::{Command, Stdio},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    routing::post,
};
use peppy_apm::{FailureReason, Service};
use peppy_server::{ServerBuilder, config::Config, rls};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower::ServiceExt;
use uuid::Uuid;

const CHILD: &str = "PEPPY_POOL_TIMEOUT_TEST_CHILD";
const SETUP_TOKEN: &str = "pool-timeout-test-setup-token-at-least-32-bytes";

fn role_url(base: &str, database: &str, role: &str, password: &str) -> String {
    let mut url = url::Url::parse(base).unwrap();
    url.set_path(database);
    url.set_username(role).unwrap();
    url.set_password(Some(password)).unwrap();
    url.to_string()
}

async fn hosted_request() {
    tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(io::stdout)
        .with_max_level(tracing::Level::WARN)
        .init();
    peppy_apm::init(Service::Hosted);

    let admin_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must identify the disposable PostgreSQL fixture");
    let suffix = Uuid::new_v4().simple().to_string();
    let database = format!("pool_timeout_{suffix}");
    let migration_role = format!("pool_m_{suffix}");
    let runtime_role = format!("pool_r_{suffix}");
    let maintenance_role = format!("pool_x_{suffix}");
    let password = format!("pw_{suffix}");
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&admin_url)
        .await
        .unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE ROLE {migration_role} LOGIN PASSWORD '{password}' NOSUPERUSER NOBYPASSRLS NOCREATEROLE; \
         CREATE ROLE {runtime_role} LOGIN PASSWORD '{password}' NOSUPERUSER NOBYPASSRLS NOCREATEROLE; \
         CREATE ROLE {maintenance_role} LOGIN PASSWORD '{password}' NOSUPERUSER BYPASSRLS NOCREATEROLE"
    )))
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE DATABASE {database} OWNER {migration_role}"
    )))
    .execute(&admin)
    .await
    .unwrap();
    let migration_url = role_url(&admin_url, &database, &migration_role, &password);
    let runtime_url = role_url(&admin_url, &database, &runtime_role, &password);
    let maintenance_url = role_url(&admin_url, &database, &maintenance_role, &password);
    let migration = PgPool::connect(&migration_url).await.unwrap();
    peppy_server::MIGRATOR.run(&migration).await.unwrap();
    rls::grant_runtime_privileges(&migration, &runtime_role)
        .await
        .unwrap();
    rls::grant_maintenance_privileges(&migration, &maintenance_role)
        .await
        .unwrap();
    let runtime = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(1))
        .connect(&runtime_url)
        .await
        .unwrap();
    let maintenance = PgPool::connect(&maintenance_url).await.unwrap();
    let config = Config {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_url: runtime_url,
        release_identity: "pool-timeout-test".into(),
        s3: None,
        public_api_url: None,
        vault_attachment_quota_bytes: 123_456,
        trusted_proxy_cidrs: vec![],
        replay_retention: Duration::from_secs(7 * 86_400),
        relay_url: None,
        mcp_worker_url: None,
        mcp_worker_token_file: None,
        connector_worker_url: None,
        connector_worker_token_file: None,
        web_client: None,
        web_live_trusted_origin: None,
    };
    let server = ServerBuilder::new(config, runtime.clone())
        .maintenance_database(maintenance.clone())
        .row_security(true)
        .setup_token(SETUP_TOKEN)
        .build()
        .await
        .unwrap();
    let held_connection = runtime.acquire().await.unwrap();
    let response = server
        .router()
        .layer(axum::middleware::from_fn(peppy_apm::http))
        .oneshot(
            Request::get("/v1/events")
                .header("authorization", format!("Bearer {}", "0".repeat(96)))
                .header(
                    "traceparent",
                    "00-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-1111111111111111-01",
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response.extensions().get::<FailureReason>(),
        Some(&FailureReason::PoolTimedOut)
    );
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"code": "database_unavailable"})
    );
    drop(held_connection);
    drop(server);
    runtime.close().await;
    maintenance.close().await;
    migration.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP DATABASE {database}")))
        .execute(&admin)
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP ROLE {runtime_role}, {maintenance_role}, {migration_role}"
    )))
    .execute(&admin)
    .await
    .unwrap();
    admin.close().await;
    // Keep the isolated exporter alive until the parent receives its batch.
    tokio::task::spawn_blocking(|| io::stdin().read_line(&mut String::new()))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn events_credential_resolution_reports_pool_timeout() {
    if std::env::var_os(CHILD).is_some() {
        hosted_request().await;
        return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let sink = Router::new().route("/v1/metrics", post(|| async {})).route(
        "/v1/traces",
        post(move |axum::Json(payload): axum::Json<Value>| async move {
            tx.send(payload).await.unwrap();
        }),
    );
    let sink_task = tokio::spawn(async move { axum::serve(listener, sink).await.unwrap() });
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("events_credential_resolution_reports_pool_timeout")
        .arg("--nocapture")
        .env(CHILD, "1")
        .env("PEPPY_APM_ENDPOINT", format!("http://{address}"))
        .env("PEPPY_APM_TOKEN", "synthetic-local-token")
        .env("PEPPY_RELEASE_ID", "a".repeat(40))
        .env("PEPPY_APM_SLOT", "blue")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = tokio::time::timeout(Duration::from_secs(90), rx.recv()).await;
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    sink_task.abort();
    assert!(
        output.status.success(),
        "isolated test failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let payload = payload
        .expect("trace export timed out")
        .expect("trace sink closed");
    let spans = payload["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    let root = spans
        .iter()
        .find(|span| span["name"] == "http_sync")
        .unwrap();
    assert_eq!(root["status"]["code"], 2);
    assert!(
        root["attributes"].as_array().unwrap().contains(
            &json!({"key":"peppy.failure_reason","value":{"stringValue":"pool_timed_out"}})
        )
    );
    let trace_id = root["traceId"].as_str().unwrap();
    let span_id = root["spanId"].as_str().unwrap();
    assert_ne!(trace_id, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    for (id, length) in [(trace_id, 32), (span_id, 16)] {
        assert_eq!(id.len(), length);
        assert!(
            id.bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        );
        assert!(id.bytes().any(|byte| byte != b'0'));
    }
    let stdout = String::from_utf8(output.stdout).unwrap();
    let warnings: Vec<&str> = stdout
        .lines()
        .filter(|line| line.contains("peppy_server::api::sync: sync.failed"))
        .collect();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("WARN"));
    assert!(warnings[0].contains("failure_reason=\"pool_timed_out\""));
    assert!(warnings[0].contains(&format!("trace_id=\"{trace_id}\"")));
    assert!(warnings[0].contains(&format!("span_id=\"{span_id}\"")));
}
