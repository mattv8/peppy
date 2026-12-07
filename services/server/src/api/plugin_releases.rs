use std::{
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use futures_util::StreamExt;
use peppy_egress_policy::{CheckedDestination, UrlError, resolve_and_pin};
use peppy_hosted_api::plugin_releases::{
    ASSET_PATH, Asset, AssetRequest, REQUEST_LIMIT, RESOLVE_PATH, ResolveRequest, ResolveResponse,
};
use serde::Deserialize;
use tokio::sync::Semaphore;
use url::Url;

use super::{
    ApiError, ApiResult, ApiState, Operation, Principal, admission, authenticated_without_presence,
};
use crate::serving::ReleaseAssetConnection;

const ZIP_LIMIT: usize = 32 * 1024 * 1024;
const SIGNATURE_LIMIT: usize = 16 * 1024;
const PUBLISHER_KEY_LIMIT: usize = 4 * 1024;
const RELEASES_PAGE_LIMIT: usize = 4 * 1024 * 1024;
const RELEASES_PER_PAGE: usize = 30;
const RELEASE_SCAN_PAGES: u32 = 5;
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REDIRECTS: usize = 3;
const WARNING_INTERVAL: Duration = Duration::from_secs(60);
const RAW_CONTENT_ACCEPT: &str = "application/vnd.github.raw+json";
const RELEASES_ACCEPT: &str = "application/vnd.github+json";
static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
static ADMISSIONS: OnceLock<Mutex<admission::LocalAdmissions>> = OnceLock::new();
static LAST_WARNING: Mutex<Option<Instant>> = Mutex::new(None);

/// Bounds and request shape for one upstream fetch.
#[derive(Clone, Copy)]
struct FetchPolicy {
    limit: usize,
    max_redirects: usize,
    accept: Option<&'static str>,
    /// Listing pages whose `Link` metadata decides whether the scan continues.
    paginated: bool,
}

/// Release assets follow GitHub's download redirects to its asset host.
const ZIP_FETCH: FetchPolicy = FetchPolicy {
    limit: ZIP_LIMIT,
    max_redirects: MAX_REDIRECTS,
    accept: None,
    paginated: false,
};
const SIGNATURE_FETCH: FetchPolicy = FetchPolicy {
    limit: SIGNATURE_LIMIT,
    max_redirects: MAX_REDIRECTS,
    accept: None,
    paginated: false,
};
/// The publisher key comes straight from the pinned contents API and is never redirected.
const PUBLISHER_KEY_FETCH: FetchPolicy = FetchPolicy {
    limit: PUBLISHER_KEY_LIMIT,
    max_redirects: 0,
    accept: Some(RAW_CONTENT_ACCEPT),
    paginated: false,
};
/// Release listings are never redirected; pages are fetched with locally numbered URLs.
const RELEASES_FETCH: FetchPolicy = FetchPolicy {
    limit: RELEASES_PAGE_LIMIT,
    max_redirects: 0,
    accept: Some(RELEASES_ACCEPT),
    paginated: true,
};

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(ASSET_PATH, post(asset))
        .route(RESOLVE_PATH, post(resolve))
        .layer(DefaultBodyLimit::max(REQUEST_LIMIT))
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<ReleaseAsset>,
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
}

async fn asset(
    State(state): State<ApiState>,
    connection: Option<Extension<ReleaseAssetConnection>>,
    #[cfg(test)] upstream: Option<Extension<TestUpstream>>,
    headers: HeaderMap,
    Json(request): Json<AssetRequest>,
) -> ApiResult<Response> {
    let principal = authenticated_without_presence(&state, &headers, Operation::Read).await?;
    let url = asset_url(&request)?;
    admit_release(connection, &principal)?;
    let deny_hosts = deny_hosts(&state);
    let (policy, content_type) = match request.asset {
        Asset::Zip => (ZIP_FETCH, "application/zip"),
        Asset::Signature => (SIGNATURE_FETCH, "application/octet-stream"),
        Asset::PublisherKey => (PUBLISHER_KEY_FETCH, "application/x-pem-file"),
    };
    let transfer = async {
        #[cfg(test)]
        if let Some(Extension(upstream)) = upstream {
            return fetch(upstream.0, &deny_hosts, policy, resolve_loopback).await;
        }
        fetch(url, &deny_hosts, policy, resolve_and_pin).await
    };
    let bytes = tokio::time::timeout(FETCH_TIMEOUT, transfer)
        .await
        .map_err(|_| upstream_error("deadline"))??;
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, "attachment"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response())
}

async fn resolve(
    State(state): State<ApiState>,
    connection: Option<Extension<ReleaseAssetConnection>>,
    #[cfg(test)] upstream: Option<Extension<TestUpstream>>,
    headers: HeaderMap,
    Json(request): Json<ResolveRequest>,
) -> ApiResult<Json<ResolveResponse>> {
    let principal = authenticated_without_presence(&state, &headers, Operation::Read).await?;
    if !valid_coordinates(&request.owner, &request.repo, &request.package) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid_plugin_coordinates",
        ));
    }
    admit_release(connection, &principal)?;
    let deny_hosts = deny_hosts(&state);
    let releases = releases_url(&request);
    let transfer = async {
        #[cfg(test)]
        if let Some(Extension(upstream)) = upstream {
            return discover(upstream.0, &deny_hosts, &request.package, resolve_loopback).await;
        }
        discover(releases, &deny_hosts, &request.package, resolve_and_pin).await
    };
    let version = tokio::time::timeout(RESOLVE_TIMEOUT, transfer)
        .await
        .map_err(|_| upstream_error("deadline"))??;
    Ok(Json(ResolveResponse { version }))
}

/// Checks the device/vault read admission and holds a global download slot for the connection.
fn admit_release(
    connection: Option<Extension<ReleaseAssetConnection>>,
    principal: &Principal,
) -> ApiResult<()> {
    let connection = connection.ok_or(ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "plugin_release_unavailable",
    ))?;
    let key =
        admission::authority_source_digest(b"plugin-release", principal.vault.as_bytes(), None);
    admit(key)?;
    let permit = SLOTS
        .get_or_init(|| Arc::new(Semaphore::new(4)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "plugin_release_busy"))?;
    if !connection.hold(permit) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "plugin_release_busy",
        ));
    }
    Ok(())
}

fn deny_hosts(state: &ApiState) -> Vec<String> {
    state
        .instance_origin
        .as_ref()
        .and_then(Url::host_str)
        .map(str::to_owned)
        .into_iter()
        .collect()
}

fn admit(key: [u8; 32]) -> ApiResult<()> {
    let mut admissions = ADMISSIONS
        .get_or_init(|| Mutex::new(admission::LocalAdmissions::new()))
        .lock()
        .map_err(|_| {
            ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "plugin_release_unavailable",
            )
        })?;
    if !admissions.admit(key) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "plugin_release_limited",
        ));
    }
    Ok(())
}

fn releases_url(request: &ResolveRequest) -> Url {
    let ResolveRequest { owner, repo, .. } = request;
    Url::parse(&format!(
        "https://api.github.com/repos/{owner}/{repo}/releases"
    ))
    .expect("validated release coordinates")
}

fn valid_coordinates(owner: &str, repo: &str, package: &str) -> bool {
    valid_repository_part(owner) && valid_repository_part(repo) && valid_package(package)
}

/// Lists releases with locally numbered page URLs. The `Link` header is read only for its
/// `rel="next"` relation; its URL is never resolved, fetched or otherwise honored.
async fn discover(
    releases: Url,
    deny_hosts: &[String],
    package: &str,
    resolver: impl AsyncFn(&Url, &[String]) -> Result<CheckedDestination, UrlError> + Copy,
) -> ApiResult<String> {
    let mut listed = Vec::new();
    for page in 1..=RELEASE_SCAN_PAGES {
        let mut url = releases.clone();
        url.query_pairs_mut()
            .clear()
            .append_pair("per_page", &RELEASES_PER_PAGE.to_string())
            .append_pair("page", &page.to_string());
        let fetched = fetch_page(url, deny_hosts, RELEASES_FETCH, resolver).await?;
        let batch: Vec<Release> =
            serde_json::from_slice(&fetched.body).map_err(|_| upstream_error("body"))?;
        if batch.len() > RELEASES_PER_PAGE {
            return Err(upstream_error("page_size"));
        }
        listed.extend(batch);
        if !fetched.advertises_next {
            return select_latest(package, &listed);
        }
    }
    // Page five still advertises a next page, so a newer release could lie beyond the limit.
    Err(upstream_error("scan_incomplete"))
}

/// Combined `Link` bytes accepted for one listing page; larger metadata is malformed.
const LINK_LIMIT: usize = 8 * 1024;

/// Reads the `rel="next"` relation from a listing page's `Link` fields (RFC 8288). The target
/// URL is parsed only for its shape and never used. Returns `None` for unreadable, malformed,
/// oversized or ambiguous metadata, so an unfinished scan is never taken for the last page.
fn next_relation(headers: &HeaderMap) -> Option<bool> {
    let mut total = 0;
    let mut next = 0;
    for value in headers.get_all(header::LINK) {
        total += value.as_bytes().len();
        if total > LINK_LIMIT {
            return None;
        }
        next += count_next_relations(value.to_str().ok()?)?;
    }
    match next {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn count_next_relations(field: &str) -> Option<usize> {
    let mut cursor = LinkCursor::new(field);
    let mut next = 0;
    loop {
        cursor.skip_whitespace();
        match cursor.peek() {
            None => return Some(next),
            Some(b',') => cursor.advance(1),
            Some(b'<') => {
                cursor.advance(1);
                next += link_value_next(&mut cursor)?;
            }
            Some(_) => return None,
        }
    }
}

/// Parses one link-value after its opening `<` and returns how many `next` relation
/// types its `rel` parameter names.
fn link_value_next(cursor: &mut LinkCursor) -> Option<usize> {
    let target = cursor.take_until(b'>')?;
    if target
        .bytes()
        .any(|byte| !(0x21..=0x7e).contains(&byte) || byte == b'"')
    {
        return None;
    }
    let mut relation = None;
    loop {
        cursor.skip_whitespace();
        match cursor.peek() {
            Some(b';') => {
                cursor.advance(1);
                cursor.skip_whitespace();
                let name = cursor.token()?;
                cursor.skip_whitespace();
                let value = if cursor.eat(b'=') {
                    cursor.skip_whitespace();
                    Some(cursor.value()?)
                } else {
                    None
                };
                if name.eq_ignore_ascii_case("rel") {
                    if relation.is_some() {
                        return None;
                    }
                    relation = Some(value?);
                }
            }
            Some(b',') | None => break,
            Some(_) => return None,
        }
    }
    match relation {
        Some(relation) => relation_next_count(&relation.text, relation.escaped),
        None => Some(0),
    }
}

/// Counts `next` in a `rel` value. Every space-separated item must be a registered relation
/// type or an absolute URI; escapes and empty or non-token items are malformed.
fn relation_next_count(relation: &str, escaped: bool) -> Option<usize> {
    if escaped {
        return None;
    }
    let mut next = 0;
    for item in relation.split(' ') {
        if !(is_registered_relation(item) || is_extension_relation(item)) {
            return None;
        }
        if item.eq_ignore_ascii_case("next") {
            next += 1;
        }
    }
    Some(next)
}

/// RFC 8288 registered relation type: a letter, then letters, digits, `.` or `-`.
fn is_registered_relation(item: &str) -> bool {
    item.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && item
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
}

/// An absolute URI extension relation. It is recognized but never used as a request URL, and
/// it never equals `next`. Separators that would blur the relation list are excluded.
fn is_extension_relation(item: &str) -> bool {
    let Some((scheme, rest)) = item.split_once(':') else {
        return false;
    };
    scheme
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphabetic)
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
        && !rest.is_empty()
        && rest.bytes().all(|byte| {
            (0x21..=0x7e).contains(&byte)
                && !matches!(byte, b'"' | b'<' | b'>' | b'\\' | b',' | b';')
        })
}

/// A parameter value and whether its quoted-string used any quoted pair.
struct ParamValue {
    text: String,
    escaped: bool,
}

/// Byte cursor over one `Link` field. Only ASCII reaches it, because `to_str` already
/// rejected other bytes.
struct LinkCursor<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> LinkCursor<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, at: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn advance(&mut self, count: usize) {
        self.at += count;
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        if found {
            self.at += 1;
        }
        found
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.at += 1;
        }
    }

    fn take_until(&mut self, delimiter: u8) -> Option<&'a str> {
        let rest = &self.text.as_bytes()[self.at..];
        let end = rest.iter().position(|&byte| byte == delimiter)?;
        let taken = &self.text[self.at..self.at + end];
        self.at += end + 1;
        Some(taken)
    }

    /// RFC 9110 `token`: one or more tchar bytes.
    fn token(&mut self) -> Option<String> {
        let start = self.at;
        while self.peek().is_some_and(is_token_byte) {
            self.at += 1;
        }
        (self.at > start).then(|| self.text[start..self.at].to_owned())
    }

    /// A parameter value: a token or a quoted-string.
    fn value(&mut self) -> Option<ParamValue> {
        if self.eat(b'"') {
            self.quoted()
        } else {
            self.token().map(|text| ParamValue {
                text,
                escaped: false,
            })
        }
    }

    /// Reads a quoted-string whose opening quote is already consumed. Quoted pairs keep the
    /// escaped byte, and commas and semicolons inside quotes are ordinary text.
    fn quoted(&mut self) -> Option<ParamValue> {
        let mut unescaped = Vec::new();
        let mut escaped = false;
        loop {
            let byte = self.peek()?;
            self.at += 1;
            match byte {
                b'"' => {
                    return String::from_utf8(unescaped)
                        .ok()
                        .map(|text| ParamValue { text, escaped });
                }
                b'\\' => {
                    let pair = self.peek()?;
                    if !(pair == b'\t' || (0x20..=0x7e).contains(&pair)) {
                        return None;
                    }
                    self.at += 1;
                    escaped = true;
                    unescaped.push(pair);
                }
                b'\t' | b' ' | 0x21 | 0x23..=0x5b | 0x5d..=0x7e => unescaped.push(byte),
                _ => return None,
            }
        }
    }
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

/// Chooses the highest stable `{package}-vX.Y.Z` release. The newest release must carry
/// both exact assets; an unsigned newest release never falls back to an older one.
fn select_latest(package: &str, releases: &[Release]) -> ApiResult<String> {
    let (version, release) = releases
        .iter()
        .filter(|release| !release.draft && !release.prerelease)
        .filter_map(|release| Some((stable_version(&release.tag_name, package)?, release)))
        .max_by_key(|(version, _)| *version)
        .ok_or(ApiError(StatusCode::NOT_FOUND, "plugin_release_not_found"))?;
    let count = |name: &str| {
        release
            .assets
            .iter()
            .filter(|asset| asset.name == name)
            .count()
    };
    if count(&format!("{package}.zip")) != 1 || count(&format!("{package}.zip.sig")) != 1 {
        return Err(upstream_error("assets"));
    }
    Ok(format!("{}.{}.{}", version[0], version[1], version[2]))
}

fn stable_version(tag: &str, package: &str) -> Option<[u64; 3]> {
    tag.strip_prefix(package)?
        .strip_prefix("-v")
        .and_then(parse_version)
}

fn asset_url(request: &AssetRequest) -> ApiResult<Url> {
    if !valid_coordinates(&request.owner, &request.repo, &request.package)
        || !valid_version(&request.version)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid_plugin_coordinates",
        ));
    }
    let AssetRequest {
        owner,
        repo,
        package,
        version,
        ..
    } = request;
    let url = match request.asset {
        Asset::Zip => format!(
            "https://github.com/{owner}/{repo}/releases/download/{package}-v{version}/{package}.zip"
        ),
        Asset::Signature => format!(
            "https://github.com/{owner}/{repo}/releases/download/{package}-v{version}/{package}.zip.sig"
        ),
        Asset::PublisherKey => format!(
            "https://api.github.com/repos/{owner}/{repo}/contents/cosign.pub?ref={package}-v{version}"
        ),
    };
    Ok(Url::parse(&url).expect("validated release coordinates"))
}

fn valid_repository_part(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_package(value: &str) -> bool {
    value.len() <= 64
        && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Parses a canonical `X.Y.Z` triplet of unsigned 64-bit components, shared by asset
/// coordinates and release discovery.
fn parse_version(value: &str) -> Option<[u64; 3]> {
    let mut parts = value.split('.');
    let mut triplet = [0; 3];
    for slot in &mut triplet {
        *slot = canonical_component(parts.next()?)?;
    }
    parts.next().is_none().then_some(triplet)
}

fn canonical_component(part: &str) -> Option<u64> {
    let canonical = !part.is_empty()
        && part.bytes().all(|byte| byte.is_ascii_digit())
        && (part == "0" || !part.starts_with('0'));
    if canonical { part.parse().ok() } else { None }
}

fn valid_version(value: &str) -> bool {
    parse_version(value).is_some()
}

fn allowed_redirect(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("release-assets.githubusercontent.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.as_str().len() <= 8192
}

/// One upstream response body and whether its `Link` header advertises a next page.
struct FetchedPage {
    body: Vec<u8>,
    advertises_next: bool,
}

async fn fetch(
    url: Url,
    deny_hosts: &[String],
    policy: FetchPolicy,
    resolve: impl AsyncFn(&Url, &[String]) -> Result<CheckedDestination, UrlError>,
) -> ApiResult<Vec<u8>> {
    fetch_page(url, deny_hosts, policy, resolve)
        .await
        .map(|page| page.body)
}

async fn fetch_page(
    mut url: Url,
    deny_hosts: &[String],
    policy: FetchPolicy,
    resolve: impl AsyncFn(&Url, &[String]) -> Result<CheckedDestination, UrlError>,
) -> ApiResult<FetchedPage> {
    for redirects in 0..=policy.max_redirects {
        let checked = resolve(&url, deny_hosts)
            .await
            .map_err(|_| upstream_error("destination"))?;
        let mut request = peppy_egress_policy::pinned_request(
            &checked,
            reqwest::Method::GET,
            FETCH_TIMEOUT,
            CONNECT_TIMEOUT,
            "peppy-plugin-release",
        )
        .map_err(|_| upstream_error("client"))?;
        if let Some(accept) = policy.accept {
            request = request.header(header::ACCEPT, accept);
        }
        let response = request
            .send()
            .await
            .map_err(|_| upstream_error("request"))?;
        if !response.status().is_redirection() {
            let advertises_next = if policy.paginated {
                next_relation(response.headers()).ok_or_else(|| upstream_error("link"))?
            } else {
                false
            };
            let body = collect_asset(response, policy.limit).await?;
            return Ok(FetchedPage {
                body,
                advertises_next,
            });
        }
        if redirects == policy.max_redirects {
            return Err(upstream_failure("redirect_limit", Some(response.status())));
        }
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .filter(|value| value.len() <= 8192)
            .ok_or_else(|| upstream_error("redirect"))?;
        let target = url.join(location).map_err(|_| upstream_error("redirect"))?;
        if !allowed_redirect(&target) {
            return Err(upstream_error("redirect_destination"));
        }
        url = target;
    }
    Err(upstream_error("redirect_limit"))
}

async fn collect_asset(response: reqwest::Response, limit: usize) -> ApiResult<Vec<u8>> {
    if response.status() != StatusCode::OK {
        return Err(upstream_failure("status", Some(response.status())));
    }
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(upstream_error("asset_limit"));
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| upstream_error("body"))?;
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(upstream_error("asset_limit"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn upstream_error(reason: &'static str) -> ApiError {
    upstream_failure(reason, None)
}

/// Logs a sanitized reason and, when known, the numeric upstream status. Neither carries a
/// URL, header or body; the warning is rate limited.
fn upstream_failure(reason: &'static str, status: Option<StatusCode>) -> ApiError {
    let status = status.map(|status| status.as_u16());
    if matches!(
        reason,
        "deadline"
            | "destination"
            | "client"
            | "request"
            | "body"
            | "status"
            | "redirect_limit"
            | "link"
    ) && let Ok(mut last) = LAST_WARNING.lock()
        && last.is_none_or(|time| time.elapsed() >= WARNING_INTERVAL)
    {
        *last = Some(Instant::now());
        drop(last);
        tracing::warn!(
            reason,
            upstream_status = status,
            "plugin release upstream is unavailable"
        );
    }
    tracing::debug!(
        reason,
        upstream_status = status,
        "plugin release fetch failed"
    );
    ApiError(StatusCode::BAD_GATEWAY, "plugin_release_unavailable")
}

#[cfg(test)]
#[derive(Clone)]
struct TestUpstream(Url);

#[cfg(test)]
async fn resolve_loopback(
    url: &Url,
    deny_hosts: &[String],
) -> Result<CheckedDestination, UrlError> {
    peppy_egress_policy::resolve_and_pin_with(url, deny_hosts, true).await
}

#[cfg(test)]
mod tests {
    use axum::{
        extract::RawQuery,
        http::HeaderValue,
        routing::{MethodRouter, get},
    };
    use serde_json::json;

    use super::*;

    const REQUEST_JSON: &str =
        r#"{"owner":"owner","repo":"repo","package":"plugin","version":"1.2.3","asset":"zip"}"#;
    const PUBLISHER_KEY_JSON: &str = r#"{"owner":"owner","repo":"repo","package":"plugin","version":"1.2.3","asset":"publisher_key"}"#;

    #[test]
    fn coordinates_require_canonical_versions_and_safe_segments() {
        let mut request: AssetRequest = serde_json::from_str(REQUEST_JSON).unwrap();
        assert_eq!(
            asset_url(&request).unwrap().as_str(),
            "https://github.com/owner/repo/releases/download/plugin-v1.2.3/plugin.zip",
        );
        request.asset = Asset::Signature;
        assert!(
            asset_url(&request)
                .unwrap()
                .path()
                .ends_with("/plugin.zip.sig")
        );
        for version in ["01.2.3", "1.2", "v1.2.3", "1.2.3/other", "1.2.3-alpha"] {
            request.version = version.to_owned();
            assert!(asset_url(&request).is_err());
        }
        request.version = "1.2.3".to_owned();
        for owner in [".", "..", "a/b", "a?b", ""] {
            request.owner = owner.to_owned();
            assert!(asset_url(&request).is_err());
        }
    }

    #[test]
    fn publisher_key_uses_the_pinned_contents_coordinates() {
        let mut request: AssetRequest = serde_json::from_str(PUBLISHER_KEY_JSON).unwrap();
        assert_eq!(request.asset, Asset::PublisherKey);
        assert_eq!(
            asset_url(&request).unwrap().as_str(),
            "https://api.github.com/repos/owner/repo/contents/cosign.pub?ref=plugin-v1.2.3",
        );
        request.version = "1.2".to_owned();
        assert!(asset_url(&request).is_err());
        request.version = "1.2.3".to_owned();
        request.repo = "re/po".to_owned();
        assert!(asset_url(&request).is_err());
    }

    #[test]
    fn publisher_key_has_a_four_kib_cap_and_no_redirects() {
        assert_eq!(PUBLISHER_KEY_FETCH.limit, 4 * 1024);
        assert_eq!(PUBLISHER_KEY_FETCH.max_redirects, 0);
        assert_eq!(
            PUBLISHER_KEY_FETCH.accept,
            Some("application/vnd.github.raw+json")
        );
        assert_eq!(ZIP_FETCH.max_redirects, MAX_REDIRECTS);
        assert_eq!(SIGNATURE_FETCH.max_redirects, MAX_REDIRECTS);
        assert_eq!(ZIP_FETCH.accept, None);
    }

    #[test]
    fn redirects_are_limited_to_github_asset_authority() {
        assert!(allowed_redirect(
            &Url::parse("https://release-assets.githubusercontent.com/file?token=x").unwrap(),
        ));
        for target in [
            "https://example.invalid/file",
            "http://release-assets.githubusercontent.com/file",
            "https://user@release-assets.githubusercontent.com/file",
            "https://release-assets.githubusercontent.com:444/file",
        ] {
            assert!(!allowed_redirect(&Url::parse(target).unwrap()));
        }
    }

    #[tokio::test]
    async fn upstream_enforces_size_status_and_no_forwarded_credentials() {
        use axum::{body::Body, routing::get};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let upstream = Router::new()
            .route(
                "/",
                get(|headers: HeaderMap| async move {
                    assert!(!headers.contains_key(header::AUTHORIZATION));
                    assert!(!headers.contains_key(header::COOKIE));
                    "123456789"
                }),
            )
            .route(
                "/stream",
                get(|| async {
                    Body::from_stream(futures_util::stream::iter([
                        Ok::<_, std::convert::Infallible>("12345"),
                        Ok("6789"),
                    ]))
                }),
            )
            .route(
                "/partial",
                get(|| async { (StatusCode::PARTIAL_CONTENT, "partial") }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let base = Url::parse(&format!("http://{address}/")).unwrap();
        let zip = |limit| FetchPolicy { limit, ..ZIP_FETCH };
        assert!(
            fetch(base.clone(), &[], zip(8), resolve_loopback)
                .await
                .is_err()
        );
        assert_eq!(
            fetch(base.clone(), &[], zip(9), resolve_loopback)
                .await
                .unwrap(),
            b"123456789"
        );
        assert!(
            fetch(base.join("stream").unwrap(), &[], zip(8), resolve_loopback)
                .await
                .is_err()
        );
        assert!(
            fetch(
                base.join("partial").unwrap(),
                &[],
                zip(100),
                resolve_loopback
            )
            .await
            .is_err()
        );
        server.abort();
    }

    #[tokio::test]
    async fn publisher_key_fetch_is_capped_and_never_follows_redirects() {
        use axum::{body::Body, routing::get};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let key_hits = Arc::new(AtomicUsize::new(0));
        let counted = key_hits.clone();
        let upstream = Router::new()
            .route(
                "/key",
                get(move |headers: HeaderMap| {
                    let counted = counted.clone();
                    async move {
                        assert_eq!(headers[header::ACCEPT], "application/vnd.github.raw+json");
                        assert!(!headers.contains_key(header::AUTHORIZATION));
                        counted.fetch_add(1, Ordering::Relaxed);
                        "k".repeat(PUBLISHER_KEY_LIMIT)
                    }
                }),
            )
            .route(
                "/oversize",
                get(|| async { Body::from("k".repeat(PUBLISHER_KEY_LIMIT + 1)) }),
            )
            .route("/created", get(|| async { (StatusCode::CREATED, "key") }))
            .route(
                "/redirect",
                get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/key")], "") }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let policy = PUBLISHER_KEY_FETCH;
        assert_eq!(
            fetch(base.join("key").unwrap(), &[], policy, resolve_loopback)
                .await
                .unwrap(),
            "k".repeat(PUBLISHER_KEY_LIMIT).into_bytes()
        );
        assert_eq!(key_hits.load(Ordering::Relaxed), 1);
        assert!(
            fetch(
                base.join("oversize").unwrap(),
                &[],
                policy,
                resolve_loopback
            )
            .await
            .is_err()
        );
        assert!(
            fetch(base.join("created").unwrap(), &[], policy, resolve_loopback)
                .await
                .is_err()
        );
        assert!(
            fetch(
                base.join("redirect").unwrap(),
                &[],
                policy,
                resolve_loopback
            )
            .await
            .is_err()
        );
        assert_eq!(key_hits.load(Ordering::Relaxed), 1);
        server.abort();
    }

    #[tokio::test]
    async fn routed_request_requires_vault_authentication() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;

        let db = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/peppy")
            .unwrap();
        let response = super::super::router(db)
            .oneshot(
                Request::post(ASSET_PATH)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(REQUEST_JSON))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn resolve_requires_vault_authentication() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;

        let db = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/peppy")
            .unwrap();
        let response = super::super::router(db)
            .oneshot(
                Request::post("/v1/plugin-releases/resolve")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"owner":"owner","repo":"repo","package":"plugin"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    const SIGNED: [&str; 2] = ["plugin.zip", "plugin.zip.sig"];

    fn release(tag: &str, draft: bool, prerelease: bool, assets: &[&str]) -> serde_json::Value {
        json!({
            "tag_name": tag,
            "draft": draft,
            "prerelease": prerelease,
            "assets": assets.iter().map(|name| json!({"name": name})).collect::<Vec<_>>(),
        })
    }

    fn releases(values: Vec<serde_json::Value>) -> Vec<Release> {
        serde_json::from_value(serde_json::Value::Array(values)).unwrap()
    }

    #[test]
    fn resolve_request_rejects_urls_and_unknown_fields() {
        let body =
            r#"{"owner":"owner","repo":"repo","package":"plugin","url":"https://example.invalid"}"#;
        assert!(serde_json::from_str::<ResolveRequest>(body).is_err());
        let accepted: ResolveRequest =
            serde_json::from_str(r#"{"owner":"owner","repo":"repo","package":"plugin"}"#).unwrap();
        assert!(valid_coordinates(
            &accepted.owner,
            &accepted.repo,
            &accepted.package
        ));
        assert_eq!(
            releases_url(&accepted).as_str(),
            "https://api.github.com/repos/owner/repo/releases",
        );
    }

    #[test]
    fn latest_selection_orders_numerically_and_ignores_non_stable_releases() {
        let listed = releases(vec![
            release("plugin-v1.9.0", false, false, &SIGNED),
            release("plugin-v1.10.0", false, false, &SIGNED),
            release("plugin-v2.0.0", true, false, &SIGNED),
            release("plugin-v3.0.0", false, true, &SIGNED),
            release("other-v9.0.0", false, false, &SIGNED),
            release("plugin-v9.0.0-beta", false, false, &SIGNED),
            release("plugin-v08.0.0", false, false, &SIGNED),
        ]);
        assert_eq!(select_latest("plugin", &listed).unwrap(), "1.10.0");
    }

    #[test]
    fn unsigned_or_ambiguous_newest_release_fails_instead_of_selecting_older() {
        let unsigned = releases(vec![
            release("plugin-v1.9.0", false, false, &SIGNED),
            release("plugin-v1.10.0", false, false, &["plugin.zip"]),
        ]);
        assert!(select_latest("plugin", &unsigned).is_err());
        let ambiguous = releases(vec![
            release("plugin-v1.9.0", false, false, &SIGNED),
            release(
                "plugin-v1.10.0",
                false,
                false,
                &["plugin.zip", "plugin.zip", "plugin.zip.sig"],
            ),
        ]);
        assert!(select_latest("plugin", &ambiguous).is_err());
        let none = releases(vec![release("plugin-v1.0.0", true, false, &SIGNED)]);
        assert!(select_latest("plugin", &none).is_err());
    }

    #[test]
    fn ten_digit_components_are_selected_only_with_the_signed_pair() {
        let signed = releases(vec![
            release("plugin-v1.0.2", false, false, &SIGNED),
            release("plugin-v1.0.1234567890", false, false, &SIGNED),
        ]);
        assert_eq!(select_latest("plugin", &signed).unwrap(), "1.0.1234567890");
        let unsigned = releases(vec![
            release("plugin-v1.0.2", false, false, &SIGNED),
            release("plugin-v1.0.1234567890", false, false, &["plugin.zip"]),
        ]);
        assert!(select_latest("plugin", &unsigned).is_err());
    }

    #[test]
    fn u64_maximum_is_canonical_and_overflow_is_not_a_candidate() {
        let maximum = releases(vec![
            release("plugin-v1.0.0", false, false, &SIGNED),
            release("plugin-v18446744073709551615.0.0", false, false, &SIGNED),
            release("plugin-v18446744073709551616.0.0", false, false, &SIGNED),
            release("plugin-v1.0.01", false, false, &SIGNED),
        ]);
        assert_eq!(
            select_latest("plugin", &maximum).unwrap(),
            "18446744073709551615.0.0"
        );
        let overflow_only = releases(vec![release(
            "plugin-v18446744073709551616.0.0",
            false,
            false,
            &SIGNED,
        )]);
        assert!(select_latest("plugin", &overflow_only).is_err());
    }

    #[test]
    fn asset_versions_share_the_canonical_u64_parser() {
        let mut request: AssetRequest = serde_json::from_str(REQUEST_JSON).unwrap();
        for version in ["1234567890.0.0", "18446744073709551615.0.0"] {
            request.version = version.to_owned();
            assert!(asset_url(&request).is_ok(), "{version} should be accepted");
        }
        for version in ["18446744073709551616.0.0", "1.0.01", "1.2.3.4", "+1.0.0"] {
            request.version = version.to_owned();
            assert!(asset_url(&request).is_err(), "{version} should be rejected");
        }
    }

    fn attempts() -> &'static Mutex<Vec<String>> {
        Box::leak(Box::new(Mutex::new(Vec::new())))
    }

    fn logged(list: &Mutex<Vec<String>>) -> Vec<String> {
        list.lock().unwrap().clone()
    }

    /// Resolves through loopback like production, but records each attempt and
    /// refuses any resolution past `allowed` without dialing it.
    fn recording_resolver(
        resolved: &'static Mutex<Vec<String>>,
        allowed: usize,
    ) -> impl AsyncFn(&Url, &[String]) -> Result<CheckedDestination, UrlError> + Copy {
        async move |url: &Url, deny: &[String]| {
            let refused = {
                let mut attempts = resolved.lock().unwrap();
                attempts.push(url.to_string());
                attempts.len() > allowed
            };
            if refused {
                return Err(UrlError::Blocked);
            }
            resolve_loopback(url, deny).await
        }
    }

    const NEXT_LINK: &[u8] = br#"<http://127.0.0.1:9/never-followed?page=99>; rel="next""#;

    fn numbered_page() -> Vec<serde_json::Value> {
        (0..RELEASES_PER_PAGE)
            .map(|index| release(&format!("plugin-v1.0.{index}"), false, false, &SIGNED))
            .collect()
    }

    fn short_then_next(page: u32) -> (Vec<serde_json::Value>, Option<&'static [u8]>) {
        match page {
            1 => (
                vec![release("plugin-v1.0.0", false, false, &SIGNED)],
                Some(NEXT_LINK),
            ),
            _ => (vec![release("plugin-v1.10.0", false, false, &SIGNED)], None),
        }
    }

    fn full_then_terminal_fifth(page: u32) -> (Vec<serde_json::Value>, Option<&'static [u8]>) {
        if page < RELEASE_SCAN_PAGES {
            return (numbered_page(), Some(NEXT_LINK));
        }
        let mut entries = numbered_page();
        entries.pop();
        entries.push(release("plugin-v1.10.0", false, false, &SIGNED));
        (entries, None)
    }

    fn full_then_next_on_fifth(_page: u32) -> (Vec<serde_json::Value>, Option<&'static [u8]>) {
        (numbered_page(), Some(NEXT_LINK))
    }

    /// Serves one numbered release page per request, logs each query string and attaches
    /// the raw `Link` bytes the page chooses.
    fn paged(
        served: &'static Mutex<Vec<String>>,
        pages: impl Fn(u32) -> (Vec<serde_json::Value>, Option<&'static [u8]>)
        + Clone
        + Send
        + Sync
        + 'static,
    ) -> MethodRouter {
        get(move |RawQuery(query): RawQuery| {
            let pages = pages.clone();
            async move {
                let query = query.unwrap_or_default();
                let page = query
                    .rsplit("page=")
                    .next()
                    .and_then(|number| number.parse::<u32>().ok())
                    .unwrap_or(0);
                served.lock().unwrap().push(query);
                let (entries, link) = pages(page);
                let mut response = Json(serde_json::Value::Array(entries)).into_response();
                if let Some(link) = link {
                    response
                        .headers_mut()
                        .append(header::LINK, HeaderValue::from_bytes(link).unwrap());
                }
                response
            }
        })
    }

    async fn scan_fixture(routes: Router) -> (Url, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        (base, server)
    }

    fn scan_urls(releases: &Url, pages: &[u32]) -> Vec<String> {
        pages
            .iter()
            .map(|page| format!("{releases}?per_page=30&page={page}"))
            .collect()
    }

    #[tokio::test]
    async fn short_page_advertising_next_is_followed_locally() {
        let served = attempts();
        let resolved = attempts();
        let (base, server) =
            scan_fixture(Router::new().route("/short", paged(served, short_then_next))).await;
        let releases = base.join("short").unwrap();
        let version = discover(
            releases.clone(),
            &[],
            "plugin",
            recording_resolver(resolved, usize::MAX),
        )
        .await
        .unwrap();
        assert_eq!(version, "1.10.0");
        assert_eq!(logged(served), ["per_page=30&page=1", "per_page=30&page=2"]);
        assert_eq!(logged(resolved), scan_urls(&releases, &[1, 2]));
        server.abort();
    }

    #[tokio::test]
    async fn full_terminal_fifth_page_is_accepted() {
        let served = attempts();
        let resolved = attempts();
        let (base, server) =
            scan_fixture(Router::new().route("/terminal", paged(served, full_then_terminal_fifth)))
                .await;
        let releases = base.join("terminal").unwrap();
        let version = discover(
            releases.clone(),
            &[],
            "plugin",
            recording_resolver(resolved, usize::MAX),
        )
        .await
        .unwrap();
        assert_eq!(version, "1.10.0");
        assert_eq!(logged(served).len(), RELEASE_SCAN_PAGES as usize);
        assert_eq!(logged(resolved), scan_urls(&releases, &[1, 2, 3, 4, 5]));
        server.abort();
    }

    #[tokio::test]
    async fn fifth_page_advertising_next_fails_without_a_sixth_request() {
        let served = attempts();
        let resolved = attempts();
        let (base, server) =
            scan_fixture(Router::new().route("/next", paged(served, full_then_next_on_fifth)))
                .await;
        let releases = base.join("next").unwrap();
        assert!(
            discover(
                releases.clone(),
                &[],
                "plugin",
                recording_resolver(resolved, usize::MAX),
            )
            .await
            .is_err()
        );
        assert_eq!(logged(served).len(), RELEASE_SCAN_PAGES as usize);
        assert_eq!(logged(resolved), scan_urls(&releases, &[1, 2, 3, 4, 5]));
        server.abort();
    }

    #[tokio::test]
    async fn redirect_to_an_allowed_host_is_never_resolved_or_dialed() {
        let served = attempts();
        let resolved = attempts();
        let router = Router::new().route(
            "/redirect",
            get(move |RawQuery(query): RawQuery| async move {
                served.lock().unwrap().push(query.unwrap_or_default());
                (
                    StatusCode::FOUND,
                    [(
                        header::LOCATION,
                        "https://release-assets.githubusercontent.com/plugin.zip",
                    )],
                )
            }),
        );
        let (base, server) = scan_fixture(router).await;
        let releases = base.join("redirect").unwrap();
        assert!(
            discover(
                releases.clone(),
                &[],
                "plugin",
                recording_resolver(resolved, 1),
            )
            .await
            .is_err()
        );
        assert_eq!(logged(served), ["per_page=30&page=1"]);
        assert_eq!(logged(resolved), scan_urls(&releases, &[1]));
        server.abort();
    }

    fn link_headers(values: &[&[u8]]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(header::LINK, HeaderValue::from_bytes(value).unwrap());
        }
        headers
    }

    #[test]
    fn link_absent_or_well_formed_without_next_is_terminal() {
        assert_eq!(next_relation(&HeaderMap::new()), Some(false));
        let cases: &[&[u8]] = &[
            b"<https://api.github.com/x?page=2>; rel=\"last\"",
            b"<https://api.github.com/x?page=2>; rel=\"prev\", <https://api.github.com/x?page=1>; rel=\"first\"",
            b"<https://a.invalid/x>; title=\"next, rel=next; ok\"; rel=\"last\"",
            b"<https://a.invalid/x>; title=\"say \\\"rel=next\\\"\"; rel=\"last\"",
            b"<https://a.invalid/x>;rel = \"last\"",
            b"<https://a.invalid/x>; rel=\"last\",",
        ];
        for case in cases {
            assert_eq!(
                next_relation(&link_headers(&[case])),
                Some(false),
                "{}",
                String::from_utf8_lossy(case)
            );
        }
    }

    #[test]
    fn link_rel_values_are_registered_or_absolute_uri_relations() {
        let terminal: &[&[u8]] = &[
            b"<https://a.invalid/x>; rel=\"last\"",
            b"<https://a.invalid/x>; rel=\"prev-1.x last\"",
            b"<https://a.invalid/x>; rel=\"http://example.invalid/rel/next\"",
            b"<https://a.invalid/x>; rel=\"https://example.invalid/rel\"",
        ];
        for case in terminal {
            assert_eq!(
                next_relation(&link_headers(&[case])),
                Some(false),
                "{}",
                String::from_utf8_lossy(case)
            );
        }
        let malformed: &[&[u8]] = &[
            b"<https://a.invalid/x>; rel=\"next,last\"",
            b"<https://a.invalid/x>; rel=\"\"",
            b"<https://a.invalid/x>; rel=\"next ,last\"",
            b"<https://a.invalid/x>; rel=\"ne\\xt\"",
            b"<https://a.invalid/x>; rel=\"ne\\\"xt\"",
            b"<https://a.invalid/x>; rel=\"ne\xffxt\"",
            b"<https://a.invalid/x>; rel=\"https://example.invalid/a,b\"",
            b"<https://a.invalid/x>; rel=\"a_b\"",
        ];
        for case in malformed {
            assert_eq!(
                next_relation(&link_headers(&[case])),
                None,
                "{}",
                String::from_utf8_lossy(case)
            );
        }
    }

    #[test]
    fn link_next_relation_is_read_case_insensitively_and_across_fields() {
        let cases: &[&[u8]] = &[
            b"<https://a.invalid/x?page=2>; rel=\"next\", <https://a.invalid/x?page=5>; rel=\"last\"",
            b"<https://a.invalid/x>; REL=\"NEXT\"",
            b"<https://a.invalid/x>; rel=\"prev next\"",
            b"<https://a.invalid/x>; rel=next",
        ];
        for case in cases {
            assert_eq!(
                next_relation(&link_headers(&[case])),
                Some(true),
                "{}",
                String::from_utf8_lossy(case)
            );
        }
        assert_eq!(
            next_relation(&link_headers(&[
                b"<https://a.invalid/x>; rel=\"next\",",
                b"<https://a.invalid/y>; rel=\"last\"",
            ])),
            Some(true)
        );
    }

    #[test]
    fn malformed_or_ambiguous_link_metadata_is_never_terminal() {
        let cases: &[&[u8]] = &[
            b"<https://a.invalid/x; rel=\"next\"",
            b"<https://a.invalid/x>; rel=\"next",
            b"<https://a.invalid/x>; title=\"x\\\"",
            b"<https://a.invalid/x>; rel=\"next\"; rel=\"last\"",
            b"<https://a.invalid/x>; rel=\"next next\"",
            b"<https://a.invalid/x>; rel=\"next,last\"",
            b"<https://a.invalid/x>; rel=\"next,\"",
            b"<https://a.invalid/x>; rel=\"\"",
            b"<https://a.invalid/x>; rel=\" next\"",
            b"<https://a.invalid/x>; rel=\"next  last\"",
            b"<https://a.invalid/x>; rel=\"next\tlast\"",
            b"<https://a.invalid/x>; rel=\"ne\\xt\"",
            b"<https://a.invalid/x>; rel=\"1next\"",
            b"<https://a.invalid/x>; rel=\"nex\xfft\"",
            b"<https://a.invalid/x>; rel=\"https://a.invalid/x,y\"",
            b"<https://a.invalid/x>; rel=\"next last,\"",
            b"<https://a.invalid/x>; rel=\"next\" <https://a.invalid/y>; rel=\"last\"",
            b"<https://a.invalid/x>; rel",
            b"<https://a.invalid/x>;",
            b"https://a.invalid/x; rel=\"next\"",
            b"<https://a.invalid/x y>; rel=\"last\"",
            b"<https://a.invalid/x>; rel=\"last\"\xff",
        ];
        for case in cases {
            assert_eq!(
                next_relation(&link_headers(&[case])),
                None,
                "{}",
                String::from_utf8_lossy(case)
            );
        }
        assert_eq!(
            next_relation(&link_headers(&[
                b"<https://a.invalid/x>; rel=\"next\"",
                b"<https://a.invalid/y>; rel=\"next\"",
            ])),
            None
        );
        let oversized = "<https://a.invalid/x>; rel=\"last\", ".repeat(400);
        assert_eq!(next_relation(&link_headers(&[oversized.as_bytes()])), None);
    }

    #[tokio::test]
    async fn link_metadata_on_a_scan_page_fails_closed_or_terminates_as_specified() {
        let malformed: &[&'static [u8]] = &[
            b"<http://127.0.0.1:9/x; rel=\"next\"",
            b"<http://127.0.0.1:9/a>; rel=\"next\", <http://127.0.0.1:9/b>; rel=\"next\"",
            b"<http://127.0.0.1:9/a>; rel=\"next,last\"",
            b"<http://127.0.0.1:9/a>; title=\"\xff\"; rel=\"last\"",
        ];
        for &link in malformed {
            let served = attempts();
            let resolved = attempts();
            let (base, server) = scan_fixture(Router::new().route(
                "/scan",
                paged(served, move |_| {
                    (
                        vec![release("plugin-v1.10.0", false, false, &SIGNED)],
                        Some(link),
                    )
                }),
            ))
            .await;
            let releases = base.join("scan").unwrap();
            assert!(
                discover(
                    releases.clone(),
                    &[],
                    "plugin",
                    recording_resolver(resolved, usize::MAX),
                )
                .await
                .is_err(),
                "{}",
                String::from_utf8_lossy(link)
            );
            assert_eq!(logged(served).len(), 1);
            server.abort();
        }

        let terminal: [Option<&'static [u8]>; 2] =
            [None, Some(b"<http://127.0.0.1:9/a>; rel=\"last\"")];
        for link in terminal {
            let served = attempts();
            let resolved = attempts();
            let (base, server) = scan_fixture(Router::new().route(
                "/scan",
                paged(served, move |_| {
                    (vec![release("plugin-v1.10.0", false, false, &SIGNED)], link)
                }),
            ))
            .await;
            let releases = base.join("scan").unwrap();
            let version = discover(
                releases.clone(),
                &[],
                "plugin",
                recording_resolver(resolved, usize::MAX),
            )
            .await
            .unwrap();
            assert_eq!(version, "1.10.0");
            assert_eq!(logged(served).len(), 1);
            server.abort();
        }
    }

    #[tokio::test]
    async fn publisher_key_redirect_to_allowed_host_is_consulted_once_and_never_dialed() {
        let served = attempts();
        let resolved = attempts();
        let router = Router::new().route(
            "/key",
            get(move || async move {
                served.lock().unwrap().push("key".to_owned());
                (
                    StatusCode::FOUND,
                    [(
                        header::LOCATION,
                        "https://release-assets.githubusercontent.com/cosign.pub",
                    )],
                )
            }),
        );
        let (base, server) = scan_fixture(router).await;
        let key = base.join("key").unwrap();
        assert!(
            fetch(
                key.clone(),
                &[],
                PUBLISHER_KEY_FETCH,
                recording_resolver(resolved, 1),
            )
            .await
            .is_err()
        );
        assert_eq!(logged(served), ["key"]);
        assert_eq!(logged(resolved), [key.to_string()]);
        server.abort();
    }

    #[tokio::test]
    async fn browser_host_resolve_requests_follow_the_real_serving_and_policy_path() {
        use axum::{body::Body, http::Request, routing::get};
        use sqlx::postgres::PgPoolOptions;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use tower::ServiceExt;

        const APP_HOST: &str = "app.peppy.test";
        const RESOLVE_JSON: &str = r#"{"owner":"owner","repo":"repo","package":"plugin"}"#;
        let fixture = std::env::var("TEST_DATABASE_URL")
            .expect("TEST_DATABASE_URL is required for the release resolve integration test");
        let admin = PgPoolOptions::new().connect(&fixture).await.unwrap();
        let schema = format!(
            "peppy_release_resolve_test_{}",
            uuid::Uuid::new_v4().simple()
        );
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await
            .unwrap();
        let mut isolated_url = Url::parse(&fixture).unwrap();
        isolated_url
            .query_pairs_mut()
            .append_pair("options", &format!("-csearch_path={schema}"));
        let db = PgPoolOptions::new()
            .connect(isolated_url.as_str())
            .await
            .unwrap();
        crate::MIGRATOR.run(&db).await.unwrap();
        let profile = peppy_crypto::KeyProfile::new(uuid::Uuid::new_v4(), 1).unwrap();
        let credential = crate::api::create_owner(
            &db,
            serde_json::to_value(&profile).unwrap(),
            vec![7, 8, 9],
            profile.fingerprint().unwrap(),
            1,
        )
        .await
        .unwrap();
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = Url::parse(&format!(
            "http://{}/releases",
            upstream.local_addr().unwrap()
        ))
        .unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let handler_hits = hits.clone();
        let upstream_task = tokio::spawn(async move {
            let app = Router::new().route(
                "/releases",
                get(move |headers: HeaderMap| async move {
                    assert!(!headers.contains_key(header::AUTHORIZATION));
                    assert!(!headers.contains_key(header::COOKIE));
                    handler_hits.fetch_add(1, Ordering::Relaxed);
                    Json(serde_json::Value::Array(vec![release(
                        "plugin-v1.2.3",
                        false,
                        false,
                        &SIGNED,
                    )]))
                }),
            );
            axum::serve(upstream, app).await.unwrap();
        });
        let policy = Arc::new(ReadPolicy(AtomicBool::new(true)));
        let (router, _) = crate::api::build_router(
            db.clone(),
            None,
            None,
            crate::api::TransportOptions::default(),
            None,
            Default::default(),
            crate::api::RouterAuthorization {
                policy: policy.clone(),
                enrollment: Arc::new(crate::api::CommunityEnrollmentAuthorization::new(
                    db.clone(),
                )),
                claim_policy: crate::instance::configured_claim_policy(false).unwrap(),
                row_security: false,
                rls_enforced: false,
            },
        )
        .unwrap();
        let assets = tempfile::tempdir().unwrap();
        let config = crate::web_client::WebClientConfig::new(
            APP_HOST.into(),
            assets.path().into(),
            Url::parse("https://api.peppy.test").unwrap(),
        )
        .unwrap();
        let router =
            crate::web_client::wrap(router, config).layer(Extension(TestUpstream(upstream_url)));
        let token = &credential.device_token;
        let without_transport = router
            .clone()
            .oneshot(
                Request::post(RESOLVE_PATH)
                    .header(header::HOST, APP_HOST)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(RESOLVE_JSON))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(without_transport.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}{RESOLVE_PATH}", listener.local_addr().unwrap());
        let (stop, shutdown) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(crate::serving::serve(listener, router, async move {
            let _ = shutdown.await;
        }));
        let client = reqwest::Client::new();
        let request = || {
            client
                .post(&endpoint)
                .header(header::HOST, APP_HOST)
                .header(header::COOKIE, "test_cookie=never-forward")
                .header(header::CONTENT_TYPE, "application/json")
                .timeout(Duration::from_secs(5))
                .body(RESOLVE_JSON)
        };
        let anonymous = request().send().await.unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let granted = request().bearer_auth(token).send().await.unwrap();
        assert_eq!(granted.status(), StatusCode::OK);
        let body: serde_json::Value = granted.json().await.unwrap();
        assert_eq!(body, json!({"version": "1.2.3"}));
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        let unknown = request()
            .bearer_auth(token)
            .body(r#"{"owner":"owner","repo":"repo","package":"plugin","url":"https://example.invalid"}"#)
            .send()
            .await
            .unwrap();
        assert!(unknown.status().is_client_error());
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        policy.0.store(false, Ordering::Release);
        let denied = request().bearer_auth(token).send().await.unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
        upstream_task.abort();
        db.close().await;
        sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
            .execute(&admin)
            .await
            .unwrap();
    }

    struct ReadPolicy(std::sync::atomic::AtomicBool);

    impl crate::api::AccessPolicy for ReadPolicy {
        fn authorize(
            &self,
            _principal: crate::api::AccessPrincipal,
            operation: Operation,
        ) -> crate::api::PolicyFuture<'_, bool> {
            Box::pin(async move {
                operation == Operation::Read && self.0.load(std::sync::atomic::Ordering::Acquire)
            })
        }
    }

    #[tokio::test]
    async fn browser_host_asset_requests_follow_the_real_serving_and_policy_path() {
        use axum::{body::Body, http::Request, routing::get};
        use sqlx::postgres::PgPoolOptions;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use tower::ServiceExt;

        const APP_HOST: &str = "app.peppy.test";
        let fixture = std::env::var("TEST_DATABASE_URL")
            .expect("TEST_DATABASE_URL is required for the release asset integration test");
        let admin = PgPoolOptions::new().connect(&fixture).await.unwrap();
        let schema = format!("peppy_release_asset_test_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await
            .unwrap();
        let mut isolated_url = Url::parse(&fixture).unwrap();
        isolated_url
            .query_pairs_mut()
            .append_pair("options", &format!("-csearch_path={schema}"));
        let db = PgPoolOptions::new()
            .connect(isolated_url.as_str())
            .await
            .unwrap();
        crate::MIGRATOR.run(&db).await.unwrap();
        let profile = peppy_crypto::KeyProfile::new(uuid::Uuid::new_v4(), 1).unwrap();
        let credential = crate::api::create_owner(
            &db,
            serde_json::to_value(&profile).unwrap(),
            vec![7, 8, 9],
            profile.fingerprint().unwrap(),
            1,
        )
        .await
        .unwrap();
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url =
            Url::parse(&format!("http://{}/", upstream.local_addr().unwrap())).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let handler_hits = hits.clone();
        let upstream_task = tokio::spawn(async move {
            let app = Router::new().route(
                "/",
                get(move |headers: HeaderMap| async move {
                    assert!(!headers.contains_key(header::AUTHORIZATION));
                    assert!(!headers.contains_key(header::COOKIE));
                    handler_hits.fetch_add(1, Ordering::Relaxed);
                    "fixture asset bytes"
                }),
            );
            axum::serve(upstream, app).await.unwrap();
        });
        let policy = Arc::new(ReadPolicy(AtomicBool::new(true)));
        let (router, _) = crate::api::build_router(
            db.clone(),
            None,
            None,
            crate::api::TransportOptions::default(),
            None,
            Default::default(),
            crate::api::RouterAuthorization {
                policy: policy.clone(),
                enrollment: Arc::new(crate::api::CommunityEnrollmentAuthorization::new(
                    db.clone(),
                )),
                claim_policy: crate::instance::configured_claim_policy(false).unwrap(),
                row_security: false,
                rls_enforced: false,
            },
        )
        .unwrap();
        let assets = tempfile::tempdir().unwrap();
        let config = crate::web_client::WebClientConfig::new(
            APP_HOST.into(),
            assets.path().into(),
            Url::parse("https://api.peppy.test").unwrap(),
        )
        .unwrap();
        let router =
            crate::web_client::wrap(router, config).layer(Extension(TestUpstream(upstream_url)));
        let token = &credential.device_token;
        let without_transport = router
            .clone()
            .oneshot(
                Request::post(ASSET_PATH)
                    .header(header::HOST, APP_HOST)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(REQUEST_JSON))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(without_transport.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}{ASSET_PATH}", listener.local_addr().unwrap());
        let (stop, shutdown) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(crate::serving::serve(listener, router, async move {
            let _ = shutdown.await;
        }));
        let client = reqwest::Client::new();
        let request = || {
            client
                .post(&endpoint)
                .header(header::HOST, APP_HOST)
                .bearer_auth(token)
                .header(header::COOKIE, "test_cookie=never-forward")
                .header(header::CONTENT_TYPE, "application/json")
                .timeout(Duration::from_secs(5))
                .body(REQUEST_JSON)
        };
        let granted = request().send().await.unwrap();
        assert_eq!(granted.status(), StatusCode::OK);
        assert_eq!(granted.headers()[header::CONTENT_TYPE], "application/zip");
        assert_eq!(granted.headers()[header::CONTENT_DISPOSITION], "attachment");
        assert_eq!(granted.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(granted.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            granted.bytes().await.unwrap().as_ref(),
            b"fixture asset bytes"
        );
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        policy.0.store(false, Ordering::Release);
        let denied = request().send().await.unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
        upstream_task.abort();
        db.close().await;
        sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
            .execute(&admin)
            .await
            .unwrap();
    }
}
