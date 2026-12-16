use peppy_mcp::{config::WorkerConfig, http::WorkerHttp, registry::StateLock};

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
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    peppy_apm::init(peppy_apm::Service::HostedMcp);
    let json = json_log_format(std::env::var("PEPPY_LOG_FORMAT").ok().as_deref());
    if json {
        tracing_subscriber::fmt()
            .with_env_filter("peppy_mcp=info")
            .event_format(JsonEvent)
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter("peppy_mcp=info")
            .init();
    }
    let config = WorkerConfig::from_env()?;
    let bind_addr = config.bind_addr;
    // Keep ownership through shutdown, including control-token bootstrap.
    let _state_lock = StateLock::acquire(&config.state_dir)?;
    let (worker, startup) = WorkerHttp::starting(config)?;
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    let mut startup_task = tokio::spawn(startup.complete());
    let mut startup_joined = false;
    let mut startup_error = None;
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let mut stop_tx = Some(stop_tx);
    let server =
        axum::serve(listener, worker.clone().router()).with_graceful_shutdown(async move {
            let _ = stop_rx.await;
        });
    let mut server = Box::pin(async move { server.await });
    let serve_result = loop {
        tokio::select! {
            result = &mut server => break result,
            _ = tokio::signal::ctrl_c(), if stop_tx.is_some() => {
                if let Some(stop) = stop_tx.take() { let _ = stop.send(()); }
            }
            result = &mut startup_task, if !startup_joined => {
                startup_joined = true;
                if let Err(error) = result {
                    startup_error = Some(error);
                    if let Some(stop) = stop_tx.take() { let _ = stop.send(()); }
                } else if stop_tx.is_some() {
                    log_service_started(json);
                }
            }
        }
    };
    worker.shutdown().await;
    if !startup_joined && let Err(error) = startup_task.await {
        startup_error = Some(error);
    }
    if let Some(error) = startup_error {
        return Err(error.into());
    }
    serve_result?;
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
        assert_eq!(value["target"], "peppy_mcp");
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
