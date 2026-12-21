use crate::{ConnectionGuard, Operation, Outcome, Service, Snapshot, Span, Trace};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;

pub(super) const BOUNDS: [f64; 8] = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 1.0, 5.0];
const MAX_CHILDREN: usize = 15;

#[derive(Default)]
struct Metrics {
    counts: HashMap<(Operation, Outcome), u64>,
    durations: HashMap<Operation, ([u64; 9], f64)>,
    connections: u64,
    telemetry: [u64; 4],
}
impl Metrics {
    // PromQL rate needs a sample *before* an isolated error or retry.
    fn for_service(service: Service) -> Self {
        use Operation::*;
        let operations: &[Operation] = match service {
            Service::Hosted => &[
                HttpApi,
                HttpSync,
                HttpOther,
                HttpSensitive,
                HttpUpgrade,
                DbAcquire,
                DbBegin,
                DbQuery,
                DbTransaction,
                Sync,
                ProviderCall,
                WsMessage,
            ],
            Service::Relay => &[
                HttpWake,
                HttpOther,
                Handler,
                DbAcquire,
                DbBegin,
                DbTransaction,
                WakeDelivery,
                WakeRetry,
                ProviderCall,
            ],
            Service::HostedMcp => &[HttpOther, McpSync, McpWebhook],
        };
        let mut metrics = Self::default();
        for &op in operations {
            for outcome in [Outcome::Ok, Outcome::Error, Outcome::Rejected] {
                metrics.counts.insert((op, outcome), 0);
            }
            if op != HttpUpgrade {
                metrics.durations.insert(op, ([0; 9], 0.0));
            }
        }
        metrics
    }
    fn record(&mut self, op: Operation, outcome: Outcome, seconds: f64) {
        *self.counts.entry((op, outcome)).or_default() += 1;
        if op == Operation::HttpUpgrade {
            return;
        }
        let (buckets, sum) = self.durations.entry(op).or_insert(([0; 9], 0.0));
        let index = BOUNDS
            .iter()
            .position(|bound| seconds <= *bound)
            .unwrap_or(8);
        buckets[index] += 1;
        *sum += seconds;
    }
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            counts: self
                .counts
                .iter()
                .map(|(&(op, outcome), &count)| (op, outcome, count))
                .collect(),
            durations: self
                .durations
                .iter()
                .map(|(&op, &(buckets, sum))| (op, buckets, sum))
                .collect(),
            connections: self.connections,
            telemetry: self.telemetry,
            depth: 0,
        }
    }
}
struct Rate {
    recent: VecDeque<Instant>,
}
impl Rate {
    fn new() -> Self {
        Self {
            recent: VecDeque::new(),
        }
    }
    fn allow(&mut self, now: Instant, priority: bool) -> bool {
        while self
            .recent
            .front()
            .is_some_and(|time| now.duration_since(*time) >= Duration::from_secs(60))
        {
            self.recent.pop_front();
        }
        // Successful requests can't exhaust the last ten slots during a spike.
        if self.recent.len() >= if priority { 30 } else { 20 } {
            return false;
        }
        self.recent.push_back(now);
        true
    }
}
struct State {
    service: Service,
    metrics: Mutex<Metrics>,
    rate: Mutex<Rate>,
    priority: mpsc::Sender<Trace>,
    baseline: mpsc::Sender<Trace>,
}
static STATE: OnceLock<Option<State>> = OnceLock::new();
tokio::task_local! { static CONTEXT: Option<Arc<Mutex<Vec<Span>>>>; }

pub(crate) fn init(service: Service) {
    STATE.get_or_init(|| {
        let (priority, priority_rx) = mpsc::channel(32);
        let (baseline, baseline_rx) = mpsc::channel(32);
        let metrics = Metrics::for_service(service);
        if !crate::export::start(service, metrics.snapshot(), priority_rx, baseline_rx) {
            return None;
        }
        Some(State {
            service,
            metrics: Mutex::new(metrics),
            rate: Mutex::new(Rate::new()),
            priority,
            baseline,
        })
    });
}
fn state() -> Option<&'static State> {
    STATE.get().and_then(Option::as_ref)
}
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}
fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(u64::MAX as u128) as u64
}
fn record(op: Operation, outcome: Outcome, start_ns: u64, elapsed: Duration) -> Span {
    let end_ns = start_ns.saturating_add(elapsed.as_nanos().min(u64::MAX as u128) as u64);
    if let Some(state) = state() {
        lock(&state.metrics).record(op, outcome, elapsed.as_secs_f64());
    }
    Span {
        op,
        outcome,
        start_ns,
        end_ns,
    }
}
fn telemetry(index: usize) {
    if let Some(state) = state() {
        lock(&state.metrics).telemetry[index] += 1;
    }
}
pub(crate) fn export_error() {
    telemetry(2);
}
pub(crate) fn snapshot() -> Snapshot {
    match state() {
        Some(state) => {
            let mut snapshot = lock(&state.metrics).snapshot();
            snapshot.depth = (state.priority.max_capacity() - state.priority.capacity()
                + state.baseline.max_capacity()
                - state.baseline.capacity()) as u64;
            snapshot
        }
        None => Metrics::default().snapshot(),
    }
}
pub(crate) fn connection() -> ConnectionGuard {
    let active = if let Some(state) = state() {
        lock(&state.metrics).connections += 1;
        true
    } else {
        false
    };
    ConnectionGuard { active }
}
pub(crate) fn disconnect(active: bool) {
    if active && let Some(state) = state() {
        let mut metrics = lock(&state.metrics);
        metrics.connections = metrics.connections.saturating_sub(1);
    }
}

pub(crate) async fn child<F: Future, C: FnOnce(&F::Output) -> Outcome>(
    op: Operation,
    future: F,
    classify: C,
) -> F::Output {
    let timing = state().map(|_| (now_ns(), Instant::now()));
    let output = future.await;
    if let Some((start_ns, start)) = timing {
        let span = record(op, classify(&output), start_ns, start.elapsed());
        let _ = CONTEXT.try_with(|context| {
            if let Some(context) = context {
                let mut spans = lock(context);
                if spans.len() < MAX_CHILDREN {
                    spans.push(span);
                }
            }
        });
    }
    output
}
pub(crate) async fn root<F: Future, C: FnOnce(&F::Output) -> Outcome>(
    op: Operation,
    future: F,
    classify: C,
) -> F::Output {
    root_with_reason(op, future, |output| (classify(output), None)).await
}

pub(crate) async fn root_with_reason<
    F: Future,
    C: FnOnce(&F::Output) -> (Outcome, Option<crate::FailureReason>),
>(
    op: Operation,
    future: F,
    classify: C,
) -> F::Output {
    let Some(state) = state() else {
        return future.await;
    };
    if CONTEXT.try_with(|_| ()).is_ok() {
        return child(op, future, |output| classify(output).0).await;
    }
    let start_ns = now_ns();
    let start = Instant::now();
    let spans = if op.traceable() {
        Some(Arc::new(Mutex::new(Vec::new())))
    } else {
        None
    };
    let output = CONTEXT.scope(spans.clone(), future).await;
    let elapsed = start.elapsed();
    let (outcome, reason) = classify(&output);
    let root = record(op, outcome, start_ns, elapsed);
    if let Some(spans) = spans {
        let priority = root.outcome == Outcome::Error || elapsed >= Duration::from_secs(1);
        if !priority && rand::random::<f64>() >= 0.01 {
            telemetry(0);
            return output;
        }
        if !lock(&state.rate).allow(Instant::now(), priority) {
            telemetry(3);
            return output;
        }
        let failure_reason = if state.service == Service::Hosted
            && op == Operation::HttpSync
            && outcome == Outcome::Error
        {
            reason
        } else {
            None
        };
        let trace_id = format!("{:032x}", rand::random::<u128>().max(1));
        let root_id = format!("{:016x}", rand::random::<u64>().max(1));
        let trace = Trace {
            root,
            children: std::mem::take(&mut *lock(&spans)),
            trace_id: trace_id.clone(),
            root_id: root_id.clone(),
            failure_reason,
        };
        let sender = if priority {
            &state.priority
        } else {
            &state.baseline
        };
        if sender.try_send(trace).is_err() {
            telemetry(1);
        } else if failure_reason == Some(crate::FailureReason::PoolTimedOut) {
            tracing::warn!(target: "peppy_server::api::sync", failure_reason = "pool_timed_out", trace_id = trace_id.as_str(), span_id = root_id.as_str(), "sync.failed");
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            lock(&self.0).extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn sparse_failure_has_a_counter_baseline_before_its_first_sample() {
        let mut metrics = Metrics::for_service(Service::Hosted);
        metrics.record(Operation::HttpSync, Outcome::Ok, 0.01);
        assert!(
            metrics
                .snapshot()
                .counts
                .contains(&(Operation::HttpSync, Outcome::Error, 0))
        );
        metrics.record(Operation::HttpSync, Outcome::Error, 0.1);
        assert!(
            metrics
                .snapshot()
                .counts
                .contains(&(Operation::HttpSync, Outcome::Error, 1))
        );
    }
    #[test]
    fn histogram_uses_non_cumulative_buckets() {
        let mut metrics = Metrics::default();
        metrics.record(Operation::DbQuery, Outcome::Ok, 0.005);
        metrics.record(Operation::DbQuery, Outcome::Error, 6.0);
        let (_, buckets, sum) = metrics
            .snapshot()
            .durations
            .into_iter()
            .find(|(op, _, _)| *op == Operation::DbQuery)
            .unwrap();
        assert_eq!(buckets[0], 1);
        assert_eq!(buckets[8], 1);
        assert_eq!(sum, 6.005);
    }
    #[test]
    fn rate_limit_allows_thirty_per_minute() {
        let mut rate = Rate::new();
        let now = Instant::now();
        for _ in 0..20 {
            assert!(rate.allow(now, false));
        }
        assert!(!rate.allow(now, false));
        for _ in 0..10 {
            assert!(rate.allow(now, true));
        }
        assert!(!rate.allow(now, true));
        assert!(rate.allow(now + Duration::from_secs(60), false));
    }

    #[test]
    fn task_context_limits_children_and_suppresses_metrics_only_traces() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let writer = events.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || Capture(writer.clone()))
            .finish();
        let _subscriber = tracing::subscriber::set_default(subscriber);
        let (priority, mut priority_rx) = mpsc::channel(1);
        let (baseline, _baseline_rx) = mpsc::channel(32);
        assert!(
            STATE
                .set(Some(State {
                    service: Service::Hosted,
                    metrics: Mutex::new(Metrics::default()),
                    rate: Mutex::new(Rate::new()),
                    priority,
                    baseline,
                }))
                .is_ok()
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let spans = Arc::new(Mutex::new(Vec::new()));
        runtime.block_on(CONTEXT.scope(Some(spans.clone()), async {
            for _ in 0..20 {
                child(Operation::DbQuery, async {}, |_| Outcome::Ok).await;
            }
        }));
        assert_eq!(lock(&spans).len(), 15);
        runtime.block_on(root_with_reason(Operation::HttpSync, async {}, |_| {
            (Outcome::Error, Some(crate::FailureReason::PoolTimedOut))
        }));
        let trace = priority_rx.try_recv().unwrap();
        assert_eq!(
            trace.failure_reason,
            Some(crate::FailureReason::PoolTimedOut)
        );
        assert_eq!(trace.trace_id.len(), 32);
        assert_eq!(trace.root_id.len(), 16);
        assert_ne!(trace.trace_id, "00000000000000000000000000000000");
        assert_ne!(trace.root_id, "0000000000000000");
        runtime.block_on(root_with_reason(Operation::HttpSync, async {}, |_| {
            (Outcome::Error, Some(crate::FailureReason::PoolTimedOut))
        }));
        let next_trace = priority_rx.try_recv().unwrap();
        assert_ne!(trace.trace_id, next_trace.trace_id);
        assert_ne!(trace.root_id, next_trace.root_id);
        let log = String::from_utf8(lock(&events).clone()).unwrap();
        assert!(log.contains("sync.failed"));
        assert_eq!(log.matches("sync.failed").count(), 2);
        assert!(log.contains("WARN"));
        assert!(log.contains("peppy_server::api::sync"));
        assert!(log.contains("failure_reason=\"pool_timed_out\""));
        assert!(log.contains(&trace.trace_id));
        assert!(log.contains(&trace.root_id));
        runtime.block_on(root_with_reason(Operation::HttpWake, async {}, |_| {
            (Outcome::Error, Some(crate::FailureReason::PoolTimedOut))
        }));
        assert_eq!(priority_rx.try_recv().unwrap().failure_reason, None);
        assert_eq!(String::from_utf8(lock(&events).clone()).unwrap(), log);
        runtime.block_on(async {
            tokio::select! {
                biased;
                _ = root_with_reason(Operation::HttpSync, std::future::pending::<()>(), |_| {
                    (Outcome::Error, Some(crate::FailureReason::PoolTimedOut))
                }) => panic!("pending request completed"),
                _ = tokio::task::yield_now() => {}
            }
        });
        assert!(priority_rx.try_recv().is_err());
        assert_eq!(String::from_utf8(lock(&events).clone()).unwrap(), log);
        state()
            .unwrap()
            .priority
            .try_send(Trace {
                root: record(Operation::HttpSync, Outcome::Error, 1, Duration::ZERO),
                children: Vec::new(),
                trace_id: trace.trace_id.clone(),
                root_id: trace.root_id.clone(),
                failure_reason: None,
            })
            .unwrap();
        runtime.block_on(root_with_reason(Operation::HttpSync, async {}, |_| {
            (Outcome::Error, Some(crate::FailureReason::PoolTimedOut))
        }));
        assert_eq!(String::from_utf8(lock(&events).clone()).unwrap(), log);
        priority_rx.try_recv().unwrap();
        *lock(&state().unwrap().rate) = Rate::new();
        runtime.block_on(root(
            Operation::HttpSensitive,
            async {
                root(Operation::Sync, async {}, |_| Outcome::Error).await;
            },
            |_| Outcome::Error,
        ));
        assert!(priority_rx.try_recv().is_err());
        assert!(
            snapshot()
                .counts
                .contains(&(Operation::Sync, Outcome::Error, 1))
        );

        // A closed collector queue cannot affect the result, including after
        // the priority budget is exhausted. Counters are independent of both.
        drop(priority_rx);
        runtime.block_on(root_with_reason(Operation::HttpSync, async {}, |_| {
            (Outcome::Error, Some(crate::FailureReason::PoolTimedOut))
        }));
        assert_eq!(String::from_utf8(lock(&events).clone()).unwrap(), log);
        *lock(&state().unwrap().rate) = Rate::new();
        runtime.block_on(async {
            for i in 0..35 {
                assert_eq!(
                    root(Operation::HttpWake, async { i }, |_| Outcome::Error).await,
                    i
                );
            }
        });
        runtime.block_on(root_with_reason(Operation::HttpSync, async {}, |_| {
            (Outcome::Error, Some(crate::FailureReason::PoolTimedOut))
        }));
        assert_eq!(String::from_utf8(lock(&events).clone()).unwrap(), log);
        let totals = snapshot();
        assert!(
            totals
                .counts
                .contains(&(Operation::HttpWake, Outcome::Error, 36))
        );
        assert_eq!(totals.telemetry, [0, 32, 0, 6]);
    }
}
