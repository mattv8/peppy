use std::net::SocketAddr;

use peppy_server::{ServerBuilder, config::Config};

struct JsonEvent;

impl<S, N> tracing_subscriber::fmt::FormatEvent<S, N> for JsonEvent
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    N: for<'a> tracing_subscriber::fmt::FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _ctx: &tracing_subscriber::fmt::FmtContext<'_, S, N>,
        mut writer: tracing_subscriber::fmt::format::Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        #[derive(Default)]
        struct Fields(serde_json::Map<String, serde_json::Value>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0
                    .insert(field.name().into(), format!("{value:?}").into());
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().into(), value.into());
            }
            fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
                self.0.insert(field.name().into(), value.into());
            }
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                self.0.insert(field.name().into(), value.into());
            }
            fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
                self.0.insert(field.name().into(), value.into());
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        let metadata = event.metadata();
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let record = serde_json::json!({
            "timestamp_ms": timestamp,
            "level": metadata.level().as_str(),
            "target": metadata.target(),
            "fields": fields.0,
        });
        writeln!(writer, "{record}")
    }
}

fn json_log_format(value: Option<&str>) -> bool {
    value == Some("json")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if json_log_format(std::env::var("PEPPY_LOG_FORMAT").ok().as_deref()) {
        tracing_subscriber::fmt()
            .with_env_filter("peppy_server=info")
            .event_format(JsonEvent)
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter("peppy_server=info")
            .init();
    }
    let command = std::env::args().nth(1);
    let config = Config::from_env()?;
    if command.as_deref() == Some("migrate") {
        let rls = standalone_rls_config(true)?;
        let migration_db = sqlx::PgPool::connect(
            rls.migration_database_url
                .as_deref()
                .expect("standalone migration config was validated"),
        )
        .await?;
        let runtime_db = sqlx::PgPool::connect(&config.database_url).await?;
        let maintenance_db = sqlx::PgPool::connect(&rls.maintenance_database_url).await?;
        let migration_role: String = sqlx::query_scalar("SELECT current_user")
            .fetch_one(&migration_db)
            .await?;
        let runtime_role: String = sqlx::query_scalar("SELECT current_user")
            .fetch_one(&runtime_db)
            .await?;
        let maintenance_role: String = sqlx::query_scalar("SELECT current_user")
            .fetch_one(&maintenance_db)
            .await?;
        ensure_distinct_database_roles(&migration_role, &runtime_role, &maintenance_role)?;
        sqlx::migrate!().run(&migration_db).await?;
        peppy_server::rls::grant_runtime_privileges(&migration_db, &runtime_role).await?;
        peppy_server::rls::grant_maintenance_privileges(&migration_db, &maintenance_role).await?;
        return Ok(());
    }
    if command.as_deref() == Some("storage-check") {
        return peppy_server::health::storage_contract_check(&config).await;
    }
    if command.as_deref() == Some("healthcheck") {
        return healthcheck(config.bind_addr).await;
    }
    let rls = standalone_rls_config(false)?;
    let bind_addr = config.bind_addr;
    let web_client = config.web_client.clone();
    let runtime_db = sqlx::PgPool::connect(&config.database_url).await?;
    let maintenance_db = sqlx::PgPool::connect(&rls.maintenance_database_url).await?;
    let mut server = ServerBuilder::new(config, runtime_db)
        .maintenance_database(maintenance_db)
        .rls_enforced(true)
        .build()
        .await?;
    server.start_maintenance()?;
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    tracing::info!(address = %bind_addr, "peppy server listening");
    let router = match web_client {
        Some(config) => peppy_server::web_client::wrap(server.router(), config),
        None => server.router(),
    };
    peppy_server::serve(listener, router, shutdown_signal()).await?;
    Ok(())
}

struct StandaloneRlsConfig {
    migration_database_url: Option<String>,
    maintenance_database_url: String,
}

fn standalone_rls_config(
    migration: bool,
) -> Result<StandaloneRlsConfig, Box<dyn std::error::Error + Send + Sync>> {
    standalone_rls_config_from(|name| std::env::var(name).ok(), migration)
}

fn standalone_rls_config_from(
    get: impl Fn(&str) -> Option<String>,
    migration: bool,
) -> Result<StandaloneRlsConfig, Box<dyn std::error::Error + Send + Sync>> {
    let maintenance_database_url = get("MAINTENANCE_DATABASE_URL")
        .filter(|value| !value.is_empty())
        .ok_or("MAINTENANCE_DATABASE_URL is required for the standalone server")?;
    let migration_database_url = get("DATABASE_MIGRATION_URL").filter(|value| !value.is_empty());
    if migration && migration_database_url.is_none() {
        return Err("DATABASE_MIGRATION_URL is required for migrate".into());
    }
    Ok(StandaloneRlsConfig {
        migration_database_url,
        maintenance_database_url,
    })
}

fn ensure_distinct_database_roles(
    migration_role: &str,
    runtime_role: &str,
    maintenance_role: &str,
) -> Result<(), std::io::Error> {
    if migration_role == runtime_role
        || migration_role == maintenance_role
        || runtime_role == maintenance_role
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "migration, runtime, and maintenance database roles must be distinct",
        ));
    }
    Ok(())
}

async fn healthcheck(
    bind_addr: SocketAddr,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let url = format!("http://127.0.0.1:{}/healthz", bind_addr.port());
    reqwest::get(url).await?.error_for_status()?;
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler can be installed");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::{ensure_distinct_database_roles, standalone_rls_config_from};

    #[test]
    fn json_event_is_one_parseable_line_with_typed_fields() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let capture = Capture(Arc::new(Mutex::new(Vec::new())));
        let output = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .event_format(super::JsonEvent)
            .with_writer(move || capture.clone())
            .finish();
        let message = "example \"quoted\"\nline\t\u{0001}";
        let field = "field \"quoted\"\nline\t\u{0002}";
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(count = 3, field, "{message}");
        });
        let bytes = output.0.lock().unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(text.lines().count(), 1);
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(value["level"], "INFO");
        assert_eq!(value["fields"]["count"], 3);
        assert_eq!(value["fields"]["message"], message);
        assert_eq!(value["fields"]["field"], field);
    }

    #[test]
    fn sync_failure_warning_uses_the_hosted_json_contract() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let capture = Capture(Arc::new(Mutex::new(Vec::new())));
        let output = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .event_format(super::JsonEvent)
            .with_writer(move || capture.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(
                target: "peppy_server::api::sync",
                failure_reason = "pool_timed_out",
                trace_id = "00000000000000000000000000000001",
                span_id = "0000000000000002",
                "sync.failed"
            );
        });
        let bytes = output.0.lock().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["level"], "WARN");
        assert_eq!(value["target"], "peppy_server::api::sync");
        assert_eq!(
            value["fields"],
            serde_json::json!({
                "message": "sync.failed",
                "failure_reason": "pool_timed_out",
                "trace_id": "00000000000000000000000000000001",
                "span_id": "0000000000000002"
            })
        );
    }

    #[test]
    fn log_format_selection_defaults_to_text() {
        assert!(super::json_log_format(Some("json")));
        assert!(!super::json_log_format(None));
        assert!(!super::json_log_format(Some("text")));
    }

    #[test]
    fn default_event_format_remains_plain_text() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let capture = Capture(Arc::new(Mutex::new(Vec::new())));
        let output = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || capture.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || tracing::info!("example"));
        let bytes = output.0.lock().unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.contains("example"));
        assert!(serde_json::from_str::<serde_json::Value>(text).is_err());
    }

    #[test]
    fn standalone_requires_separated_database_urls() {
        assert!(standalone_rls_config_from(|_| None, false).is_err());
        let serve = standalone_rls_config_from(
            |name| match name {
                "MAINTENANCE_DATABASE_URL" => Some("postgres://maintenance/db".into()),
                _ => None,
            },
            false,
        );
        let serve = serve.unwrap();
        assert_eq!(serve.maintenance_database_url, "postgres://maintenance/db");
        assert_eq!(serve.migration_database_url, None);
        assert!(
            standalone_rls_config_from(
                |name| match name {
                    "MAINTENANCE_DATABASE_URL" => Some("postgres://maintenance/db".into()),
                    _ => None,
                },
                true,
            )
            .is_err()
        );
        let migration = standalone_rls_config_from(
            |name| match name {
                "MAINTENANCE_DATABASE_URL" => Some("postgres://maintenance/db".into()),
                "DATABASE_MIGRATION_URL" => Some("postgres://migration/db".into()),
                _ => None,
            },
            true,
        )
        .unwrap();
        assert_eq!(
            migration.maintenance_database_url,
            "postgres://maintenance/db"
        );
        assert_eq!(
            migration.migration_database_url.as_deref(),
            Some("postgres://migration/db")
        );
    }

    #[test]
    fn standalone_migration_rejects_reused_database_roles() {
        assert!(ensure_distinct_database_roles("owner", "runtime", "maintenance").is_ok());
        assert!(ensure_distinct_database_roles("owner", "owner", "maintenance").is_err());
        assert!(ensure_distinct_database_roles("owner", "runtime", "runtime").is_err());
    }
}
