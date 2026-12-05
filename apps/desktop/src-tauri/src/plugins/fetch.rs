//! `fetch.request`: HTTPS to declared origins only, through the shared egress policy. Connections
//! are pinned to the addresses the policy checked, redirects are not followed, and no cookie or
//! host credential is sent. One absolute deadline covers the lookup and the exchange, and the
//! instance lease is checked before every step that touches the network.
use super::broker::Lease;
use super::dto::host_error;
use peppy_egress_policy::{resolve_and_pin, UrlError};
use peppy_plugin_api::{FetchMethod, FetchRequest, FetchResponse, HostError, HostErrorCode};
use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::{Host, Url};

pub const MAX_URL_BYTES: usize = 2_048;
pub const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const MAX_REQUEST_HEADERS: usize = 20;
/// A fetch shares the invocation deadline and never runs longer than this.
pub const FETCH_DEADLINE_CAP: Duration = Duration::from_secs(2);
/// Below this much budget, neither a lookup nor a connect can finish, so none is attempted.
const MIN_NETWORK_BUDGET: Duration = Duration::from_millis(50);
const USER_AGENT: &str = "Peppy-Plugin-Fetch/1";
const RESPONSE_HEADERS: [&str; 6] = [
    "content-type",
    "content-length",
    "etag",
    "last-modified",
    "retry-after",
    "cache-control",
];

pub type Resolution = Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, HostError>> + Send>>;

/// Turns a URL's host into addresses that already passed the egress policy.
pub trait Resolver: Send + Sync {
    fn resolve(&self, url: Url) -> Resolution;
}

/// Production resolver: DNS through the shared egress policy, which rejects the whole set when any
/// address is forbidden.
pub struct PinnedResolver;

impl Resolver for PinnedResolver {
    fn resolve(&self, url: Url) -> Resolution {
        Box::pin(async move {
            let checked = resolve_and_pin(&url, &[]).await.map_err(map_policy_error)?;
            Ok(checked.addresses().to_vec())
        })
    }
}

/// A request that passed every check except DNS and address policy.
#[derive(Debug)]
pub struct PreparedFetch {
    url: Url,
    method: reqwest::Method,
    headers: Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)>,
    body: Option<String>,
}

/// The normalized `scheme://host[:port]` form of a declared origin, or `None` when the declaration
/// is not a plain HTTPS origin: no path, query, userinfo or IP literal.
pub fn normalize_origin(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let plain = url.scheme() == "https"
        && url.host_str().is_some()
        && !is_ip_literal(&url)
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    plain.then(|| url.origin().ascii_serialization())
}

pub fn origins_are_valid(origins: &[String]) -> bool {
    origins
        .iter()
        .all(|origin| normalize_origin(origin).is_some())
}

/// Re-checks the registered origins at the broker boundary, before any request is prepared.
pub fn validate_origins(origins: &[String]) -> Result<(), HostError> {
    if origins_are_valid(origins) {
        Ok(())
    } else {
        Err(invalid("A declared origin is not a plain HTTPS origin."))
    }
}

/// Validates the request against the plugin's declared origins. Origins are compared on the
/// normalized form, so `https://a.example:443` matches `https://a.example`.
pub fn prepare(origins: &[String], request: &FetchRequest) -> Result<PreparedFetch, HostError> {
    let url = parse_url(&request.url)?;
    let origin = url.origin().ascii_serialization();
    let declared = origins
        .iter()
        .filter_map(|raw| normalize_origin(raw))
        .any(|declared| declared == origin);
    if !declared {
        return Err(invalid("The fetch origin is not declared by this plugin."));
    }
    let headers = prepare_headers(request.headers.as_ref())?;
    let body = request.body.clone();
    if body
        .as_ref()
        .is_some_and(|body| body.len() > MAX_REQUEST_BODY_BYTES)
    {
        return Err(limit("The fetch body exceeds 256 KiB."));
    }
    Ok(PreparedFetch {
        url,
        method: method(request.method),
        headers,
        body,
    })
}

fn parse_url(raw: &str) -> Result<Url, HostError> {
    if raw.len() > MAX_URL_BYTES {
        return Err(invalid("The fetch URL is too long."));
    }
    let url = Url::parse(raw).map_err(|_| invalid("The fetch URL is invalid."))?;
    if url.scheme() != "https" {
        return Err(invalid("Fetch requires HTTPS."));
    }
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
        return Err(invalid("The fetch URL is invalid."));
    }
    if is_ip_literal(&url) {
        return Err(invalid("Fetch does not accept IP literals."));
    }
    Ok(url)
}

fn is_ip_literal(url: &Url) -> bool {
    matches!(url.host(), Some(Host::Ipv4(_) | Host::Ipv6(_)))
}

fn prepare_headers(
    headers: Option<&BTreeMap<String, String>>,
) -> Result<Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)>, HostError> {
    let Some(headers) = headers else {
        return Ok(Vec::new());
    };
    if headers.len() > MAX_REQUEST_HEADERS {
        return Err(limit("A fetch may send at most 20 headers."));
    }
    headers
        .iter()
        .map(|(name, value)| {
            if name.is_empty() || name != &name.to_ascii_lowercase() || is_forbidden(name) {
                return Err(invalid("A request header is not allowed."));
            }
            let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| invalid("A request header is not allowed."))?;
            let value = reqwest::header::HeaderValue::from_str(value)
                .map_err(|_| invalid("A request header value is invalid."))?;
            Ok((name, value))
        })
        .collect()
}

fn is_forbidden(name: &str) -> bool {
    matches!(
        name,
        "host"
            | "cookie"
            | "content-length"
            | "connection"
            | "transfer-encoding"
            | "upgrade"
            | "te"
            | "trailer"
            | "trailers"
    ) || name.starts_with("proxy-")
        || name.starts_with("sec-")
        || name.starts_with("trailer")
}

fn method(method: Option<FetchMethod>) -> reqwest::Method {
    match method.unwrap_or(FetchMethod::Get) {
        FetchMethod::Get => reqwest::Method::GET,
        FetchMethod::Post => reqwest::Method::POST,
        FetchMethod::Put => reqwest::Method::PUT,
        FetchMethod::Patch => reqwest::Method::PATCH,
        FetchMethod::Delete => reqwest::Method::DELETE,
    }
}

/// Runs one prepared request under the invocation's absolute deadline. The lookup runs on a
/// detached task: when the lease is cancelled or the deadline passes, the handle is dropped and
/// the lookup is abandoned, so this call returns at once even if the OS resolver is still busy.
pub async fn run(
    prepared: &PreparedFetch,
    resolver: Arc<dyn Resolver>,
    lease: Arc<Lease>,
    deadline: Instant,
) -> Result<FetchResponse, HostError> {
    lease.check()?;
    if deadline.saturating_duration_since(Instant::now()) < MIN_NETWORK_BUDGET {
        return Err(timed_out());
    }
    let url = prepared.url.clone();
    let lookup = tokio::spawn(async move { resolver.resolve(url).await });
    let addresses = tokio::select! {
        biased;
        () = lease.cancelled() => Err(stale()),
        joined = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), lookup) => {
            match joined {
                Err(_) => Err(timed_out()),
                Ok(Err(_)) => Err(unavailable()),
                Ok(Ok(result)) => result,
            }
        }
    }?;
    send_pinned(prepared, &addresses, &lease, deadline).await
}

/// Sends a prepared request to already-checked addresses. The client pins the host to those
/// addresses, follows no redirects and keeps no cookies. The lease is checked before the request
/// is written and before each body chunk is read.
pub async fn send_pinned(
    prepared: &PreparedFetch,
    addresses: &[SocketAddr],
    lease: &Lease,
    deadline: Instant,
) -> Result<FetchResponse, HostError> {
    lease.check()?;
    let host = prepared
        .url
        .host_str()
        .ok_or_else(|| invalid("The fetch URL is invalid."))?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(timed_out());
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(remaining)
        .connect_timeout(remaining)
        .no_proxy()
        .user_agent(USER_AGENT)
        .resolve_to_addrs(host, addresses)
        .build()
        .map_err(|_| unavailable())?;
    let mut builder = client.request(prepared.method.clone(), prepared.url.clone());
    for (name, value) in &prepared.headers {
        builder = builder.header(name.clone(), value.clone());
    }
    if let Some(body) = &prepared.body {
        builder = builder.body(body.clone());
    }
    tokio::select! {
        biased;
        () = lease.cancelled() => Err(stale()),
        outcome = tokio::time::timeout_at(
            tokio::time::Instant::from_std(deadline),
            exchange(builder, lease),
        ) => outcome.unwrap_or_else(|_| Err(timed_out())),
    }
}

async fn exchange(
    builder: reqwest::RequestBuilder,
    lease: &Lease,
) -> Result<FetchResponse, HostError> {
    lease.check()?;
    let mut response = builder.send().await.map_err(map_transport_error)?;
    let status = response.status().as_u16();
    let headers = allowed_response_headers(response.headers());
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(map_transport_error)? {
        lease.check()?;
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(limit("The fetch response exceeds 1 MiB."));
        }
        body.extend_from_slice(&chunk);
    }
    // Lossy decoding can grow the text (each invalid byte becomes a 3-byte replacement), so the
    // cap is checked on the text the plugin receives.
    let body_text = String::from_utf8_lossy(&body).into_owned();
    if body_text.len() > MAX_RESPONSE_BYTES {
        return Err(limit("The fetch response exceeds 1 MiB."));
    }
    Ok(FetchResponse {
        status,
        headers,
        body_text,
    })
}

fn allowed_response_headers(headers: &reqwest::header::HeaderMap) -> BTreeMap<String, String> {
    RESPONSE_HEADERS
        .iter()
        .filter_map(|name| {
            let value = headers.get(*name)?.to_str().ok()?;
            Some(((*name).to_owned(), value.to_owned()))
        })
        .collect()
}

fn map_policy_error(error: UrlError) -> HostError {
    match error {
        UrlError::Insecure | UrlError::Invalid => invalid("The fetch URL is invalid."),
        UrlError::Blocked => host_error(
            HostErrorCode::PermissionDenied,
            "The fetch destination is not allowed.",
        ),
        UrlError::Unresolved => unavailable(),
    }
}

fn map_transport_error(error: reqwest::Error) -> HostError {
    if error.is_timeout() {
        timed_out()
    } else {
        unavailable()
    }
}

fn invalid(message: &str) -> HostError {
    host_error(HostErrorCode::InvalidArgs, message)
}

fn limit(message: &str) -> HostError {
    host_error(HostErrorCode::LimitExceeded, message)
}

fn stale() -> HostError {
    host_error(HostErrorCode::Stale, "The plugin session has changed.")
}

fn unavailable() -> HostError {
    host_error(HostErrorCode::Unavailable, "The fetch failed.")
}

fn timed_out() -> HostError {
    host_error(HostErrorCode::Unavailable, "The fetch timed out.")
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::{map_policy_error, Resolution, Resolver};
    use url::Url;

    /// A resolver built from a closure, so tests can delay, pause or observe each lookup.
    pub struct FnResolver<F>(pub F);

    impl<F: Fn(Url) -> Resolution + Send + Sync> Resolver for FnResolver<F> {
        fn resolve(&self, url: Url) -> Resolution {
            (self.0)(url)
        }
    }

    /// The production address policy with loopback permitted (`peppy-egress-policy` test-support).
    /// Tests use literal addresses, so no DNS lookup happens; every other check still applies.
    pub struct LoopbackResolver;

    impl Resolver for LoopbackResolver {
        fn resolve(&self, url: Url) -> Resolution {
            Box::pin(async move {
                let checked = peppy_egress_policy::resolve_and_pin_with(&url, &[], true)
                    .await
                    .map_err(map_policy_error)?;
                Ok(checked.addresses().to_vec())
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{FnResolver, LoopbackResolver};
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    fn origins() -> Vec<String> {
        vec!["https://api.example.com".to_owned()]
    }

    fn request(url: &str) -> FetchRequest {
        FetchRequest {
            url: url.to_owned(),
            method: None,
            headers: None,
            body: None,
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn refuses_undeclared_insecure_and_literal_origins() {
        let undeclared = prepare(&origins(), &request("https://evil.example.com/x")).unwrap_err();
        assert_eq!(undeclared.code, HostErrorCode::InvalidArgs);
        assert_eq!(
            prepare(&origins(), &request("http://api.example.com/x"))
                .unwrap_err()
                .code,
            HostErrorCode::InvalidArgs
        );
        assert_eq!(
            prepare(&origins(), &request("https://user@api.example.com/x"))
                .unwrap_err()
                .code,
            HostErrorCode::InvalidArgs
        );
        assert_eq!(
            prepare(&origins(), &request("https://127.0.0.1/x"))
                .unwrap_err()
                .code,
            HostErrorCode::InvalidArgs
        );
        let long = format!("https://api.example.com/{}", "a".repeat(MAX_URL_BYTES));
        assert_eq!(
            prepare(&origins(), &request(&long)).unwrap_err().code,
            HostErrorCode::InvalidArgs
        );
        assert!(prepare(
            &["https://api.example.com:443".to_owned()],
            &request("https://api.example.com/x")
        )
        .is_ok());
    }

    #[test]
    fn declared_origins_must_be_plain_https_origins() {
        assert!(normalize_origin("https://api.example.com:443").is_some());
        for raw in [
            "http://api.example.com",
            "https://api.example.com/path",
            "https://api.example.com?q=1",
            "https://user@api.example.com",
            "https://10.0.0.1",
            "https://[::1]",
        ] {
            assert!(normalize_origin(raw).is_none(), "{raw}");
            assert!(validate_origins(&[raw.to_owned()]).is_err(), "{raw}");
        }
    }

    #[test]
    fn refuses_forbidden_and_uppercase_headers_and_too_many_headers() {
        for name in [
            "host",
            "Cookie",
            "sec-fetch-mode",
            "proxy-authorization",
            "content-length",
        ] {
            let mut req = request("https://api.example.com/x");
            req.headers = Some(BTreeMap::from([(name.to_owned(), "1".to_owned())]));
            assert_eq!(
                prepare(&origins(), &req).unwrap_err().code,
                HostErrorCode::InvalidArgs,
                "{name}"
            );
        }
        let mut many = request("https://api.example.com/x");
        many.headers = Some(
            (0..=MAX_REQUEST_HEADERS)
                .map(|index| (format!("x-{index}"), "v".to_owned()))
                .collect(),
        );
        assert_eq!(
            prepare(&origins(), &many).unwrap_err().code,
            HostErrorCode::LimitExceeded
        );
    }

    #[test]
    fn refuses_oversize_bodies() {
        let mut req = request("https://api.example.com/x");
        req.method = Some(FetchMethod::Post);
        req.body = Some("b".repeat(MAX_REQUEST_BODY_BYTES + 1));
        assert_eq!(
            prepare(&origins(), &req).unwrap_err().code,
            HostErrorCode::LimitExceeded
        );
    }

    #[test]
    fn near_expired_deadline_makes_no_lookup() {
        let lookups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&lookups);
        let resolver = Arc::new(FnResolver(move |_url: Url| -> Resolution {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(Vec::new()) })
        }));
        let prepared = prepare(&origins(), &request("https://api.example.com/x")).unwrap();
        let error = block_on(run(
            &prepared,
            resolver,
            Arc::new(Lease::new(0)),
            Instant::now() + Duration::from_millis(10),
        ))
        .unwrap_err();
        assert_eq!(error.code, HostErrorCode::Unavailable);
        assert_eq!(lookups.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// Serves one canned response per connection on a loopback socket.
    fn serve(responses: Vec<(Vec<u8>, Option<Duration>)>) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for (response, delay) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut head = Vec::new();
                let mut chunk = [0_u8; 512];
                while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => head.extend_from_slice(&chunk[..count]),
                    }
                }
                if let Some(delay) = delay {
                    thread::sleep(delay);
                }
                let _ = stream.write_all(&response);
            }
        });
        (address, handle)
    }

    // Plain HTTP to the loopback server: the TLS step is not under test here, only pinning,
    // redirects, headers and bounds. `send_pinned` itself never checks the scheme.
    fn prepared(url: &str) -> PreparedFetch {
        PreparedFetch {
            url: Url::parse(url).unwrap(),
            method: reqwest::Method::GET,
            headers: Vec::new(),
            body: None,
        }
    }

    // The URL carries the test server's port, because the pinned client uses the URL's port.
    fn loopback(url: &str, address: SocketAddr) -> PreparedFetch {
        let mut prepared = prepared(url);
        prepared.url.set_port(Some(address.port())).unwrap();
        prepared
    }

    /// Runs through the production address policy with loopback permitted, so the literal
    /// `127.0.0.1` host is checked, pinned and connected without any DNS lookup.
    fn run_loopback(
        url: &str,
        address: SocketAddr,
        lease: &Arc<Lease>,
        deadline: Instant,
    ) -> Result<FetchResponse, HostError> {
        block_on(run(
            &loopback(url, address),
            Arc::new(LoopbackResolver),
            Arc::clone(lease),
            deadline,
        ))
    }

    #[test]
    fn loopback_resolver_still_applies_the_address_policy() {
        // Loopback is the only exception. Private and link-local addresses are still refused,
        // and no connection is attempted.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let error = block_on(run(
            &loopback("https://10.0.0.1/", address),
            Arc::new(LoopbackResolver),
            Arc::new(Lease::new(0)),
            in_two_seconds(),
        ))
        .unwrap_err();
        assert_eq!(error.code, HostErrorCode::PermissionDenied);
        assert!(listener
            .accept()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock));
    }

    fn in_two_seconds() -> Instant {
        Instant::now() + Duration::from_secs(2)
    }

    #[test]
    fn does_not_follow_redirects_and_keeps_only_allowlisted_headers() {
        let body = b"hello";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nSet-Cookie: session=1\r\nX-Secret: nope\r\nETag: \"1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let mut bytes = response.into_bytes();
        bytes.extend_from_slice(body);
        let redirect = b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let (address, server) = serve(vec![(redirect, None), (bytes, None)]);
        let lease = Arc::new(Lease::new(0));
        let first =
            run_loopback("http://127.0.0.1:8080/", address, &lease, in_two_seconds()).unwrap();
        assert_eq!(first.status, 302);
        let second =
            run_loopback("http://127.0.0.1:8080/", address, &lease, in_two_seconds()).unwrap();
        assert_eq!(second.status, 200);
        assert_eq!(second.body_text, "hello");
        assert_eq!(
            second.headers.get("content-type").map(String::as_str),
            Some("text/plain")
        );
        assert_eq!(
            second.headers.get("etag").map(String::as_str),
            Some("\"1\"")
        );
        assert!(!second.headers.contains_key("set-cookie"));
        assert!(!second.headers.contains_key("x-secret"));
        server.join().unwrap();
    }

    #[test]
    fn oversize_response_is_refused() {
        let body = vec![b'a'; MAX_RESPONSE_BYTES + 1];
        let mut bytes = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(&body);
        let (address, server) = serve(vec![(bytes, None)]);
        let error = run_loopback(
            "http://127.0.0.1:8080/",
            address,
            &Arc::new(Lease::new(0)),
            in_two_seconds(),
        )
        .unwrap_err();
        assert_eq!(error.code, HostErrorCode::LimitExceeded);
        server.join().unwrap();
    }

    #[test]
    fn utf8_expansion_is_capped_after_conversion() {
        // 400 KiB of invalid UTF-8 is under the raw cap but becomes 1.2 MiB of replacement text.
        let body = vec![0xFF_u8; 400 * 1024];
        let mut bytes = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(&body);
        let (address, server) = serve(vec![(bytes, None)]);
        let error = run_loopback(
            "http://127.0.0.1:8080/",
            address,
            &Arc::new(Lease::new(0)),
            in_two_seconds(),
        )
        .unwrap_err();
        assert_eq!(error.code, HostErrorCode::LimitExceeded);
        server.join().unwrap();
    }

    #[test]
    fn slow_response_is_stopped_at_the_deadline() {
        let bytes = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let (address, server) = serve(vec![(bytes, Some(Duration::from_millis(1500)))]);
        let started = Instant::now();
        let error = run_loopback(
            "http://127.0.0.1:8080/",
            address,
            &Arc::new(Lease::new(0)),
            Instant::now() + Duration::from_millis(300),
        )
        .unwrap_err();
        assert_eq!(error.code, HostErrorCode::Unavailable);
        assert!(started.elapsed() < Duration::from_millis(1200));
        let _ = server.join();
    }

    #[test]
    fn invalidation_while_the_response_is_read_stops_the_exchange() {
        let (headed_tx, headed_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = [0_u8; 1024];
            let _ = stream.read(&mut head);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc",
            );
            let _ = headed_tx.send(());
            let _ = release_rx.recv();
        });
        let lease = Arc::new(Lease::new(0));
        let runner = {
            let lease = Arc::clone(&lease);
            thread::spawn(move || {
                run_loopback("http://127.0.0.1:8080/", address, &lease, in_two_seconds())
            })
        };
        headed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        lease.cancel();
        let error = runner.join().unwrap().unwrap_err();
        assert_eq!(error.code, HostErrorCode::Stale);
        release_tx.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn invalidation_after_the_lookup_means_no_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let lease = Arc::new(Lease::new(0));
        let cancel = Arc::clone(&lease);
        let resolver = Arc::new(FnResolver(move |_url: Url| -> Resolution {
            cancel.cancel();
            Box::pin(async move { Ok(vec![address]) })
        }));
        let error = block_on(run(
            &loopback("http://127.0.0.1:8080/", address),
            resolver,
            lease,
            in_two_seconds(),
        ))
        .unwrap_err();
        assert_eq!(error.code, HostErrorCode::Stale);
        assert!(listener
            .accept()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock));
    }
}
