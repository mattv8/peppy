//! Login registry: active-login cap, bounded step buffers, long polls, cancel, finish and idle
//! expiry. Runs on a paused tokio clock.

use std::time::Duration;

use peppy_connector::{
    bridge_protocol::{LoginStepFrame, MAX_ACTIVE_LOGINS},
    login::{LOGIN_IDLE_TTL, LoginError, LoginRegistry, MAX_LOGIN_STEPS, STEPS_WAIT_MAX},
};
use peppy_hosted_api::connectors::LoginStep;
use tokio::time::Instant;
use uuid::Uuid;

fn wait_step(login_id: Uuid, seq: u32) -> LoginStepFrame {
    LoginStepFrame {
        login_id,
        step_seq: seq,
        step: LoginStep::Wait { message: None },
    }
}

fn complete_step(login_id: Uuid, seq: u32) -> LoginStepFrame {
    LoginStepFrame {
        login_id,
        step_seq: seq,
        step: LoginStep::Complete {
            account_id: "acct1".into(),
            display_name: "Alice".into(),
        },
    }
}

#[tokio::test(start_paused = true)]
async fn a_third_active_login_is_refused_with_login_active() {
    let registry = LoginRegistry::new();
    for _ in 0..MAX_ACTIVE_LOGINS {
        registry.start("whatsapp", "qr").unwrap();
    }

    let refused = registry.start("whatsapp", "qr").unwrap_err();

    assert_eq!(refused, LoginError::Busy);
    assert_eq!(refused.code(), "login_active");
}

#[tokio::test(start_paused = true)]
async fn a_finished_login_frees_its_slot() {
    let registry = LoginRegistry::new();
    let first = registry.start("whatsapp", "qr").unwrap();
    registry.start("whatsapp", "qr").unwrap();
    registry.push(complete_step(first, 1)).unwrap();

    assert!(registry.start("whatsapp", "qr").is_ok());
}

#[tokio::test(start_paused = true)]
async fn long_poll_returns_early_on_a_new_step() {
    let registry = std::sync::Arc::new(LoginRegistry::new());
    let login = registry.start("whatsapp", "qr").unwrap();
    let pusher = std::sync::Arc::clone(&registry);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        pusher.push(wait_step(login, 1)).unwrap();
    });
    let started = Instant::now();

    let steps = registry.steps(login, 0, STEPS_WAIT_MAX).await.unwrap();

    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].step_seq, 1);
    assert!(started.elapsed() < STEPS_WAIT_MAX, "returned early");
}

#[tokio::test(start_paused = true)]
async fn long_poll_returns_empty_after_its_wait() {
    let registry = LoginRegistry::new();
    let login = registry.start("whatsapp", "qr").unwrap();
    let started = Instant::now();

    let steps = registry
        .steps(login, 0, Duration::from_secs(3))
        .await
        .unwrap();

    assert!(steps.is_empty());
    assert_eq!(started.elapsed(), Duration::from_secs(3));
}

#[tokio::test(start_paused = true)]
async fn long_poll_wait_is_capped_at_twenty_five_seconds() {
    let registry = LoginRegistry::new();
    let login = registry.start("whatsapp", "qr").unwrap();
    let started = Instant::now();

    let steps = registry
        .steps(login, 0, Duration::from_secs(600))
        .await
        .unwrap();

    assert!(steps.is_empty());
    assert_eq!(started.elapsed(), STEPS_WAIT_MAX);
}

#[tokio::test(start_paused = true)]
async fn only_steps_after_the_cursor_are_returned() {
    let registry = LoginRegistry::new();
    let login = registry.start("whatsapp", "qr").unwrap();
    registry.push(wait_step(login, 1)).unwrap();
    registry.push(wait_step(login, 2)).unwrap();
    registry.push(wait_step(login, 3)).unwrap();

    let steps = registry.steps(login, 1, Duration::ZERO).await.unwrap();

    assert_eq!(steps.iter().map(|s| s.step_seq).collect::<Vec<_>>(), [2, 3]);
}

#[tokio::test(start_paused = true)]
async fn step_buffer_is_bounded_and_drops_the_oldest() {
    let registry = LoginRegistry::new();
    let login = registry.start("whatsapp", "qr").unwrap();
    let total = MAX_LOGIN_STEPS as u32 + 8;
    for seq in 1..=total {
        registry.push(wait_step(login, seq)).unwrap();
    }

    let steps = registry.steps(login, 0, Duration::ZERO).await.unwrap();

    assert_eq!(steps.len(), MAX_LOGIN_STEPS);
    assert_eq!(steps.first().unwrap().step_seq, 9, "oldest eight dropped");
    assert_eq!(steps.last().unwrap().step_seq, total);
}

#[tokio::test(start_paused = true)]
async fn step_sequence_must_increase() {
    let registry = LoginRegistry::new();
    let login = registry.start("whatsapp", "qr").unwrap();
    registry.push(wait_step(login, 2)).unwrap();

    assert_eq!(
        registry.push(wait_step(login, 2)).unwrap_err(),
        LoginError::Sequence
    );
    assert_eq!(
        registry.push(wait_step(login, 1)).unwrap_err(),
        LoginError::Sequence
    );
}

#[tokio::test(start_paused = true)]
async fn terminal_step_finishes_the_login_and_wakes_pollers() {
    let registry = std::sync::Arc::new(LoginRegistry::new());
    let login = registry.start("whatsapp", "qr").unwrap();
    let pusher = std::sync::Arc::clone(&registry);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        pusher.push(complete_step(login, 1)).unwrap();
    });

    let steps = registry.steps(login, 0, STEPS_WAIT_MAX).await.unwrap();

    assert!(matches!(steps[0].step, LoginStep::Complete { .. }));
    assert_eq!(
        registry.push(wait_step(login, 2)).unwrap_err(),
        LoginError::Finished
    );
}

#[tokio::test(start_paused = true)]
async fn cancel_records_a_cancelled_step_and_frees_the_slot() {
    let registry = LoginRegistry::new();
    let login = registry.start("whatsapp", "qr").unwrap();
    registry.start("whatsapp", "qr").unwrap();

    registry.cancel(login).unwrap();

    let steps = registry.steps(login, 0, Duration::ZERO).await.unwrap();
    assert!(matches!(
        steps.last().unwrap().step,
        LoginStep::Cancelled {}
    ));
    assert!(registry.start("whatsapp", "qr").is_ok());
    // Repeating cancel is harmless; a late bridge step is refused.
    registry.cancel(login).unwrap();
    assert_eq!(
        registry.push(wait_step(login, 9)).unwrap_err(),
        LoginError::Finished
    );
}

#[tokio::test(start_paused = true)]
async fn finish_frees_the_slot_without_a_step() {
    let registry = LoginRegistry::new();
    let login = registry.start("whatsapp", "qr").unwrap();
    registry.start("whatsapp", "qr").unwrap();
    assert_eq!(
        registry.start("whatsapp", "qr").unwrap_err(),
        LoginError::Busy
    );

    registry.finish(login).unwrap();

    assert!(registry.start("whatsapp", "qr").is_ok());
}

#[tokio::test(start_paused = true)]
async fn unknown_login_is_not_found() {
    let registry = LoginRegistry::new();
    let missing = Uuid::new_v4();

    assert_eq!(
        registry.push(wait_step(missing, 1)).unwrap_err(),
        LoginError::NotFound
    );
    assert_eq!(
        registry
            .steps(missing, 0, Duration::ZERO)
            .await
            .unwrap_err(),
        LoginError::NotFound
    );
    assert_eq!(registry.cancel(missing).unwrap_err(), LoginError::NotFound);
}

#[tokio::test(start_paused = true)]
async fn idle_active_login_expires_and_is_reported_for_cancel() {
    let registry = LoginRegistry::new();
    let idle = registry.start("whatsapp", "qr").unwrap();
    tokio::time::advance(Duration::from_secs(60)).await;
    let fresh = registry.start("whatsapp", "qr").unwrap();
    assert_eq!(
        registry.start("whatsapp", "qr").unwrap_err(),
        LoginError::Busy
    );

    tokio::time::advance(LOGIN_IDLE_TTL - Duration::from_secs(60)).await;
    let expired = registry.expire_idle();

    assert_eq!(
        expired,
        vec![idle],
        "only the login idle for the full TTL expires"
    );
    assert!(registry.start("whatsapp", "qr").is_ok(), "slot freed");
    assert!(registry.steps(fresh, 0, Duration::ZERO).await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn polling_keeps_a_login_alive() {
    let registry = LoginRegistry::new();
    let login = registry.start("whatsapp", "qr").unwrap();
    tokio::time::advance(LOGIN_IDLE_TTL - Duration::from_secs(60)).await;
    registry.steps(login, 0, Duration::ZERO).await.unwrap();
    tokio::time::advance(LOGIN_IDLE_TTL - Duration::from_secs(60)).await;

    assert!(registry.expire_idle().is_empty());
}
