use peppy_push_relay::{
    AppState, app, providers::ConfiguredProvider, run_maintenance_pass, trusted_proxy_cidrs,
    wake_admission_limit,
};
use std::{net::SocketAddr, sync::Arc, time::Duration};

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
        let record = serde_json::json!({"timestamp_ms": timestamp, "level": metadata.level().as_str(), "target": metadata.target(), "fields": fields.0});
        writeln!(writer, "{record}")
    }
}

fn json_log_format(value: Option<&str>) -> bool {
    value == Some("json")
}

fn log_service_started(json: bool) {
    if json {
        tracing::info!("service.started");
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let json = json_log_format(std::env::var("PEPPY_LOG_FORMAT").ok().as_deref());
    if json {
        tracing_subscriber::fmt()
            .with_env_filter("peppy_push_relay=info")
            .event_format(JsonEvent)
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter("peppy_push_relay=info")
            .init();
    }
    let database_url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
    let bind_addr = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8090".into());
    let selection = std::env::var("PEPPY_RELAY_PROVIDER").unwrap_or_else(|_| "unconfigured".into());
    let trusted_proxy_cidrs = trusted_proxy_cidrs(
        std::env::var("PEPPY_RELAY_TRUSTED_PROXY_CIDRS")
            .ok()
            .as_deref(),
    )
    .map_err(std::io::Error::other)?;
    let release_identity = std::env::var("PEPPY_RELEASE_ID").unwrap_or_else(|_| "unknown".into());
    let wake_admission_limit = wake_admission_limit(
        std::env::var("PEPPY_RELAY_WAKE_ADMISSION_LIMIT")
            .ok()
            .as_deref(),
    )
    .map_err(std::io::Error::other)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(10)
        .connect(&database_url)
        .await?;
    if std::env::args().nth(1).as_deref() == Some("migrate") {
        sqlx::migrate!().run(&pool).await?;
        return Ok(());
    }
    peppy_apm::init(peppy_apm::Service::Relay);
    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    let provider: Arc<dyn peppy_push_relay::PushProvider> = if selection == "unconfigured" {
        Arc::new(peppy_push_relay::UnconfiguredProvider)
    } else {
        Arc::new(ConfiguredProvider::from_environment(&selection).map_err(std::io::Error::other)?)
    };
    let state = AppState::with_provider_proxy_cidrs_and_wake_limit(
        pool,
        provider,
        trusted_proxy_cidrs,
        release_identity,
        wake_admission_limit,
    );
    if !state.provider_configured() {
        tracing::warn!(%bind_addr, "push relay has no provider adapter configured and cannot deliver push");
    }
    let worker_state = state.clone();
    tokio::spawn(async move {
        loop {
            run_maintenance_pass(&worker_state).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    log_service_started(json);
    axum::serve(
        listener,
        app(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        sync::{Arc, Mutex},
    };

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

    #[test]
    fn startup_event_is_json_only() {
        let capture = Capture(Arc::new(Mutex::new(Vec::new())));
        let output = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .event_format(super::JsonEvent)
            .with_writer(move || capture.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            super::log_service_started(false);
            super::log_service_started(true);
        });
        let bytes = output.0.lock().unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(text.lines().count(), 1);
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(value["level"], "INFO");
        assert_eq!(value["target"], "peppy_push_relay");
        assert_eq!(
            value["fields"],
            serde_json::json!({"message": "service.started"})
        );
        assert!(value["timestamp_ms"].as_u64().is_some());
    }

    #[test]
    fn json_event_is_one_parseable_line_with_typed_fields() {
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
    fn log_format_selection_defaults_to_text() {
        assert!(super::json_log_format(Some("json")));
        assert!(!super::json_log_format(None));
        assert!(!super::json_log_format(Some("text")));
    }
}
