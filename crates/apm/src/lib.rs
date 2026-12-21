//! Opt-in service measurements. Instrument explicit operations only: a global
//! tracing layer would also receive logs containing unrestricted application data.
mod export;
mod runtime;

use std::future::Future;

fn classify_route(path: Option<&str>) -> Option<Operation> {
    match path {
        Some("/healthz" | "/readyz") => None,
        Some("/v1/snapshot" | "/v1/snapshot/records" | "/v1/snapshot/manifest" | "/v1/events") => {
            Some(Operation::HttpSync)
        }
        Some("/v1/routes/{id}/wake") => Some(Operation::HttpWake),
        Some(
            "/v1/instance"
            | "/v1/plugin-releases/resolve"
            | "/hosted/v1/web/downloads"
            | "/hosted/v1/web/downloads/android",
        ) => Some(Operation::HttpApi),
        Some("/ws" | "/v1/ws" | "/v1/live" | "/v1/instance/events") => Some(Operation::HttpUpgrade),
        Some(path) if path.starts_with("/hosted/") => Some(Operation::HttpSensitive),
        _ => Some(Operation::HttpOther),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Service {
    Hosted,
    Relay,
    HostedMcp,
}
impl Service {
    fn as_str(self) -> &'static str {
        match self {
            Self::Hosted => "hosted",
            Self::Relay => "relay",
            Self::HostedMcp => "hosted-mcp",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    Ok,
    Error,
    Rejected,
}

/// Internal response metadata; never serialized to the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureReason {
    PoolTimedOut,
}
impl Outcome {
    pub fn from_result<T, E>(result: &Result<T, E>) -> Self {
        if result.is_ok() {
            Self::Ok
        } else {
            Self::Error
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operation {
    HttpApi,
    HttpSync,
    HttpWake,
    HttpOther,
    HttpSensitive,
    HttpUpgrade,
    Handler,
    DbAcquire,
    DbBegin,
    DbQuery,
    DbTransaction,
    Sync,
    WakeDelivery,
    WakeRetry,
    McpSync,
    McpWebhook,
    ProviderCall,
    WsMessage,
}
impl Operation {
    fn as_str(self) -> &'static str {
        match self {
            Self::HttpApi => "http_api",
            Self::HttpSync => "http_sync",
            Self::HttpWake => "http_wake",
            Self::HttpOther => "http_other",
            Self::HttpSensitive => "http_sensitive",
            Self::HttpUpgrade => "http_upgrade",
            Self::Handler => "handler",
            Self::DbAcquire => "db_acquire",
            Self::DbBegin => "db_begin",
            Self::DbQuery => "db_query",
            Self::DbTransaction => "db_transaction",
            Self::Sync => "sync",
            Self::WakeDelivery => "wake_delivery",
            Self::WakeRetry => "wake_retry",
            Self::McpSync => "mcp_sync",
            Self::McpWebhook => "mcp_webhook",
            Self::ProviderCall => "provider_call",
            Self::WsMessage => "ws_message",
        }
    }
    fn traceable(self) -> bool {
        !matches!(
            self,
            Self::HttpOther | Self::HttpSensitive | Self::HttpUpgrade
        )
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Span {
    pub(crate) op: Operation,
    pub(crate) outcome: Outcome,
    pub(crate) start_ns: u64,
    pub(crate) end_ns: u64,
}
#[derive(Debug)]
pub(crate) struct Trace {
    pub(crate) root: Span,
    pub(crate) children: Vec<Span>,
    pub(crate) trace_id: String,
    pub(crate) root_id: String,
    pub(crate) failure_reason: Option<FailureReason>,
}
pub(crate) struct Snapshot {
    pub(crate) counts: Vec<(Operation, Outcome, u64)>,
    pub(crate) durations: Vec<(Operation, [u64; 9], f64)>,
    pub(crate) connections: u64,
    pub(crate) telemetry: [u64; 4],
    pub(crate) depth: u64,
}

pub fn init(service: Service) {
    runtime::init(service);
}
pub async fn root<F: Future, C: FnOnce(&F::Output) -> Outcome>(
    op: Operation,
    future: F,
    classify: C,
) -> F::Output {
    runtime::root(op, future, classify).await
}
pub async fn child<F: Future, C: FnOnce(&F::Output) -> Outcome>(
    op: Operation,
    future: F,
    classify: C,
) -> F::Output {
    runtime::child(op, future, classify).await
}
pub struct ConnectionGuard {
    active: bool,
}
pub fn connection() -> ConnectionGuard {
    runtime::connection()
}
impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        runtime::disconnect(self.active);
    }
}
fn snapshot() -> Snapshot {
    runtime::snapshot()
}
fn export_error() {
    runtime::export_error();
}

pub async fn http(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::extract::MatchedPath;
    let route = classify_route(
        request
            .extensions()
            .get::<MatchedPath>()
            .map(MatchedPath::as_str),
    );
    let Some(op) = route else {
        return next.run(request).await;
    };
    runtime::root_with_reason(op, next.run(request), classify_response).await
}

fn classify_response(response: &axum::response::Response) -> (Outcome, Option<FailureReason>) {
    let status = response.status();
    let outcome = if status.is_server_error() {
        Outcome::Error
    } else if status.is_client_error() {
        Outcome::Rejected
    } else {
        Outcome::Ok
    };
    let reason = if status == axum::http::StatusCode::SERVICE_UNAVAILABLE {
        response.extensions().get::<FailureReason>().copied()
    } else {
        None
    };
    (outcome, reason)
}

#[cfg(test)]
mod tests {
    use super::{FailureReason, Operation, Outcome, classify_response, classify_route};

    #[test]
    fn reason_requires_the_final_503_response_extension() {
        let mut response = axum::response::Response::new(axum::body::Body::empty());
        response
            .extensions_mut()
            .insert(FailureReason::PoolTimedOut);
        assert_eq!(classify_response(&response), (Outcome::Ok, None));
        *response.status_mut() = axum::http::StatusCode::SERVICE_UNAVAILABLE;
        assert_eq!(
            classify_response(&response),
            (Outcome::Error, Some(FailureReason::PoolTimedOut))
        );
        response.extensions_mut().remove::<FailureReason>();
        assert_eq!(classify_response(&response), (Outcome::Error, None));
    }

    #[test]
    fn only_matched_safe_operations_can_produce_http_traces() {
        for path in ["/healthz", "/readyz"] {
            assert_eq!(classify_route(Some(path)), None);
        }
        assert_eq!(
            classify_route(Some("/v1/routes/{id}/wake")),
            Some(Operation::HttpWake)
        );
        assert_eq!(
            classify_route(Some("/v1/events")),
            Some(Operation::HttpSync)
        );
        assert_eq!(
            classify_route(Some("/hosted/v1/web/downloads")),
            Some(Operation::HttpApi)
        );
        for path in [
            None,
            Some("/hosted/private"),
            Some("/v1/routes/secret/wake"),
            Some("/v1/live"),
            Some("/v1/ws"),
        ] {
            assert!(!classify_route(path).unwrap().traceable());
        }
    }
}
