//! Fetch address policy (spec §6 "Fetch"): the production resolver refuses IP literals and
//! private, loopback, link-local and metadata addresses before any connection. Literals need no
//! DNS, so these checks run offline. Resolution happens once per fetch and the connection is
//! pinned to the returned addresses (`fetch::send_pinned`), which closes DNS rebinding; that
//! pinning is covered by `peppy-egress-policy`'s `pinned_request_dials_checked_addresses`.

use std::future::Future;

use peppy_plugin_api::HostErrorCode;
use url::Url;

use crate::plugins::fetch::{PinnedResolver, Resolver};

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(future)
}

#[test]
fn production_resolver_refuses_literal_private_loopback_link_local_and_metadata_addresses() {
    let refused = [
        "https://169.254.169.254/latest/meta-data/",
        "https://127.0.0.1/",
        "https://10.0.0.1/",
        "https://192.168.1.10/",
        "https://172.16.0.5/",
        "https://100.64.0.1/",
        "https://0.0.0.0/",
        "https://[::1]/",
        "https://[fe80::1]/",
        "https://[fd00::1]/",
        "https://[::ffff:169.254.169.254]/",
    ];
    for raw in refused {
        let url = Url::parse(raw).expect("test URL parses");
        let error =
            block_on(PinnedResolver.resolve(url)).expect_err(&format!("{raw} must be refused"));
        assert_eq!(error.code, HostErrorCode::PermissionDenied, "{raw}");
    }
}

#[test]
fn production_resolver_refuses_localhost_names_without_connecting() {
    let url = Url::parse("https://localhost/").expect("URL parses");
    let error = block_on(PinnedResolver.resolve(url)).expect_err("localhost must be refused");
    assert_eq!(error.code, HostErrorCode::PermissionDenied);
}
