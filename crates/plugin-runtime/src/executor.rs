//! Host-call executor: one process-wide pool of worker threads runs every plugin's host calls.
//! A guest waits for its job with a timeout; a full queue, an expired job or a job whose sandbox
//! is gone is answered without calling the dispatcher.

use std::{
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvError, SyncSender, TrySendError},
    },
    thread,
    time::Instant,
};

use peppy_plugin_api::{CallContext, HostDispatcher, HostError, HostErrorCode};
use serde_json::Value;

/// Worker threads shared by every plugin sandbox in the process.
pub(crate) const HOST_WORKERS: usize = 4;
/// Host calls waiting for a worker; a full queue answers `limit_exceeded`.
pub(crate) const HOST_QUEUE_CAPACITY: usize = 32;

static EXECUTOR: OnceLock<Result<HostExecutor, String>> = OnceLock::new();

/// The process-wide executor, started on first use.
pub(crate) fn executor() -> Result<&'static HostExecutor, HostError> {
    EXECUTOR
        .get_or_init(|| HostExecutor::spawn(HOST_WORKERS, HOST_QUEUE_CAPACITY))
        .as_ref()
        .map_err(|message| unavailable(message))
}

pub(crate) fn unavailable(message: &str) -> HostError {
    HostError {
        code: HostErrorCode::Unavailable,
        message: message.to_owned(),
    }
}

/// One host call waiting for a worker.
pub(crate) struct HostJob {
    /// Cleared when the owning sandbox is torn down; the job is then skipped.
    pub sandbox_alive: Arc<AtomicBool>,
    /// Set by the guest when it gave up waiting; the job is then skipped.
    pub cancelled: Arc<AtomicBool>,
    pub dispatcher: Arc<dyn HostDispatcher>,
    pub ctx: CallContext,
    pub method: String,
    pub args: Value,
    pub deadline: Instant,
    pub reply: SyncSender<Result<Value, HostError>>,
}

/// A fixed pool of worker threads fed by one bounded queue.
pub(crate) struct HostExecutor {
    jobs: SyncSender<HostJob>,
}

impl HostExecutor {
    pub(crate) fn spawn(workers: usize, capacity: usize) -> Result<Self, String> {
        let (jobs, receiver) = mpsc::sync_channel(capacity);
        let receiver = Arc::new(Mutex::new(receiver));
        for index in 0..workers {
            let receiver = Arc::clone(&receiver);
            thread::Builder::new()
                .name(format!("peppy-plugin-host-{index}"))
                .spawn(move || serve(&receiver))
                .map_err(|error| error.to_string())?;
        }
        Ok(Self { jobs })
    }

    /// Queues a job without blocking. A full queue is `limit_exceeded`.
    pub(crate) fn submit(&self, job: HostJob) -> Result<(), HostError> {
        self.jobs.try_send(job).map_err(|error| match error {
            TrySendError::Full(_) => HostError {
                code: HostErrorCode::LimitExceeded,
                message: "host call queue is full".to_owned(),
            },
            TrySendError::Disconnected(_) => unavailable("host call executor is not running"),
        })
    }
}

fn serve(receiver: &Mutex<Receiver<HostJob>>) {
    loop {
        let next = receiver.lock().map_or(Err(RecvError), |queue| queue.recv());
        match next {
            Ok(job) => run(job),
            Err(RecvError) => return,
        }
    }
}

fn run(job: HostJob) {
    let HostJob {
        sandbox_alive,
        cancelled,
        dispatcher,
        ctx,
        method,
        args,
        deadline,
        reply,
    } = job;
    let outcome = if !sandbox_alive.load(Ordering::SeqCst) || cancelled.load(Ordering::SeqCst) {
        Err(HostError {
            code: HostErrorCode::Stale,
            message: "host call is no longer wanted".to_owned(),
        })
    } else if Instant::now() >= deadline {
        Err(HostError {
            code: HostErrorCode::LimitExceeded,
            message: "host call deadline passed before it started".to_owned(),
        })
    } else {
        panic::catch_unwind(AssertUnwindSafe(|| {
            dispatcher.call_with_deadline(&ctx, &method, args, deadline)
        }))
        .unwrap_or_else(|_| Err(unavailable("host call panicked")))
    };
    // The guest may have stopped waiting; a closed reply channel is not an error.
    let _ = reply.send(outcome);
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        sync::{Mutex, mpsc::Sender},
        thread::ThreadId,
        time::Duration,
    };

    use super::*;

    const WAIT: Duration = Duration::from_secs(10);

    /// Records the thread and the number of calls it served.
    #[derive(Default)]
    struct Recording {
        threads: Mutex<HashSet<ThreadId>>,
        calls: Mutex<usize>,
    }

    impl HostDispatcher for Recording {
        fn call(
            &self,
            _ctx: &CallContext,
            _method: &str,
            _args: Value,
        ) -> Result<Value, HostError> {
            self.threads.lock().unwrap().insert(thread::current().id());
            *self.calls.lock().unwrap() += 1;
            Ok(Value::Null)
        }
    }

    /// Reports when a call starts and blocks until released.
    struct Gate {
        started: Mutex<Sender<()>>,
        release: Mutex<Receiver<()>>,
    }

    impl HostDispatcher for Gate {
        fn call(
            &self,
            _ctx: &CallContext,
            _method: &str,
            _args: Value,
        ) -> Result<Value, HostError> {
            self.started.lock().unwrap().send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            Ok(Value::Null)
        }
    }

    fn alive() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(true))
    }

    fn job(
        dispatcher: Arc<dyn HostDispatcher>,
        deadline: Instant,
        sandbox_alive: Arc<AtomicBool>,
    ) -> (HostJob, Receiver<Result<Value, HostError>>) {
        let (reply, answer) = mpsc::sync_channel(1);
        let job = HostJob {
            sandbox_alive,
            cancelled: Arc::new(AtomicBool::new(false)),
            dispatcher,
            ctx: CallContext {
                plugin_id: "com.example.notes".to_owned(),
                instance: 1,
                generation: 1,
                surface: None,
                conversation_id: None,
                message_id: None,
            },
            method: "storage.get".to_owned(),
            args: Value::Null,
            deadline,
            reply,
        };
        (job, answer)
    }

    fn far() -> Instant {
        Instant::now() + WAIT
    }

    #[test]
    fn host_calls_run_on_the_four_workers_only() {
        let executor = HostExecutor::spawn(HOST_WORKERS, 64).expect("executor starts");
        let recording = Arc::new(Recording::default());
        let answers: Vec<_> = (0..40)
            .map(|_| {
                let (job, answer) = job(Arc::clone(&recording) as _, far(), alive());
                executor.submit(job).expect("queue has room");
                answer
            })
            .collect();
        for answer in answers {
            answer
                .recv_timeout(WAIT)
                .expect("answered")
                .expect("served");
        }
        assert_eq!(*recording.calls.lock().unwrap(), 40);
        let threads = recording.threads.lock().unwrap().len();
        assert!(
            (1..=HOST_WORKERS).contains(&threads),
            "{threads} threads served host calls"
        );
    }

    #[test]
    fn a_full_queue_reports_limit_exceeded() {
        let executor = HostExecutor::spawn(1, 1).expect("executor starts");
        let (started_tx, started) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let gate = Arc::new(Gate {
            started: Mutex::new(started_tx),
            release: Mutex::new(release_rx),
        });
        let (running, running_answer) = job(Arc::clone(&gate) as _, far(), alive());
        executor.submit(running).expect("worker takes it");
        started.recv_timeout(WAIT).expect("worker is busy");
        let (queued, queued_answer) = job(Arc::clone(&gate) as _, far(), alive());
        executor.submit(queued).expect("the one queue slot is free");
        let (overflow, _overflow_answer) = job(Arc::clone(&gate) as _, far(), alive());
        let error = executor.submit(overflow).expect_err("queue is full");
        assert_eq!(error.code, HostErrorCode::LimitExceeded);
        release_tx.send(()).unwrap();
        release_tx.send(()).unwrap();
        running_answer.recv_timeout(WAIT).unwrap().unwrap();
        queued_answer.recv_timeout(WAIT).unwrap().unwrap();
    }

    #[test]
    fn queued_jobs_of_a_torn_down_sandbox_never_run() {
        let executor = HostExecutor::spawn(1, 4).expect("executor starts");
        let (started_tx, started) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let gate = Arc::new(Gate {
            started: Mutex::new(started_tx),
            release: Mutex::new(release_rx),
        });
        let (running, running_answer) = job(Arc::clone(&gate) as _, far(), alive());
        executor.submit(running).expect("worker takes it");
        started.recv_timeout(WAIT).expect("worker is busy");

        let recording = Arc::new(Recording::default());
        let torn_down = Arc::new(AtomicBool::new(false));
        let (queued, queued_answer) = job(Arc::clone(&recording) as _, far(), torn_down);
        executor.submit(queued).expect("queued behind the worker");
        release_tx.send(()).unwrap();
        running_answer.recv_timeout(WAIT).unwrap().unwrap();

        let stale = queued_answer.recv_timeout(WAIT).unwrap().unwrap_err();
        assert_eq!(stale.code, HostErrorCode::Stale);
        assert_eq!(*recording.calls.lock().unwrap(), 0);
    }

    #[test]
    fn expired_and_cancelled_jobs_never_reach_the_dispatcher() {
        let executor = HostExecutor::spawn(1, 4).expect("executor starts");
        let recording = Arc::new(Recording::default());

        let (expired, expired_answer) = job(
            Arc::clone(&recording) as _,
            Instant::now() - Duration::from_millis(1),
            alive(),
        );
        executor.submit(expired).expect("queued");
        let error = expired_answer.recv_timeout(WAIT).unwrap().unwrap_err();
        assert_eq!(error.code, HostErrorCode::LimitExceeded);

        let (cancelled, cancelled_answer) = job(Arc::clone(&recording) as _, far(), alive());
        cancelled.cancelled.store(true, Ordering::SeqCst);
        executor.submit(cancelled).expect("queued");
        let error = cancelled_answer.recv_timeout(WAIT).unwrap().unwrap_err();
        assert_eq!(error.code, HostErrorCode::Stale);

        assert_eq!(*recording.calls.lock().unwrap(), 0);
    }
}
