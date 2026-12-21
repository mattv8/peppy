//! A deliberately small OTLP/HTTP JSON writer. No subscriber, baggage, automatic
//! resource detection or user-supplied attributes enter this wire format.
use crate::{Outcome, Service, Snapshot, Span, Trace, export_error, snapshot};
use reqwest::{Client, Url, header::HeaderValue};
use serde_json::{Value, json};
use std::{
    env,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc::Receiver;

struct Exporter {
    client: Client,
    endpoint: Url,
    auth: HeaderValue,
    resource: Value,
    revision: String,
    started: String,
}

fn attribute(key: &str, value: &str) -> Value {
    json!({"key":key, "value":{"stringValue":value}})
}

fn timestamp() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .to_string()
}

pub(super) fn start(
    service: Service,
    initial: Snapshot,
    priority: Receiver<Trace>,
    baseline: Receiver<Trace>,
) -> bool {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return false;
    };
    let Some(exporter) = Exporter::from_env(service) else {
        return false;
    };
    handle.spawn(async move {
        exporter.send_metrics(initial).await;
        exporter.run(priority, baseline).await;
    });
    true
}

fn local_endpoint(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let ip = url.host_str()?.parse::<std::net::Ipv4Addr>().ok()?;
    (url.scheme() == "http"
        && (ip.is_private() || ip.is_loopback())
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.port().is_some())
    .then_some(url)
}

impl Exporter {
    fn from_env(service: Service) -> Option<Self> {
        let endpoint = local_endpoint(&env::var("PEPPY_APM_ENDPOINT").ok()?)?;
        let token = env::var("PEPPY_APM_TOKEN").ok()?;
        let revision = env::var("PEPPY_RELEASE_ID").ok()?;
        let slot = env::var("PEPPY_APM_SLOT").ok()?;
        let valid_slot = match service {
            Service::HostedMcp => slot == "singleton",
            _ => matches!(slot.as_str(), "blue" | "green"),
        };
        if !valid_slot
            || revision.len() != 40
            || !revision
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            || !(16..=512).contains(&token.len())
            || !token.bytes().all(|b| b.is_ascii_graphic())
        {
            return None;
        }
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
        auth.set_sensitive(true);
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .ok()?;
        let resource = json!({"attributes":[
            attribute("service.name",service.as_str()),attribute("service.version",&revision),
            attribute("peppy.slot",&slot),attribute("deployment.environment","production")
        ]});
        Some(Self {
            client,
            endpoint,
            auth,
            resource,
            revision,
            started: timestamp(),
        })
    }

    async fn send(&self, path: &str, payload: Value) {
        let mut url = self.endpoint.clone();
        url.set_path(path);
        let body = payload.to_string();
        if body.len() > 192 * 1024
            || !self
                .client
                .post(url)
                .header("Authorization", self.auth.clone())
                .header("Content-Type", "application/json")
                .body(body)
                .send()
                .await
                .is_ok_and(|reply| reply.status().is_success())
        {
            export_error();
        }
    }

    async fn send_metrics(&self, data: Snapshot) {
        let metrics = metrics(data, &self.revision, &self.started);
        self.send(
            "/v1/metrics",
            json!({"resourceMetrics":[{
                "resource":self.resource,
                "scopeMetrics":[{"scope":{"name":"peppy-apm"}, "metrics":metrics}]
            }]}),
        )
        .await;
    }

    async fn run(self, mut priority: Receiver<Trace>, mut baseline: Receiver<Trace>) {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        let mut ticks = 0;
        loop {
            interval.tick().await;
            ticks += 1;
            if ticks == 6 {
                ticks = 0;
                self.send_metrics(snapshot()).await;
            }
            let mut spans = Vec::new();
            for _ in 0..8 {
                let Ok(trace) = priority.try_recv().or_else(|_| baseline.try_recv()) else {
                    break;
                };
                append_trace(&mut spans, trace);
            }
            if !spans.is_empty() {
                self.send("/v1/traces", json!({"resourceSpans":[{
                    "resource":self.resource, "scopeSpans":[{"scope":{"name":"peppy-apm"}, "spans":spans}]
                }]})).await;
            }
        }
    }
}

fn append_trace(spans: &mut Vec<Value>, trace: Trace) {
    let trace_id = trace.trace_id;
    let root_id = trace.root_id;
    let encode = |span: Span, id: &str| {
        let name = span.op.as_str();
        json!({"traceId":trace_id, "spanId":id, "name":name,
            "kind":if name.starts_with("http_") {2} else {1},
            "startTimeUnixNano":span.start_ns.to_string(),"endTimeUnixNano":span.end_ns.to_string(),
            "attributes":[attribute("outcome",span.outcome.as_str())],
            "status":{"code":if span.outcome==Outcome::Error {2} else {0}}})
    };
    let mut root = encode(trace.root, &root_id);
    if trace.failure_reason.is_some() {
        root["attributes"]
            .as_array_mut()
            .unwrap()
            .push(attribute("peppy.failure_reason", "pool_timed_out"));
    }
    spans.push(root);
    for child in trace.children {
        let mut span = encode(child, &format!("{:016x}", rand::random::<u64>().max(1)));
        span["parentSpanId"] = json!(root_id);
        spans.push(span);
    }
}

fn metrics(data: Snapshot, revision: &str, started: &str) -> Vec<Value> {
    let now = timestamp();
    let point = |value: u64, attributes: Vec<Value>| {
        json!({
            "startTimeUnixNano":started,"timeUnixNano":now,"attributes":attributes,"asInt":value.to_string()
        })
    };
    let counter = |name: &str, points: Vec<Value>| {
        json!({"name":name,"unit":"1",
        "sum":{"dataPoints":points,"aggregationTemporality":2,"isMonotonic":true}})
    };
    let gauge = |name: &str, value: u64, attributes: Vec<Value>| {
        json!({"name":name,"unit":"1",
        "gauge":{"dataPoints":[point(value,attributes)]}})
    };
    let mut result = vec![
        gauge("peppy_queue_depth", data.depth, vec![]),
        gauge("peppy_connections", data.connections, vec![]),
        gauge(
            "peppy_release_info",
            1,
            vec![attribute("revision", revision)],
        ),
        counter(
            "peppy_telemetry_total",
            ["sampled_out", "queue_full", "export_error", "rate_limited"]
                .into_iter()
                .zip(data.telemetry)
                .map(|(reason, count)| point(count, vec![attribute("reason", reason)]))
                .collect(),
        ),
    ];
    if !data.counts.is_empty() {
        result.push(counter(
            "peppy_operations_total",
            data.counts
                .into_iter()
                .map(|(op, outcome, count)| {
                    point(
                        count,
                        vec![
                            attribute("operation", op.as_str()),
                            attribute("outcome", outcome.as_str()),
                        ],
                    )
                })
                .collect(),
        ));
    }
    if !data.durations.is_empty() {
        let points: Vec<_> = data.durations.into_iter().map(|(op,buckets,sum)|json!({
            "startTimeUnixNano":started,"timeUnixNano":now,"attributes":[attribute("operation",op.as_str())],
            "count":buckets.iter().sum::<u64>().to_string(),"sum":sum,
            "bucketCounts":buckets.map(|n|n.to_string()),"explicitBounds":crate::runtime::BOUNDS
        })).collect();
        result.push(json!({"name":"peppy_duration_seconds","unit":"s",
            "histogram":{"dataPoints":points,"aggregationTemporality":2}}));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timeout_reason_is_on_root_only_and_ids_are_preserved() {
        let span = Span {
            op: crate::Operation::HttpSync,
            outcome: Outcome::Error,
            start_ns: 1,
            end_ns: 2,
        };
        let trace = Trace {
            root: span.clone(),
            children: vec![span],
            trace_id: "00000000000000000000000000000001".into(),
            root_id: "0000000000000002".into(),
            failure_reason: Some(crate::FailureReason::PoolTimedOut),
        };
        let mut spans = Vec::new();
        append_trace(&mut spans, trace);
        assert_eq!(spans[0]["traceId"], "00000000000000000000000000000001");
        assert_eq!(spans[0]["spanId"], "0000000000000002");
        assert_eq!(spans[1]["parentSpanId"], "0000000000000002");
        assert_eq!(
            spans[0]["attributes"][1],
            attribute("peppy.failure_reason", "pool_timed_out")
        );
        assert_eq!(spans[1]["attributes"].as_array().unwrap().len(), 1);
        let mut ordinary = Vec::new();
        append_trace(
            &mut ordinary,
            Trace {
                root: Span {
                    op: crate::Operation::HttpSync,
                    outcome: Outcome::Error,
                    start_ns: 1,
                    end_ns: 2,
                },
                children: Vec::new(),
                trace_id: "00000000000000000000000000000003".into(),
                root_id: "0000000000000004".into(),
                failure_reason: None,
            },
        );
        assert_eq!(ordinary[0]["attributes"].as_array().unwrap().len(), 1);
    }
    #[test]
    fn exporter_is_local_and_has_no_extra_url_fields() {
        assert!(local_endpoint("http://127.0.0.1:4341").is_some());
        for url in [
            "http://example.com:4341",
            "http://8.8.8.8:4341",
            "http://127.0.0.1:4341/?x",
            "http://user@127.0.0.1:4341",
            "http://127.0.0.1:4341/path",
        ] {
            assert!(local_endpoint(url).is_none());
        }
    }
}
