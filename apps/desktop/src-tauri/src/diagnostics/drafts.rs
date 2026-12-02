//! Content-free draft synchronization diagnostics. Values are milliseconds for
//! preflight and wait, counts for apply, and absent for all other stages.
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

macro_rules! vocabulary {
    ($name:ident { $($variant:ident = $code:literal => $label:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u8)]
        pub(crate) enum $name { $($variant = $code),+ }
        impl $name {
            fn legend() -> &'static str {
                concat!($($code, ":", $label, ","),+)
            }
        }
    };
}

vocabulary!(Stage {
    Preflight = 1 => "preflight", Wait = 2 => "wait", Put = 3 => "put",
    Pull = 4 => "pull", Apply = 5 => "apply", Post = 6 => "post", Queue = 7 => "queue"
});
vocabulary!(Reason {
    Started = 1 => "started", Ready = 2 => "ready", Local = 3 => "local",
    Busy = 4 => "busy", MediaPending = 5 => "media_pending", Offline = 6 => "offline",
    Stale = 7 => "stale", Review = 8 => "review", Rejected = 9 => "rejected",
    Unavailable = 10 => "unavailable", Paused = 11 => "paused", NoPending = 12 => "no_pending",
    Cancelled = 13 => "cancelled", Accepted = 14 => "accepted", Duplicate = 15 => "duplicate",
    Conflict = 16 => "conflict", BranchLimit = 17 => "branch_limit",
    AttachmentUnavailable = 18 => "attachment_unavailable", RecordTooLarge = 19 => "record_too_large",
    InvalidRequest = 20 => "invalid_request", Sent = 21 => "sent", Discarded = 22 => "discarded",
    Expired = 23 => "expired", Transient = 24 => "transient", Unsupported = 25 => "unsupported",
    Other = 26 => "other", OwnEcho = 27 => "own_echo", StaleOwnHead = 28 => "stale_own_head",
    Adopted = 29 => "adopted", Merged = 30 => "merged", BranchClosed = 31 => "branch_closed",
    Terminal = 32 => "terminal", Quarantined = 33 => "quarantined", Recovered = 34 => "recovered",
    RecoveryFailed = 35 => "recovery_failed", Inconclusive = 36 => "inconclusive",
    Committed = 37 => "committed", Failed = 38 => "failed"
});

const EVENT: u32 = 37;
const FIELD_STAGE: u32 = 74;
const FAILURE_INTERVAL: Duration = Duration::from_secs(60);
const STAGE_COUNT: usize = Stage::Queue as usize + 1;
const REASON_COUNT: usize = Reason::Failed as usize + 1;
type Slots = [[Option<(u64, Instant)>; REASON_COUNT]; STAGE_COUNT];
#[derive(Clone, Copy)]
struct DraftEvent {
    trace: u64,
    stage: Stage,
    reason: Reason,
    value: Option<i64>,
}
static NEXT_TRACE: AtomicU64 = AtomicU64::new(1);
// The opt-in recorder is process-wide, so native sessions share its cooldown.
// Clear and switch changes advance its generation and reset the effective cooldown.
static BACKGROUND_FAILURES: OnceLock<Mutex<Slots>> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static CAPTURE_FAILURES: Mutex<Slots> = const { Mutex::new([[None; REASON_COUNT]; STAGE_COUNT]) };
}

#[cfg(test)]
pub(super) fn reset_capture_throttle() {
    CAPTURE_FAILURES.with(|slots| *slots.lock().unwrap() = [[None; REASON_COUNT]; STAGE_COUNT]);
}

/// Process-local, non-domain trace for one foreground send. Allocated whether or not recording is
/// on, so a send begun while off keeps a real trace once recording turns on mid-send. Emission
/// still samples recording consent for every event.
pub(crate) fn new_send_trace() -> u64 {
    NEXT_TRACE
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_add(1)
        })
        .unwrap_or(0)
}

fn failure(stage: Stage, reason: Reason) -> bool {
    if stage == Stage::Apply {
        return matches!(
            reason,
            Reason::Failed
                | Reason::RecoveryFailed
                | Reason::Transient
                | Reason::Offline
                | Reason::Unavailable
                | Reason::Other
                | Reason::Inconclusive
        );
    }
    matches!(
        reason,
        Reason::Busy
            | Reason::MediaPending
            | Reason::Offline
            | Reason::Stale
            | Reason::Review
            | Reason::Rejected
            | Reason::Unavailable
            | Reason::Paused
            | Reason::Conflict
            | Reason::BranchLimit
            | Reason::AttachmentUnavailable
            | Reason::RecordTooLarge
            | Reason::InvalidRequest
            | Reason::Expired
            | Reason::Transient
            | Reason::Unsupported
            | Reason::Other
            | Reason::Terminal
            | Reason::Quarantined
            | Reason::RecoveryFailed
            | Reason::Inconclusive
            | Reason::Failed
    )
}

fn admitted(
    slots: &mut Slots,
    generation: u64,
    stage: Stage,
    reason: Reason,
    now: Instant,
) -> bool {
    let slot = &mut slots[stage as usize][reason as usize];
    if slot.is_some_and(|(old_generation, last)| {
        old_generation == generation && now.saturating_duration_since(last) < FAILURE_INTERVAL
    }) {
        return false;
    }
    *slot = Some((generation, now));
    true
}

pub(crate) fn record(trace: u64, stage: Stage, reason: Reason, value: Option<i64>) {
    let event = DraftEvent {
        trace,
        stage,
        reason,
        value,
    };
    let generation = super::recording_generation();
    if generation.is_none() {
        return;
    }
    #[cfg(test)]
    if super::CAPTURE.with(|slot| slot.borrow().is_some()) {
        CAPTURE_FAILURES.with(|slots| {
            emit(generation, slots, Instant::now(), event, |fields, admit| {
                if admit() {
                    super::record_traced(EVENT, trace, fields);
                }
            });
        });
        return;
    }
    let slots = BACKGROUND_FAILURES.get_or_init(|| Mutex::new([[None; REASON_COUNT]; STAGE_COUNT]));
    emit(generation, slots, Instant::now(), event, |fields, admit| {
        if let (Some(log), Some(generation)) = (super::ACTIVE.get(), generation) {
            send_to(log, generation, trace, fields, admit);
        }
    });
}

fn emit(
    generation: Option<u64>,
    slots: &Mutex<Slots>,
    now: Instant,
    event: DraftEvent,
    send: impl FnOnce(&[(u32, i64)], &mut dyn FnMut() -> bool),
) {
    let Some(generation) = generation else { return };
    let DraftEvent {
        trace,
        stage,
        reason,
        value,
    } = event;
    let mut admit = || {
        if trace != 0 || !failure(stage, reason) {
            return true;
        }
        let Ok(mut slots) = slots.try_lock() else {
            return false;
        };
        admitted(&mut slots, generation, stage, reason, now)
    };
    let mut fields = vec![
        (FIELD_STAGE, stage as i64),
        (super::FIELD_REASON, reason as i64),
    ];
    if let Some(value) = value.filter(|value| *value >= 0) {
        match stage {
            Stage::Preflight | Stage::Wait => fields.push((super::FIELD_DELAY_MS, value)),
            Stage::Apply => fields.push((super::FIELD_COUNT, value)),
            _ => {}
        }
    }
    send(&fields, &mut admit);
}

fn send_to(
    log: &super::recorder::DiagnosticsLog,
    generation: u64,
    trace: u64,
    fields: &[(u32, i64)],
    admit: &mut dyn FnMut() -> bool,
) {
    let line = super::format_traced_record(
        EVENT,
        super::session_token(),
        super::elapsed_ms(),
        trace,
        fields,
    );
    log.accept_generation(line, generation, admit);
}

pub(super) fn append_legend(header: &mut String) {
    let _ = write!(
        header,
        " draft_stages={} draft_reasons={}",
        Stage::legend().trim_end_matches(','),
        Reason::legend().trim_end_matches(',')
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emit_respects_recorder_generations_and_preserves_progress_and_foreground() {
        let dir = tempfile::tempdir().unwrap();
        let log = super::super::recorder::DiagnosticsLog::new(dir.path().into(), "test".into());
        let slots = Mutex::new([[None; REASON_COUNT]; STAGE_COUNT]);
        let now = Instant::now();
        let mut lines = Vec::new();
        macro_rules! send {
            ($trace:expr, $stage:expr, $reason:expr) => {{
                let trace = $trace;
                emit(
                    log.enabled().then(|| log.generation()),
                    &slots,
                    now,
                    DraftEvent {
                        trace,
                        stage: $stage,
                        reason: $reason,
                        value: None,
                    },
                    |fields, admit| {
                        if admit() {
                            let line =
                                super::super::format_traced_record(EVENT, 1, 0, trace, fields);
                            super::super::record_traced_to(&log, EVENT, trace, fields);
                            lines.push(line);
                        }
                    },
                );
            }};
        }
        send!(0, Stage::Pull, Reason::Failed);
        assert!(lines.is_empty());
        log.set_enabled(true);
        send!(0, Stage::Pull, Reason::Failed);
        send!(0, Stage::Pull, Reason::Failed);
        send!(11, Stage::Pull, Reason::Failed);
        send!(11, Stage::Pull, Reason::Failed);
        send!(0, Stage::Apply, Reason::Conflict);
        send!(0, Stage::Apply, Reason::Conflict);
        send!(0, Stage::Apply, Reason::Terminal);
        send!(0, Stage::Apply, Reason::Terminal);
        send!(0, Stage::Apply, Reason::Quarantined);
        send!(0, Stage::Apply, Reason::Quarantined);
        assert_eq!(lines.len(), 9);
        assert!(lines[1].contains("trace=11"));
        log.clear().unwrap();
        send!(0, Stage::Pull, Reason::Failed);
        log.set_enabled(false);
        send!(0, Stage::Pull, Reason::Failed);
        assert_eq!(lines.len(), 10);
        log.set_enabled(true);
        send!(0, Stage::Pull, Reason::Failed);
        assert_eq!(lines.len(), 11);
        assert!(lines
            .iter()
            .all(|line| super::super::recorder::is_valid_record(line)));
    }

    #[test]
    fn stale_generation_cannot_enqueue_or_replace_the_new_cooldown() {
        let dir = tempfile::tempdir().unwrap();
        let log = super::super::recorder::DiagnosticsLog::new(dir.path().into(), "test".into());
        let slots = Mutex::new([[None; REASON_COUNT]; STAGE_COUNT]);
        let now = Instant::now();
        log.set_enabled(true);
        let old = log.generation();
        log.clear().unwrap();
        let new = log.generation();
        let send = |generation, trace| {
            emit(
                Some(generation),
                &slots,
                now,
                DraftEvent {
                    trace,
                    stage: Stage::Pull,
                    reason: Reason::Failed,
                    value: None,
                },
                |fields, admit| send_to(&log, generation, trace, fields, admit),
            );
        };
        send(new, 0);
        send(old, 0);
        send(old, 123);
        send(new, 0);
        let path = dir.path().join("export.txt");
        log.export_to(&path).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        let draft_records: Vec<_> = text
            .lines()
            .filter(|line| line.starts_with("event=37 "))
            .collect();
        assert_eq!(draft_records.len(), 1);
        assert!(draft_records[0].contains("trace=0 "));
    }

    #[test]
    fn generated_correlated_traces_export_from_shared_emitter() {
        let dir = tempfile::tempdir().unwrap();
        let log = super::super::recorder::DiagnosticsLog::new(dir.path().into(), "test".into());
        let slots = Mutex::new([[None; REASON_COUNT]; STAGE_COUNT]);
        let guard = super::super::start_capture();
        let trace = new_send_trace();
        drop(guard);
        assert_ne!(trace, 0);
        log.set_enabled(true);
        let generation = log.generation();
        for stage in [Stage::Preflight, Stage::Post] {
            emit(
                Some(generation),
                &slots,
                Instant::now(),
                DraftEvent {
                    trace,
                    stage,
                    reason: Reason::Started,
                    value: None,
                },
                |fields, admit| send_to(&log, generation, trace, fields, admit),
            );
        }
        let path = dir.path().join("export.txt");
        log.export_to(&path).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        let records: Vec<_> = text
            .lines()
            .filter(|line| line.starts_with("event=37 "))
            .collect();
        assert_eq!(records.len(), 2);
        assert!(records
            .iter()
            .all(|line| line.contains(&format!("trace={trace} "))));
    }

    #[test]
    fn repeated_background_failures_are_bounded_by_stage_and_reason() {
        let mut slots = [[None; REASON_COUNT]; STAGE_COUNT];
        let now = Instant::now();
        assert!(admitted(&mut slots, 1, Stage::Pull, Reason::Failed, now));
        assert!(!admitted(&mut slots, 1, Stage::Pull, Reason::Failed, now));
        assert!(admitted(&mut slots, 1, Stage::Apply, Reason::Failed, now));
        assert!(admitted(
            &mut slots,
            1,
            Stage::Pull,
            Reason::Failed,
            now + FAILURE_INTERVAL
        ));
    }

    fn draft_line_count(text: &str) -> usize {
        text.lines()
            .filter(|line| line.starts_with("event=37 "))
            .count()
    }

    #[test]
    fn a_full_queue_refusal_counts_as_dropped_and_keeps_the_cooldown_for_the_next_event() {
        use super::super::recorder::{DiagnosticsLog, QUEUE_CAPACITY};
        let dir = tempfile::tempdir().unwrap();
        let log = DiagnosticsLog::new(dir.path().into(), "test".into());
        log.set_enabled(true);
        let generation = log.generation();
        for index in 0..QUEUE_CAPACITY {
            log.accept(format!(
                "event=29 session=1 timestamp_ms={index} trace=0 29=1 19=1"
            ));
        }
        assert_eq!(log.queued_records(), QUEUE_CAPACITY);
        let slots = Mutex::new([[None; REASON_COUNT]; STAGE_COUNT]);
        let now = Instant::now();
        let send = |trace| {
            emit(
                Some(generation),
                &slots,
                now,
                DraftEvent {
                    trace,
                    stage: Stage::Pull,
                    reason: Reason::Failed,
                    value: None,
                },
                |fields, admit| send_to(&log, generation, trace, fields, admit),
            );
        };

        send(0);
        assert_eq!(
            log.status().dropped,
            1,
            "one refusal at capacity is one drop"
        );
        assert!(
            slots.lock().unwrap()[Stage::Pull as usize][Reason::Failed as usize].is_none(),
            "a capacity refusal consumes no cooldown"
        );

        log.process_pending();
        assert_eq!(log.queued_records(), 0);
        send(0);
        assert_eq!(
            log.status().dropped,
            1,
            "the next eligible event is admitted"
        );
        assert_eq!(log.queued_records(), 1);

        log.process_pending();
        let path = dir.path().join("export.txt");
        log.export_to(&path).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert_eq!(draft_line_count(&text), 1);
        assert!(text
            .lines()
            .any(|line| line.starts_with("event=24 ") && line.ends_with(" 34=1 35=1")));
    }

    #[test]
    fn a_send_begun_while_off_keeps_a_foreground_trace_when_recording_turns_on() {
        use super::super::recorder::DiagnosticsLog;
        let dir = tempfile::tempdir().unwrap();
        let log = DiagnosticsLog::new(dir.path().into(), "test".into());
        // Allocated while recording is off: the trace is still real.
        let trace = new_send_trace();
        assert_ne!(trace, 0);
        log.set_enabled(true);
        let generation = log.generation();
        let slots = Mutex::new([[None; REASON_COUNT]; STAGE_COUNT]);
        let now = Instant::now();
        let send = |trace| {
            emit(
                Some(generation),
                &slots,
                now,
                DraftEvent {
                    trace,
                    stage: Stage::Put,
                    reason: Reason::Failed,
                    value: None,
                },
                |fields, admit| send_to(&log, generation, trace, fields, admit),
            );
        };

        // A same-reason background failure takes the cooldown; the foreground one still records.
        send(0);
        send(0);
        send(trace);
        log.process_pending();
        let path = dir.path().join("export.txt");
        log.export_to(&path).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        let records: Vec<_> = text
            .lines()
            .filter(|line| line.starts_with("event=37 "))
            .collect();
        assert_eq!(records.len(), 2);
        assert!(records
            .iter()
            .all(|line| super::super::recorder::is_valid_record(line)));
        assert!(records
            .iter()
            .any(|line| line.contains(" trace=0 74=3 29=38")));
        assert!(records
            .iter()
            .any(|line| line.contains(&format!(" trace={trace} 74=3 29=38"))));
    }
}
