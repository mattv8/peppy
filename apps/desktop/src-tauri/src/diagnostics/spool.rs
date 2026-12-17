use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use peppy_hosted_api::diagnostics::AUTO_SHARE_SPOOL_BYTES;

use super::{live_socket_reason, EVENT_LIVE_SOCKET, FIELD_REASON};

fn is_context_wake(line: &str) -> bool {
    let mut fields = line.split_whitespace();
    let event = fields.next().and_then(|field| field.strip_prefix("event="));
    event.and_then(|value| value.parse::<u32>().ok()) == Some(EVENT_LIVE_SOCKET)
        && fields.any(|field| {
            field.split_once('=').is_some_and(|(key, value)| {
                key.parse::<u32>().ok() == Some(FIELD_REASON)
                    && value.parse::<i64>().ok() == Some(live_socket_reason::CONTEXT_WAKE)
            })
        })
}

/// Upper bound on one continuous upload's decoded record bytes, including newlines.
pub(crate) const MAX_CONTINUOUS_BATCH_BYTES: usize = 256 * 1024;
/// Upper bound on the records of one continuous upload.
pub(crate) const MAX_CONTINUOUS_BATCH_LINES: usize = 2_000;

#[derive(Default)]
struct State {
    active: bool,
    lines: VecDeque<String>,
    bytes: usize,
    peeked_count: usize,
    peeked_evicted: usize,
}

impl State {
    fn clear(&mut self) {
        self.lines.clear();
        self.bytes = 0;
        self.peeked_count = 0;
        self.peeked_evicted = 0;
    }

    fn pop_front(&mut self) {
        if let Some(line) = self.lines.pop_front() {
            self.bytes -= line.len() + 1;
        }
    }
}

#[derive(Default)]
pub(crate) struct AutoShareSpool(Mutex<State>);

impl AutoShareSpool {
    pub(crate) fn set_active(&self, active: bool) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.active = active;
        if !active {
            state.clear();
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).active
    }

    pub(crate) fn append_accepted(&self, lines: &[String]) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.active {
            return;
        }
        for line in lines {
            if is_context_wake(line) {
                continue;
            }
            state.bytes += line.len() + 1;
            state.lines.push_back(line.clone());
            while state.bytes > AUTO_SHARE_SPOOL_BYTES {
                state.pop_front();
                if state.peeked_count > 0 {
                    state.peeked_count -= 1;
                    state.peeked_evicted += 1;
                }
            }
        }
    }

    /// Takes the oldest records, bounded by both batch caps. Always takes one record when any
    /// is retained, so a single oversized record cannot stall the drain.
    pub(crate) fn peek_batch(&self) -> Vec<String> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut batch = Vec::new();
        let mut bytes = 0usize;
        for line in &state.lines {
            if batch.len() == MAX_CONTINUOUS_BATCH_LINES {
                break;
            }
            let size = line.len() + 1;
            if !batch.is_empty() && bytes + size > MAX_CONTINUOUS_BATCH_BYTES {
                break;
            }
            bytes += size;
            batch.push(line.clone());
        }
        state.peeked_count = batch.len();
        state.peeked_evicted = 0;
        batch
    }

    pub(crate) fn acknowledge(&self, count: usize) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let count = count
            .saturating_sub(state.peeked_evicted)
            .min(state.peeked_count);
        for _ in 0..count {
            state.pop_front();
        }
        state.peeked_count = 0;
        state.peeked_evicted = 0;
    }

    pub(crate) fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inactive_and_clear_do_not_retain_records() {
        let spool = AutoShareSpool::default();
        spool.append_accepted(&["first".into()]);
        assert!(spool.peek_batch().is_empty());
        spool.set_active(true);
        spool.append_accepted(&["first".into()]);
        spool.clear();
        assert!(spool.peek_batch().is_empty());
        spool.append_accepted(&["second".into()]);
        spool.set_active(false);
        assert!(!spool.is_active());
        assert!(spool.peek_batch().is_empty());
    }

    #[test]
    fn eviction_and_partial_acknowledgement_preserve_new_records() {
        let spool = AutoShareSpool::default();
        spool.set_active(true);
        let line = "x".repeat(1023);
        spool.append_accepted(&vec![line.clone(); 512]);
        let batch = spool.peek_batch();
        spool.append_accepted(&["new".into()]);
        spool.acknowledge(batch.len());
        let mut remaining = Vec::new();
        loop {
            let next = spool.peek_batch();
            if next.is_empty() {
                break;
            }
            spool.acknowledge(next.len());
            remaining.extend(next);
        }
        assert_eq!(remaining.last().map(String::as_str), Some("new"));
    }

    #[test]
    fn full_spool_drains_in_bounded_batches() {
        let spool = AutoShareSpool::default();
        spool.set_active(true);
        let line = "x".repeat(1023);
        spool.append_accepted(&vec![line; 512]);
        let mut drained = 0;
        let mut batches = 0;
        loop {
            let batch = spool.peek_batch();
            if batch.is_empty() {
                break;
            }
            let bytes: usize = batch.iter().map(|line| line.len() + 1).sum();
            assert!(batch.len() <= MAX_CONTINUOUS_BATCH_LINES);
            assert!(bytes <= MAX_CONTINUOUS_BATCH_BYTES);
            drained += batch.len();
            batches += 1;
            spool.acknowledge(batch.len());
        }
        assert_eq!(drained, 512);
        assert_eq!(batches, 2);
    }

    #[test]
    fn short_records_are_capped_by_line_count() {
        let spool = AutoShareSpool::default();
        spool.set_active(true);
        spool.append_accepted(&vec!["x".to_owned(); 2_500]);
        assert_eq!(spool.peek_batch().len(), MAX_CONTINUOUS_BATCH_LINES);
    }
}
