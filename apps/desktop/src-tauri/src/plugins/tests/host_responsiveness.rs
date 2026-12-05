//! Host responsiveness during a sandbox stop (spec §6 "Sandbox"): while one plugin is stuck in an
//! infinite loop, another plugin's render completes, a non-plugin session read completes, and
//! both keep working after the stuck plugin is stopped.

use std::{
    fs,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use peppy_plugin_api::{
    PluginRenderResult, RenderContext, StopReason, SurfaceKind, SurfaceRef, Theme,
};

use crate::plugins::lifecycle::{Activation, Host};
use crate::secure_store::MemoryStore;
use crate::tests::{fixture_at, open, unlock, Fixture};

const STUCK: &str = "com.example.stuck";
const CALM: &str = "com.example.calm";

const STUCK_JS: &str = r#"
peppy.register({ views: { inbox: {
  render(ctx) { for (;;) {} },
  action(ctx, event) { return { kind: "none" }; },
} } });
"#;

const CALM_JS: &str = r#"
peppy.register({ views: { inbox: {
  render(ctx) { return { version: 1, root: { type: "text", text: "Inbox" } }; },
  action(ctx, event) { return { kind: "none" }; },
} } });
"#;

struct Vault {
    fixture: Fixture,
    activation: Activation,
    host: Arc<Host>,
}

fn vault() -> Vault {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let activation = Activation {
        plugins_root: fixture.dir.path().join("plugins"),
        secrets: Arc::new(MemoryStore::default()),
        session,
    };
    Vault {
        fixture,
        activation,
        host: Arc::new_cyclic(Host::new),
    }
}

/// Installs one plugin with a single `inbox` view through the host's own preview and install.
fn install(vault: &Vault, id: &str, main: &str) {
    let package = vault.fixture.dir.path().join(format!("package-{id}"));
    fs::create_dir_all(&package).expect("package folder");
    fs::write(
        package.join("peppy-plugin.json"),
        format!(
            r#"{{"id":"{id}","name":"{id}","version":"1.0.0","apiVersion":1,"main":"main.js","permissions":[],"origins":[],"contributes":{{"views":[{{"id":"inbox","title":"Inbox"}}]}}}}"#
        ),
    )
    .expect("manifest");
    fs::write(package.join("main.js"), main).expect("main");
    let ticket = vault.host.picker_ticket(&vault.activation).expect("ticket");
    let preview = vault
        .host
        .preview(&vault.activation, ticket, &package, false)
        .expect("preview");
    vault
        .host
        .install(&vault.activation, &preview.preview_id)
        .expect("install");
}

fn inbox() -> RenderContext {
    RenderContext {
        surface: SurfaceRef {
            kind: SurfaceKind::View,
            id: "inbox".to_owned(),
        },
        conversation_id: Some("conv-1".to_owned()),
        message_id: None,
        message: None,
        locale: "en".to_owned(),
        theme: Theme::Light,
    }
}

#[test]
fn a_stuck_plugin_does_not_block_another_plugin_or_a_session_read() {
    let vault = vault();
    install(&vault, STUCK, STUCK_JS);
    install(&vault, CALM, CALM_JS);

    thread::scope(|scope| {
        let stuck = scope.spawn(|| vault.host.render(&vault.activation, STUCK, inbox()));
        // Let the stuck render reach its loop before the other calls start.
        thread::sleep(Duration::from_millis(100));

        let started = Instant::now();
        let calm = vault.host.render(&vault.activation, CALM, inbox());
        let _connected = vault.activation.session.connected();
        let elapsed = started.elapsed();

        assert!(
            !stuck.is_finished(),
            "the stuck render ended before the check, so the check proved nothing"
        );
        assert!(
            matches!(calm, Ok(PluginRenderResult::Ok { .. })),
            "the calm plugin did not render while the other was stuck: {calm:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "the calm render and the session read took {elapsed:?} while a plugin was stuck"
        );

        let stopped = stuck.join().expect("stuck thread");
        assert!(
            matches!(
                stopped,
                Ok(PluginRenderResult::Stopped {
                    reason: StopReason::Timeout
                })
            ),
            "the stuck plugin was not stopped as a timeout: {stopped:?}"
        );
    });

    let after = vault.host.render(&vault.activation, CALM, inbox());
    assert!(
        matches!(after, Ok(PluginRenderResult::Ok { .. })),
        "the calm plugin stopped working after the stuck one was stopped: {after:?}"
    );
}
