//! DNS rebinding through the broker fetch path (spec §6 "Fetch", pinned resolution). A fetch
//! resolves its declared host once and connects only to that answer. A second answer, which a
//! rebinding server would send on a later lookup, is never asked for and never dialled.
//!
//! The resolver here is a test double, so it skips the production address policy. Its two
//! answers are loopback listeners, which makes "dialled" observable. The production policy is
//! covered by `resolver_policy.rs`.

use std::{
    net::TcpListener,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use peppy_plugin_api::{CallContext, HostDispatcher};
use serde_json::json;
use url::Url;

use crate::plugins::broker::{Broker, Identity, InstanceSpec};
use crate::plugins::data_source::test_support::FixtureDataSource;
use crate::plugins::fetch::test_support::FnResolver;
use crate::plugins::fetch::Resolution;
use crate::plugins::storage::{derive_storage_key, PluginStorage};

const PLUGIN: &str = "com.example.rebind";
const ORIGIN: &str = "https://rebind.example.test";

fn listener() -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    listener
}

fn storage(dir: &std::path::Path) -> Arc<PluginStorage> {
    let profile = peppy_crypto::KeyProfile::new(uuid::Uuid::from_u128(9), 1).expect("profile");
    let key = derive_storage_key(&[5; 32], &profile, "vault-a", PLUGIN).expect("key");
    Arc::new(PluginStorage::new(
        &dir.join("plugin"),
        key,
        "vault-a",
        PLUGIN,
    ))
}

#[test]
fn a_rebound_second_answer_is_never_asked_for_or_dialled() {
    let checked = listener();
    let rebound = listener();
    let checked_address = checked.local_addr().expect("address");
    let rebound_address = rebound.local_addr().expect("address");

    // First lookup: the checked address. Any later lookup: the rebound address.
    let lookups = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&lookups);
    let resolver = FnResolver(move |_url: Url| -> Resolution {
        let answer = if counter.fetch_add(1, Ordering::SeqCst) == 0 {
            checked_address
        } else {
            rebound_address
        };
        Box::pin(async move { Ok(vec![answer]) })
    });

    let dir = tempfile::tempdir().expect("dir");
    let broker = Arc::new(Broker::with_resolver(
        Arc::new(FixtureDataSource::default()),
        Arc::new(resolver),
    ));
    let instance = broker
        .register(InstanceSpec {
            identity: Identity {
                plugin_id: PLUGIN.to_owned(),
                plugin_name: "Notes".to_owned(),
                binding: "vault-a".to_owned(),
                tree_hash: "a".repeat(64),
                grant_revision: 3,
            },
            permissions: Vec::new(),
            origins: vec![ORIGIN.to_owned()],
            storage: storage(dir.path()),
        })
        .expect("instance registers");
    let call = CallContext {
        plugin_id: PLUGIN.to_owned(),
        instance,
        generation: 0,
        surface: None,
        conversation_id: None,
        message_id: None,
    };

    // The TLS handshake never completes against a plain listener, so the call fails. The test
    // checks where the connection went, not whether the request succeeded.
    let outcome = broker.call(
        &call,
        "fetch.request",
        json!({ "url": format!("{ORIGIN}/x") }),
    );
    assert!(outcome.is_err(), "a plain listener must not complete TLS");

    assert_eq!(
        lookups.load(Ordering::SeqCst),
        1,
        "the host was resolved more than once in one fetch"
    );
    assert!(
        checked.accept().is_ok(),
        "the connection did not reach the checked address"
    );
    assert_eq!(
        rebound.accept().err().map(|error| error.kind()),
        Some(std::io::ErrorKind::WouldBlock),
        "the rebound second answer was dialled"
    );
}
