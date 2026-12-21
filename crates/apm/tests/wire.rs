use peppy_apm::{Operation, Outcome, Service};
use serde_json::Value;
use std::{process::Command, time::Duration};

#[test]
fn private_trace_contains_only_typed_fields() {
    // Isolate the process-global exporter and its environment from other tests.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        if std::env::var_os("APM_WIRE_CHILD").is_some() {
            peppy_apm::init(Service::Hosted);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let handler = || async {
                peppy_apm::child(
                    Operation::DbQuery,
                    async {
                        (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            "CANARY-private",
                        )
                    },
                    |_| Outcome::Error,
                )
                .await
            };
            let router = axum::Router::new()
                .route("/v1/instance", axum::routing::get(handler))
                .route("/hosted/private", axum::routing::get(handler))
                .route("/healthz", axum::routing::get(handler))
                .route(
                    "/v1/events",
                    axum::routing::get(|| async {
                        (
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            axum::Extension(peppy_apm::FailureReason::PoolTimedOut),
                            "CANARY-private",
                        )
                    }),
                )
                .layer(axum::middleware::from_fn(peppy_apm::http));
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            for path in ["/healthz", "/hosted/private", "/v1/instance"] {
                let reply = client
                    .get(format!("http://{address}{path}?CANARY-query"))
                    .header(
                        "traceparent",
                        "00-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-1111111111111111-01",
                    )
                    .send()
                    .await
                    .unwrap();
                assert_eq!(reply.status(), 500);
                assert_eq!(reply.text().await.unwrap(), "CANARY-private");
            }
            let reply = client
                .get(format!("http://{address}/v1/events"))
                .header(
                    "traceparent",
                    "00-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-1111111111111111-01",
                )
                .send()
                .await
                .unwrap();
            assert_eq!(reply.status(), 503);
            // Keep the child alive until the parent sees its batch.
            tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new()))
                .await
                .unwrap()
                .unwrap();
            return;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let (metrics_tx, mut metrics_rx) = tokio::sync::mpsc::channel(1);
        let sink = axum::Router::new()
            .route(
                "/v1/metrics",
                axum::routing::post(move |axum::Json(payload): axum::Json<Value>| async move {
                    metrics_tx.send(payload).await.unwrap();
                }),
            )
            .route(
                "/v1/traces",
                axum::routing::post(
                    move |headers: axum::http::HeaderMap,
                          axum::Json(payload): axum::Json<Value>| async move {
                        assert_eq!(headers["authorization"], "Bearer synthetic-local-token");
                        tx.send(payload).await.unwrap();
                    },
                ),
            );
        tokio::spawn(async move { axum::serve(listener, sink).await.unwrap() });
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env("APM_WIRE_CHILD", "1")
            .env("PEPPY_APM_ENDPOINT", format!("http://{address}"))
            .env("PEPPY_APM_TOKEN", "synthetic-local-token")
            .env("PEPPY_RELEASE_ID", "a".repeat(40))
            .env("PEPPY_APM_SLOT", "blue")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let payload = tokio::time::timeout(Duration::from_secs(8), rx.recv()).await;
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        let payload = payload.unwrap().unwrap();
        let initial = metrics_rx.try_recv().unwrap();
        let instruments = initial["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
            .as_array()
            .unwrap();
        let points = &instruments
            .iter()
            .find(|metric| metric["name"] == "peppy_operations_total")
            .unwrap()["sum"]["dataPoints"];
        assert!(points.as_array().unwrap().iter().any(
            |point| point["attributes"][0]["value"]["stringValue"] == "http_api"
                && point["attributes"][1]["value"]["stringValue"] == "error"
                && point["asInt"] == "0"
        ));
        assert!(!payload.to_string().contains("CANARY"));
        let spans = &payload["resourceSpans"][0]["scopeSpans"][0]["spans"];
        assert_eq!(spans.as_array().unwrap().len(), 3);
        assert_ne!(spans[0]["traceId"], "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(spans[0]["name"], "http_api");
        assert_eq!(spans[1]["name"], "db_query");
        assert_eq!(spans[0]["traceId"].as_str().unwrap().len(), 32);
        assert_eq!(spans[0]["spanId"], spans[1]["parentSpanId"]);
        assert_eq!(spans[0]["status"]["code"], 2);
        assert_eq!(spans[2]["name"], "http_sync");
        assert_ne!(spans[2]["traceId"], "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(
            spans[2]["attributes"][1],
            serde_json::json!({"key":"peppy.failure_reason","value":{"stringValue":"pool_timed_out"}})
        );
    });
}
