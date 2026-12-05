//! Per-login state for the sign-in relay: active-login cap, bounded step buffers, long polls and
//! expiry of idle logins. Timers use `tokio::time::Instant` so tests can pause the clock.

use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::Duration,
};

use peppy_hosted_api::connectors::LoginStep;
use tokio::{sync::Notify, time::Instant};
use uuid::Uuid;

use crate::bridge_protocol::{LoginStepFrame, MAX_ACTIVE_LOGINS};

/// Steps kept per login. The oldest is dropped first; `step_seq` shows the gap.
pub const MAX_LOGIN_STEPS: usize = 32;
/// Finished or idle logins are kept for this long.
pub const LOGIN_IDLE_TTL: Duration = Duration::from_secs(10 * 60);
/// Longest long poll a caller may request.
pub const STEPS_WAIT_MAX: Duration = Duration::from_secs(25);
/// Login records kept at once, finished ones included.
pub const MAX_LOGIN_RECORDS: usize = 16;

/// Why a login call was refused.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum LoginError {
    #[error("a login is already active")]
    Busy,
    #[error("no such login")]
    NotFound,
    #[error("login already finished")]
    Finished,
    #[error("login step is out of order")]
    Sequence,
}

impl LoginError {
    /// Public error code for the HTTP layer.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Busy => "login_active",
            Self::NotFound => "login_not_found",
            Self::Finished => "login_finished",
            Self::Sequence => "login_step_order",
        }
    }
}

struct Login {
    network: String,
    flow: String,
    steps: VecDeque<LoginStepFrame>,
    last_seq: u32,
    finished: bool,
    last_touched: Instant,
}

#[derive(Default)]
struct State {
    logins: HashMap<Uuid, Login>,
}

/// All logins this worker runs. Cheap to share behind an `Arc`.
#[derive(Default)]
pub struct LoginRegistry {
    state: Mutex<State>,
    changed: Notify,
}

impl LoginRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens a login, or refuses with `Busy` when `MAX_ACTIVE_LOGINS` are already active.
    pub fn start(&self, network: &str, flow: &str) -> Result<Uuid, LoginError> {
        let mut state = self.lock();
        let active = state
            .logins
            .values()
            .filter(|login| !login.finished)
            .count();
        if active >= MAX_ACTIVE_LOGINS {
            return Err(LoginError::Busy);
        }
        if state.logins.len() >= MAX_LOGIN_RECORDS {
            evict_one_finished(&mut state);
        }
        let id = Uuid::new_v4();
        state.logins.insert(
            id,
            Login {
                network: network.to_owned(),
                flow: flow.to_owned(),
                steps: VecDeque::new(),
                last_seq: 0,
                finished: false,
                last_touched: Instant::now(),
            },
        );
        Ok(id)
    }

    /// Buffers one step from the bridge. A terminal step (`complete`, `failed`, `cancelled`)
    /// finishes the login and frees its slot.
    pub fn push(&self, frame: LoginStepFrame) -> Result<(), LoginError> {
        let mut state = self.lock();
        let login = state
            .logins
            .get_mut(&frame.login_id)
            .ok_or(LoginError::NotFound)?;
        if login.finished {
            return Err(LoginError::Finished);
        }
        if frame.step_seq <= login.last_seq {
            return Err(LoginError::Sequence);
        }
        login.last_seq = frame.step_seq;
        login.last_touched = Instant::now();
        if login.steps.len() == MAX_LOGIN_STEPS {
            login.steps.pop_front();
        }
        if is_terminal(&frame.step) {
            login.finished = true;
        }
        login.steps.push_back(frame);
        self.changed.notify_waiters();
        Ok(())
    }

    /// Returns buffered steps with `step_seq > after`. Waits up to `wait` (capped at
    /// `STEPS_WAIT_MAX`) when there are none, and returns early on a new step or when the login
    /// finishes.
    pub async fn steps(
        &self,
        login_id: Uuid,
        after: u32,
        wait: Duration,
    ) -> Result<Vec<LoginStepFrame>, LoginError> {
        let deadline = Instant::now() + wait.min(STEPS_WAIT_MAX);
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.lock();
                let login = state
                    .logins
                    .get_mut(&login_id)
                    .ok_or(LoginError::NotFound)?;
                login.last_touched = Instant::now();
                let fresh: Vec<LoginStepFrame> = login
                    .steps
                    .iter()
                    .filter(|step| step.step_seq > after)
                    .cloned()
                    .collect();
                if !fresh.is_empty() || login.finished || Instant::now() >= deadline {
                    return Ok(fresh);
                }
            }
            let _ = tokio::time::timeout_at(deadline, notified).await;
        }
    }

    /// Client cancel: records a `cancelled` step, finishes the login and frees its slot. The
    /// caller also sends `login_cancel` to the bridge.
    pub fn cancel(&self, login_id: Uuid) -> Result<(), LoginError> {
        let mut state = self.lock();
        let login = state
            .logins
            .get_mut(&login_id)
            .ok_or(LoginError::NotFound)?;
        if login.finished {
            return Ok(());
        }
        let seq = login.last_seq + 1;
        login.last_seq = seq;
        login.finished = true;
        login.last_touched = Instant::now();
        if login.steps.len() == MAX_LOGIN_STEPS {
            login.steps.pop_front();
        }
        login.steps.push_back(LoginStepFrame {
            login_id,
            step_seq: seq,
            step: LoginStep::Cancelled {},
        });
        self.changed.notify_waiters();
        Ok(())
    }

    /// Marks a login finished without a step (for example, when the bridge disconnects).
    pub fn finish(&self, login_id: Uuid) -> Result<(), LoginError> {
        let mut state = self.lock();
        let login = state
            .logins
            .get_mut(&login_id)
            .ok_or(LoginError::NotFound)?;
        login.finished = true;
        self.changed.notify_waiters();
        Ok(())
    }

    /// Removes logins idle for `LOGIN_IDLE_TTL`. Returns the active ones it removed, so the caller
    /// can send `login_cancel` to the bridge for them.
    pub fn expire_idle(&self) -> Vec<Uuid> {
        let now = Instant::now();
        let mut state = self.lock();
        let expired: Vec<Uuid> = state
            .logins
            .iter()
            .filter(|(_, login)| now.duration_since(login.last_touched) >= LOGIN_IDLE_TTL)
            .map(|(id, _)| *id)
            .collect();
        let mut active = Vec::new();
        for id in expired {
            let was_active = state
                .logins
                .remove(&id)
                .is_some_and(|login| !login.finished);
            if was_active {
                active.push(id);
            }
        }
        self.changed.notify_waiters();
        active
    }

    /// Network and flow of a login, for the caller's own checks.
    pub fn describe(&self, login_id: Uuid) -> Option<(String, String)> {
        let state = self.lock();
        state
            .logins
            .get(&login_id)
            .map(|login| (login.network.clone(), login.flow.clone()))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // A panic while the lock was held leaves plain data behind; keep serving it.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn is_terminal(step: &LoginStep) -> bool {
    matches!(
        step,
        LoginStep::Complete { .. } | LoginStep::Failed { .. } | LoginStep::Cancelled {}
    )
}

fn evict_one_finished(state: &mut State) {
    let oldest = state
        .logins
        .iter()
        .filter(|(_, login)| login.finished)
        .min_by_key(|(_, login)| login.last_touched)
        .map(|(id, _)| *id);
    if let Some(id) = oldest {
        state.logins.remove(&id);
    }
}
