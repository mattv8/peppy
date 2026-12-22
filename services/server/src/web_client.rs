use std::{path::PathBuf, sync::Arc};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, header},
    response::IntoResponse,
    routing::any,
};
use serde_json::json;
use tokio_util::io::ReaderStream;
use tower::ServiceExt;
use url::Url;

const MAX_ASSET_BYTES: u64 = 32 * 1024 * 1024;
const SECURITY_POLICY: &str = "default-src 'self'; base-uri 'none'; frame-ancestors 'none'; object-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; worker-src 'self'; connect-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self'; manifest-src 'self'";
const RESERVED_PATHS: [&str; 3] = ["/hosted", "/account", "/signin"];

#[cfg(test)]
mod diagnostics_tests {
    use super::*;

    #[test]
    fn diagnostics_grant_is_forwarded_on_app_host() {
        assert!(is_app_enrollment_path(
            peppy_hosted_api::diagnostics::GRANT_ROUTE
        ));
    }

    #[test]
    fn owner_promotion_is_forwarded_on_app_host() {
        assert!(is_app_enrollment_path(
            peppy_hosted_api::enrollment::routes::ENROLLMENT_PROMOTE_OWNER
        ));
    }

    #[tokio::test]
    async fn owner_promotion_preserves_credentials_on_app_host() {
        let config = WebClientConfig::new(
            "app.example.com".into(),
            std::env::temp_dir(),
            Url::parse("https://api.example.com").unwrap(),
        )
        .unwrap();
        let inner = Router::new().route(
            peppy_hosted_api::enrollment::routes::ENROLLMENT_PROMOTE_OWNER,
            axum::routing::post(|headers: axum::http::HeaderMap| async move {
                assert_eq!(headers[header::AUTHORIZATION], "Bearer device-token");
                assert_eq!(headers[header::COOKIE], "session=account");
                StatusCode::NO_CONTENT
            }),
        );
        let response = wrap(inner, config)
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(peppy_hosted_api::enrollment::routes::ENROLLMENT_PROMOTE_OWNER)
                    .header(header::HOST, "app.example.com")
                    .header(header::AUTHORIZATION, "Bearer device-token")
                    .header(header::COOKIE, "session=account")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn diagnostics_grant_reaches_api_router_on_app_host() {
        let config = WebClientConfig::new(
            "app.example.com".into(),
            std::env::temp_dir(),
            Url::parse("https://api.example.com").unwrap(),
        )
        .unwrap();
        let inner = Router::new().route(
            peppy_hosted_api::diagnostics::GRANT_ROUTE,
            axum::routing::post(|| async { StatusCode::NO_CONTENT }),
        );
        let response = wrap(inner, config)
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(peppy_hosted_api::diagnostics::GRANT_ROUTE)
                    .header(header::HOST, "app.example.com")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn diagnostics_grant_subpath_and_root_mode_are_not_forwarded() {
        let origin = Url::parse("https://api.example.com").unwrap();
        let dedicated = WebClientConfig::new(
            "app.example.com".into(),
            std::env::temp_dir(),
            origin.clone(),
        )
        .unwrap();
        let root = WebClientConfig::for_all_hosts(std::env::temp_dir(), origin).unwrap();
        for (config, path) in [
            (dedicated, "/hosted/v1/diagnostics/grant/extra"),
            (root, peppy_hosted_api::diagnostics::GRANT_ROUTE),
        ] {
            let inner = Router::new().fallback(|| async { StatusCode::NO_CONTENT });
            let response = wrap(inner, config)
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri(path)
                        .header(header::HOST, "app.example.com")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }

    #[test]
    fn diagnostics_ingest_rejects_invalid_host_labels_and_delimiters() {
        let config = WebClientConfig::new(
            "app.example.com".into(),
            std::env::temp_dir(),
            Url::parse("https://api.example.com").unwrap(),
        )
        .unwrap();
        for host in [
            "a;b.example",
            "a%3Bb.example",
            "a,b.example",
            "a%2Cb.example",
            "a b.example",
            "a%20b.example",
            ".example.com",
            "a..example",
            "-a.example",
            "a-.example",
        ] {
            let input = format!("https://{host}");
            let rejected = Url::parse(&input)
                .map(|url| {
                    config
                        .clone()
                        .with_diagnostics_ingest_url(Some(url))
                        .is_err()
                })
                .unwrap_or(true);
            assert!(rejected, "accepted {input}");
        }
        for input in ["https://diagnostics.example.com", "https://8.8.8.8"] {
            assert!(
                config
                    .clone()
                    .with_diagnostics_ingest_url(Some(Url::parse(input).unwrap()))
                    .is_ok()
            );
        }
        for input in ["https://[2001:db8::1]/", "https://[2001:4860:4860::8888]"] {
            assert!(
                config
                    .clone()
                    .with_diagnostics_ingest_url(Some(Url::parse(input).unwrap()))
                    .is_err(),
                "accepted {input}"
            );
        }
        for host in [
            format!("{}.example", "a".repeat(64)),
            format!(
                "{}.{}.{}.{}",
                "a".repeat(63),
                "b".repeat(63),
                "c".repeat(63),
                "d".repeat(63)
            ),
        ] {
            assert!(
                config
                    .clone()
                    .with_diagnostics_ingest_url(Some(
                        Url::parse(&format!("https://{host}")).unwrap()
                    ))
                    .is_err()
            );
        }
    }

    #[test]
    fn diagnostics_ingest_rejects_control_characters_and_encoded_controls() {
        let config = WebClientConfig::new(
            "app.example.com".into(),
            std::env::temp_dir(),
            Url::parse("https://api.example.com").unwrap(),
        )
        .unwrap();
        for input in [
            "https://diagnostics.example.com/%0a",
            "https://diagnostics.example.com/%0D",
            "https://diagnostics.example.com/%09",
            "https://diagnostics.example.com/\u{7f}",
        ] {
            let url = Url::parse(input).unwrap();
            assert!(
                config
                    .clone()
                    .with_diagnostics_ingest_url(Some(url))
                    .is_err(),
                "accepted {input}"
            );
        }
        assert!(
            config
                .with_diagnostics_ingest_url(Some(
                    Url::parse("https://diagnostics.example.com/path").unwrap()
                ))
                .is_ok()
        );
    }

    #[tokio::test]
    async fn diagnostics_config_and_security_policy() {
        let config = WebClientConfig::new(
            "app.example.com".into(),
            std::env::temp_dir(),
            Url::parse("https://api.example.com").unwrap(),
        )
        .unwrap();
        let response = configuration_response(&config, false);
        assert_eq!(
            response.headers()[header::CONTENT_SECURITY_POLICY],
            SECURITY_POLICY
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(body.get("diagnosticsIngestUrl").is_none());
        for invalid in [
            "http://diagnostics.example.com",
            "https://user@diagnostics.example.com",
            "https://diagnostics.example.com/?query",
            "https://diagnostics.example.com/#fragment",
        ] {
            assert!(
                config
                    .clone()
                    .with_diagnostics_ingest_url(Some(Url::parse(invalid).unwrap()))
                    .is_err()
            );
        }
        let config = config
            .with_diagnostics_ingest_url(Some(
                Url::parse("https://diagnostics.example.com/path").unwrap(),
            ))
            .unwrap();
        let response = configuration_response(&config, false);
        assert_eq!(
            response.headers()[header::CONTENT_SECURITY_POLICY],
            SECURITY_POLICY.replace(
                "connect-src 'self'",
                "connect-src 'self' https://diagnostics.example.com"
            )
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body["diagnosticsIngestUrl"],
            "https://diagnostics.example.com/path"
        );
    }

    #[test]
    fn encoded_and_literal_controls_are_rejected() {
        let config = WebClientConfig::new(
            "app.example.com".into(),
            std::env::temp_dir(),
            Url::parse("https://api.example.com").unwrap(),
        )
        .unwrap();
        for invalid in [
            "https://diagnostics.example.com/%0a",
            "https://diagnostics.example.com/%7F",
            "https://diagnostics.example.com/%C2%9F",
            "https://diagnostics.example.com/%c2%80",
            "https://diagnostics.example.com/%FF",
            "https://diagnostics.example.com/\x7f",
            "https://diagnostics.example.com/\u{009f}",
            "https://diagnostics.example.com/%",
            "https://diagnostics.example.com/%2",
            "https://diagnostics.example.com/%GG",
        ] {
            let url = Url::parse(invalid).unwrap();
            assert!(
                config
                    .clone()
                    .with_diagnostics_ingest_url(Some(url.clone()))
                    .is_err(),
                "diagnostics ingest URL accepted {invalid}"
            );
            assert!(
                config.clone().with_account_url(url).is_err(),
                "account URL accepted {invalid}"
            );
        }

        assert!(contains_percent_encoded_control(
            "https://diagnostics.example.com/\u{009f}"
        ));
        assert!(contains_percent_encoded_control(
            "https://diagnostics.example.com/%2"
        ));
        let literal = "https://diagnostics.example.com/\u{009f}";
        assert!(contains_percent_encoded_control(literal));
        let parsed = Url::parse(literal).unwrap();
        assert!(config.with_diagnostics_ingest_url(Some(parsed)).is_err());
    }
}

#[derive(Clone, Debug)]
pub struct WebClientConfig {
    pub host: String,
    pub asset_dir: PathBuf,
    pub api_origin: Url,
    pub account_url: Option<Url>,
    diagnostics_ingest_url: Option<Url>,
    all_hosts: bool,
}

impl WebClientConfig {
    pub fn new(host: String, asset_dir: PathBuf, api_url: Url) -> Result<Self, String> {
        let host = normalize_configured_host(&host)?;
        Self::configured(host, asset_dir, api_url, false)
    }

    /// Creates a web-client configuration that serves every request host.
    /// `host` remains the canonical API host for account-navigation checks.
    pub fn for_all_hosts(asset_dir: PathBuf, api_url: Url) -> Result<Self, String> {
        let api_origin = canonical_origin(api_url)?;
        let host = canonical_api_host(&api_origin);
        Self::configured(host, asset_dir, api_origin, true)
    }

    pub fn serves_all_hosts(&self) -> bool {
        self.all_hosts
    }

    /// The HTTPS origin browsers load the app from and may open ticketed live sockets from.
    pub fn browser_origin(&self) -> Option<url::Origin> {
        let url = if self.all_hosts {
            self.api_origin.clone()
        } else {
            Url::parse(&format!("https://{}", self.host)).ok()?
        };
        (url.scheme() == "https").then(|| url.origin())
    }

    fn configured(
        host: String,
        asset_dir: PathBuf,
        api_url: Url,
        all_hosts: bool,
    ) -> Result<Self, String> {
        let asset_dir = std::fs::canonicalize(asset_dir)
            .map_err(|error| format!("PEPPY_WEB_CLIENT_DIR cannot be resolved: {error}"))?;
        if !asset_dir.is_dir() {
            return Err("PEPPY_WEB_CLIENT_DIR must be a directory".into());
        }
        let api_origin = canonical_origin(api_url)?;
        Ok(Self {
            host,
            asset_dir,
            api_origin,
            account_url: None,
            diagnostics_ingest_url: None,
            all_hosts,
        })
    }

    pub fn with_account_url(mut self, account_url: Url) -> Result<Self, String> {
        let Some(account_host) = account_url.host_str() else {
            return Err("PEPPY_WEB_CLIENT_ACCOUNT_URL must use an HTTPS hostname".into());
        };
        if account_url.scheme() != "https"
            || !matches!(account_url.host(), Some(url::Host::Domain(_)))
            || !account_url.username().is_empty()
            || account_url.password().is_some()
            || account_url.query().is_some()
            || account_url.fragment().is_some()
            || account_url.as_str().chars().any(char::is_control)
            || contains_percent_encoded_control(account_url.as_str())
        {
            return Err("PEPPY_WEB_CLIENT_ACCOUNT_URL must be an HTTPS URL without credentials, query, fragment, or control characters".into());
        }
        let account_host = normalize_configured_host(account_host).map_err(|_| {
            "PEPPY_WEB_CLIENT_ACCOUNT_URL must use an HTTPS DNS hostname".to_owned()
        })?;
        let (configured_host, configured_host_name) = if self.serves_all_hosts() {
            (canonical_api_host(&self.api_origin), "PUBLIC_API_URL")
        } else {
            (self.host.clone(), "PEPPY_WEB_CLIENT_HOST")
        };
        if account_host == configured_host {
            return Err(format!(
                "PEPPY_WEB_CLIENT_ACCOUNT_URL host must differ from {configured_host_name}"
            ));
        }
        self.account_url = Some(account_url);
        Ok(self)
    }

    /// Validates and sets the diagnostics ingest origin. External platform callers use this
    /// builder method, so it stays public.
    pub fn with_diagnostics_ingest_url(mut self, url: Option<Url>) -> Result<Self, String> {
        if let Some(url) = &url
            && (url.scheme() != "https"
                || !valid_diagnostics_host(url.host())
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || url.as_str().chars().any(char::is_control)
                || contains_percent_encoded_control(url.as_str()))
        {
            return Err(
                "must be an HTTPS URL with a DNS or IPv4 host and without credentials, query, fragment, or control characters"
                    .into(),
            );
        }
        self.diagnostics_ingest_url = url;
        Ok(self)
    }

    pub(crate) fn diagnostics_ingest_url(&self) -> Option<&Url> {
        self.diagnostics_ingest_url.as_ref()
    }
}

/// CSP3 `host-source` does not admit bracketed IPv6 literals, so only IPv4 and DNS names may be
/// used as diagnostics ingest origins.
fn valid_diagnostics_host(host: Option<url::Host<&str>>) -> bool {
    match host {
        Some(url::Host::Ipv4(_)) => true,
        Some(url::Host::Ipv6(_)) | None => false,
        Some(url::Host::Domain(domain)) => {
            !domain.is_empty()
                && domain.len() <= 253
                && domain.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                })
        }
    }
}

fn canonical_api_host(api_origin: &Url) -> String {
    api_origin
        .host_str()
        .expect("canonical web client API origin has a host")
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Reports whether percent-decoding `value` yields a control character, or cannot be decoded
/// as UTF-8. Malformed percent sequences are treated as unsafe.
fn contains_percent_encoded_control(value: &str) -> bool {
    let mut decoded = Vec::with_capacity(value.len());
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let (Some(high), Some(low)) = (
            bytes.next().and_then(hex_digit_value),
            bytes.next().and_then(hex_digit_value),
        ) else {
            return true;
        };
        let byte = high << 4 | low;
        if byte.is_ascii_control() {
            return true;
        }
        decoded.push(byte);
    }
    match std::str::from_utf8(&decoded) {
        Ok(text) => text.chars().any(char::is_control),
        Err(_) => true,
    }
}

fn hex_digit_value(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|digit| digit as u8)
}

#[derive(Clone)]
struct WebClientRouter {
    inner: Router,
    config: WebClientConfig,
}

/// Dispatches requests for the dedicated browser host, or every host in
/// explicit root mode, without changing the API path dispatcher.
pub fn wrap(router: Router, config: WebClientConfig) -> Router {
    Router::new()
        .fallback(any(dispatch))
        .with_state(Arc::new(WebClientRouter {
            inner: router,
            config,
        }))
}

async fn dispatch(
    State(state): State<Arc<WebClientRouter>>,
    request: Request<Body>,
) -> Response<Body> {
    let app_host = if state.config.serves_all_hosts() {
        false
    } else {
        match request_host_target(request.headers(), &state.config.host) {
            HostTarget::App => true,
            HostTarget::AppLikeMalformed => return StatusCode::NOT_FOUND.into_response(),
            HostTarget::Other => {
                return state
                    .inner
                    .clone()
                    .oneshot(request)
                    .await
                    .unwrap_or_else(|never| match never {});
            }
        }
    };

    let path = request.uri().path();
    if is_api_path(path) || (app_host && is_app_enrollment_path(path)) {
        return state
            .inner
            .clone()
            .oneshot(request)
            .await
            .unwrap_or_else(|never| match never {});
    }
    if RESERVED_PATHS
        .iter()
        .any(|reserved| path == *reserved || path.starts_with(&format!("{reserved}/")))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if path == "/web/config.json" {
        return configuration_response(&state.config, request.method() == Method::HEAD);
    }
    if path == "/" || (is_safe_navigation_path(path) && !is_static_namespace(path)) {
        let mut response = serve_asset(
            &state.config,
            "index.html",
            request.method() == Method::HEAD,
            request.headers(),
        )
        .await;
        if app_host {
            // The app shell may carry an enrollment code in its URL; keep it out of Referer.
            response.headers_mut().insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
        }
        return response;
    }
    serve_asset(
        &state.config,
        path.strip_prefix('/').unwrap_or(path),
        request.method() == Method::HEAD,
        request.headers(),
    )
    .await
}

fn is_api_path(path: &str) -> bool {
    // Keep this coupled to the top-level API routes assembled in `lib.rs`.
    matches!(path, "/healthz" | "/readyz" | "/__release")
        || path == "/v1"
        || path.starts_with("/v1/")
        || path == "/file"
        || path.starts_with("/file/")
        || path == "/mcp"
        || path == "/.well-known/oauth-protected-resource"
        || path == "/.well-known/oauth-authorization-server"
        || path == "/oauth/register"
        || path == "/oauth/authorize"
        || path == "/oauth/token"
        || path == "/oauth/revoke"
}

/// Exact app-host paths forwarded to the API router. Each is matched by path
/// only; the query is ignored and no prefix or sub-path is forwarded.
const APP_ENROLLMENT_PATHS: [&str; 8] = [
    peppy_hosted_api::enrollment::routes::ENROLLMENT_PROMOTE_OWNER,
    peppy_hosted_api::diagnostics::GRANT_ROUTE,
    "/hosted/v1/enrollment/config",
    "/hosted/v1/web/app-session",
    "/hosted/v1/web/app-session/renew",
    "/hosted/v1/web/app-account",
    "/hosted/v1/web/provisioning",
    "/hosted/v1/web/provisioning/complete",
];

fn is_app_enrollment_path(path: &str) -> bool {
    APP_ENROLLMENT_PATHS.contains(&path)
}

enum HostTarget {
    App,
    AppLikeMalformed,
    Other,
}

fn request_host_target(headers: &HeaderMap, configured_host: &str) -> HostTarget {
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return HostTarget::Other;
    };
    if has_invalid_app_port(host, configured_host) {
        return HostTarget::AppLikeMalformed;
    }
    let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
        return if is_app_like_host(host, configured_host) {
            HostTarget::AppLikeMalformed
        } else {
            HostTarget::Other
        };
    };
    if authority
        .port()
        .is_some_and(|port| port.as_str().parse::<u16>().is_err())
    {
        return HostTarget::AppLikeMalformed;
    }
    match normalize_request_host(authority.host()) {
        Some(host) if host == configured_host => HostTarget::App,
        _ => HostTarget::Other,
    }
}

fn normalize_configured_host(host: &str) -> Result<String, String> {
    let host = host.trim().trim_end_matches('.');
    if host.is_empty()
        || host.contains(':')
        || host.contains('/')
        || host.contains('@')
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    {
        return Err("PEPPY_WEB_CLIENT_HOST must be a DNS hostname without a port".into());
    }
    Ok(host.to_ascii_lowercase())
}

fn normalize_request_host(host: &str) -> Option<String> {
    if host.starts_with('.') || host.ends_with("..") {
        return None;
    }
    normalize_configured_host(host).ok()
}

fn is_app_like_host(host: &str, configured_host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    host == configured_host || host.starts_with(&format!("{configured_host}:"))
}

fn has_invalid_app_port(host: &str, configured_host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    host.strip_prefix(&format!("{configured_host}:"))
        .is_some_and(|port| port.parse::<u16>().is_err())
}

fn canonical_origin(mut api_url: Url) -> Result<Url, String> {
    if !matches!(api_url.scheme(), "http" | "https")
        || api_url.host_str().is_none()
        || !api_url.username().is_empty()
        || api_url.password().is_some()
    {
        return Err("PUBLIC_API_URL must be an HTTP(S) origin for the web client".into());
    }
    api_url.set_path("");
    api_url.set_query(None);
    api_url.set_fragment(None);
    Url::parse(&api_url.origin().ascii_serialization())
        .map_err(|_| "PUBLIC_API_URL must have a serializable origin".into())
}

fn is_safe_navigation_path(path: &str) -> bool {
    let trimmed = path.trim_matches('/');
    !trimmed.is_empty()
        && !trimmed.contains('.')
        && !trimmed.contains('\\')
        && !trimmed.contains("%2f")
        && !trimmed.contains("%2F")
        && !trimmed.contains("%5c")
        && !trimmed.contains("%5C")
        && !contains_encoded_traversal(trimmed)
}

fn is_static_namespace(path: &str) -> bool {
    matches!(path, "/assets" | "/core" | "/web")
        || path.starts_with("/assets/")
        || path.starts_with("/core/")
        || path.starts_with("/web/")
}

async fn serve_asset(
    config: &WebClientConfig,
    path: &str,
    head_only: bool,
    headers: &HeaderMap,
) -> Response<Body> {
    let Some(path) = safe_asset_path(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if path.ends_with(".br") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let eligible_for_brotli = is_brotli_asset(path);
    let candidate = config.asset_dir.join(path);
    let Ok(metadata) = tokio::fs::metadata(&candidate).await else {
        return asset_not_found(eligible_for_brotli);
    };
    if !metadata.is_file() || metadata.len() > MAX_ASSET_BYTES {
        return asset_not_found(eligible_for_brotli);
    }
    let Ok(canonical) = tokio::fs::canonicalize(&candidate).await else {
        return asset_not_found(eligible_for_brotli);
    };
    if !canonical.starts_with(&config.asset_dir) {
        return asset_not_found(eligible_for_brotli);
    }
    let brotli_sibling = if eligible_for_brotli && accepts_brotli(headers) {
        brotli_sibling(config, &canonical).await
    } else {
        None
    };
    let compressed = brotli_sibling.is_some();
    let file_path = brotli_sibling.unwrap_or(canonical);
    let body = if head_only {
        Body::empty()
    } else {
        let Ok(file) = tokio::fs::File::open(file_path).await else {
            return asset_not_found(eligible_for_brotli);
        };
        Body::from_stream(ReaderStream::new(file))
    };
    let mut response = Response::new(body);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(path)),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control(path)),
    );
    if eligible_for_brotli {
        response
            .headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if compressed {
        response
            .headers_mut()
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
    }
    add_security_headers(response.headers_mut(), config);
    response
}

async fn brotli_sibling(
    config: &WebClientConfig,
    canonical: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let mut sibling = canonical.to_path_buf();
    sibling.as_mut_os_string().push(".br");
    let metadata = tokio::fs::metadata(&sibling).await.ok()?;
    if !metadata.is_file() || metadata.len() > MAX_ASSET_BYTES {
        return None;
    }
    let canonical_sibling = tokio::fs::canonicalize(sibling).await.ok()?;
    canonical_sibling
        .starts_with(&config.asset_dir)
        .then_some(canonical_sibling)
}

fn is_brotli_asset(path: &str) -> bool {
    matches!(path.rsplit('.').next(), Some("wasm" | "js" | "css"))
}

fn accepts_brotli(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|encoding| {
            let mut parts = encoding.split(';');
            let Some(name) = parts.next() else {
                return false;
            };
            if !name.trim().eq_ignore_ascii_case("br") {
                return false;
            }
            parts.all(|parameter| {
                let Some((name, value)) = parameter.trim().split_once('=') else {
                    return true;
                };
                !name.trim().eq_ignore_ascii_case("q")
                    || value
                        .trim()
                        .parse::<f32>()
                        .is_ok_and(|q| q > 0.0 && q <= 1.0)
            })
        })
}

fn asset_not_found(vary: bool) -> Response<Body> {
    let mut response = StatusCode::NOT_FOUND.into_response();
    if vary {
        response
            .headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    response
}

fn safe_asset_path(path: &str) -> Option<&str> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
        || contains_encoded_separator(path)
    {
        return None;
    }
    Some(path)
}

fn contains_encoded_separator(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.contains("%2f") || path.contains("%5c")
}

fn contains_encoded_traversal(path: &str) -> bool {
    path.to_ascii_lowercase().contains("%2e")
}

fn configuration_response(config: &WebClientConfig, head_only: bool) -> Response<Body> {
    let body = if head_only {
        Body::empty()
    } else {
        let mut body = json!({
                "version": 1,
                "apiOrigin": config.api_origin.as_str(),
        });
        if let Some(account_url) = &config.account_url {
            body["accountUrl"] = json!(account_url.as_str());
        }
        if let Some(url) = config.diagnostics_ingest_url() {
            body["diagnosticsIngestUrl"] = json!(url.as_str());
        }
        Body::from(serde_json::to_vec(&body).expect("web client configuration is serializable"))
    };
    let mut response = Response::new(body);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    add_security_headers(response.headers_mut(), config);
    response
}

fn add_security_headers(headers: &mut HeaderMap, config: &WebClientConfig) {
    let policy = match config.diagnostics_ingest_url() {
        Some(url) => HeaderValue::from_str(&SECURITY_POLICY.replace(
            "connect-src 'self'",
            &format!("connect-src 'self' {}", url.origin().ascii_serialization()),
        ))
        .expect("validated diagnostics origin is a valid header"),
        None => HeaderValue::from_static(SECURITY_POLICY),
    };
    headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
}

fn cache_control(path: &str) -> &'static str {
    if matches!(path, "index.html" | "worker.js" | "service-worker.js") || path.starts_with("core/")
    {
        "no-store"
    } else if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    }
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "webmanifest" => "application/json; charset=utf-8",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "ogg" => "audio/ogg",
        _ => "application/octet-stream",
    }
}
