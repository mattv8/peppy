//! GitHub release links for desktop plugins: resolve the newest or a pinned release, then
//! download its ZIP to a temporary file. Failures leave the renderer only a `plugin-*` code.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use peppy_plugin_package::{parse_github_link, GitHubLink};
use reqwest::{header, redirect, StatusCode, Url};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::error::BridgeError;

const GITHUB_API: &str = "https://api.github.com";
const API_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const API_BODY_LIMIT: usize = 4 * 1024 * 1024;
const CHECKSUM_LIMIT: usize = 1024;
const SIGNATURE_LIMIT: usize = 128;
const PUBLIC_KEY_LIMIT: usize = 4096;
const ZIP_LIMIT: u64 = 128 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_PAGES: usize = 10;
const USER_AGENT: &str = "Peppy-Desktop";

/// Decides which URLs the client may call, including every redirect target.
type HostRule = Arc<dyn Fn(&Url) -> bool + Send + Sync>;

/// A failure with a stable code for the renderer. Raw GitHub or network text never leaves here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError {
    Invalid,
    RepoNotFound,
    ReleaseNotFound,
    AssetMissing,
    SignatureMissing,
    ChecksumMismatch,
    Limit,
    DownloadFailed,
    RateLimited,
}

impl LinkError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Invalid => "plugin-link-invalid",
            Self::RepoNotFound => "plugin-repo-not-found",
            Self::ReleaseNotFound => "plugin-release-not-found",
            Self::AssetMissing => "plugin-release-asset-missing",
            Self::SignatureMissing => "plugin-release-signature-missing",
            Self::ChecksumMismatch => "plugin-checksum-mismatch",
            Self::Limit => "plugin-limit",
            Self::DownloadFailed => "plugin-download-failed",
            Self::RateLimited => "plugin-rate-limited",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::Invalid => "The plugin link is not valid.",
            Self::RepoNotFound => "The plugin's GitHub repository was not found.",
            Self::ReleaseNotFound => "The repository has no release of this plugin.",
            Self::AssetMissing => "The plugin release has no plugin ZIP file.",
            Self::SignatureMissing => "The plugin release has no usable detached signature.",
            Self::ChecksumMismatch => "The download did not match the release checksum.",
            Self::Limit => "The plugin release is too large.",
            Self::DownloadFailed => "The plugin could not be downloaded from GitHub.",
            Self::RateLimited => "GitHub is limiting requests for now.",
        }
    }
}

impl From<LinkError> for BridgeError {
    fn from(error: LinkError) -> Self {
        BridgeError::new(error.code(), error.message())
    }
}

/// Parses a link as typed. Every failure is `plugin-link-invalid`.
pub fn parse(url: &str) -> Result<GitHubLink, LinkError> {
    parse_github_link(url).map_err(|_| LinkError::Invalid)
}

/// The release a link resolved to, with the asset URLs to download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRelease {
    pub tag: String,
    pub version: String,
    pub zip_url: String,
    pub sha256_url: Option<String>,
}

/// Unverified signing material for the selected release. Admission is the caller's responsibility.
#[derive(Debug, PartialEq, Eq)]
pub struct SigningMetadata {
    pub signature: String,
    pub publisher_pem: Option<String>,
}

/// GitHub API and download client. Production allows only HTTPS to GitHub hosts.
#[derive(Clone)]
pub struct LinkClient {
    api_base: String,
    allowed: HostRule,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

impl LinkClient {
    pub fn new() -> Result<Self, LinkError> {
        Self::build(GITHUB_API.to_owned(), Arc::new(is_github_url))
    }

    fn build(api_base: String, allowed: HostRule) -> Result<Self, LinkError> {
        let rule = Arc::clone(&allowed);
        let policy = redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS || !rule(attempt.url()) {
                attempt.error("redirect refused")
            } else {
                attempt.follow()
            }
        });
        let builder = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .redirect(policy);
        #[cfg(test)]
        let builder = builder.no_proxy();
        let http = builder.build().map_err(|_| LinkError::DownloadFailed)?;
        Ok(Self {
            api_base,
            allowed,
            http,
        })
    }

    /// Resolves a pinned version by tag, or the newest release when `version` is `None`.
    pub async fn resolve(
        &self,
        link: &GitHubLink,
        version: Option<&str>,
    ) -> Result<ResolvedRelease, LinkError> {
        let release = match version {
            Some(version) => self.release_by_tag(link, version).await?,
            None => self.newest_release(link).await?,
        };
        let version = plain_version(&release.tag_name, &link.package)
            .ok_or(LinkError::ReleaseNotFound)?
            .to_owned();
        let zip_name = format!("{}.zip", link.package);
        let sha_name = format!("{zip_name}.sha256");
        let zip_url = asset_url(&release, &zip_name).ok_or(LinkError::AssetMissing)?;
        Ok(ResolvedRelease {
            tag: release.tag_name.clone(),
            version,
            zip_url,
            sha256_url: asset_url(&release, &sha_name),
        })
    }

    /// Streams the ZIP into `path`, a file that must not exist yet, and checks it against the
    /// optional checksum. Returns `false` when cancelled. Failure and cancellation remove the file
    /// here; the caller's `Staged` guard removes it after a success too.
    pub async fn download(
        &self,
        release: &ResolvedRelease,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<bool, LinkError> {
        if cancel.is_cancelled() {
            return Ok(false);
        }
        let fetched = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            result = self.fetch_zip(release, path) => Some(result),
        };
        match fetched {
            Some(Ok(())) => Ok(true),
            Some(Err(error)) => {
                remove_partial(path);
                Err(error)
            }
            None => {
                remove_partial(path);
                Ok(false)
            }
        }
    }

    /// Fetches detached signing material, without verifying it. `None` means cancellation.
    /// Publisher keys are read only from the repository at the exact selected release tag.
    pub async fn signing_metadata(
        &self,
        link: &GitHubLink,
        selected: &ResolvedRelease,
        fetch_publisher_key: bool,
        cancel: &CancellationToken,
    ) -> Result<Option<SigningMetadata>, LinkError> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Ok(None),
            result = self.fetch_signing_metadata(link, selected, fetch_publisher_key) => result.map(Some),
        }
    }

    async fn fetch_signing_metadata(
        &self,
        link: &GitHubLink,
        selected: &ResolvedRelease,
        fetch_publisher_key: bool,
    ) -> Result<SigningMetadata, LinkError> {
        if parse(&link.canonical()).ok().as_ref() != Some(link)
            || matches!(link.owner.as_str(), "." | "..")
            || matches!(link.repo.as_str(), "." | "..")
            || plain_version(&selected.tag, &link.package) != Some(selected.version.as_str())
        {
            return Err(LinkError::Invalid);
        }
        let release = self.release_by_tag(link, &selected.version).await?;
        let zip_name = format!("{}.zip", link.package);
        if unique_asset_url(&release, &zip_name)? != selected.zip_url {
            return Err(LinkError::AssetMissing);
        }
        let signature_url = unique_asset_url(&release, &format!("{zip_name}.sig"))
            .map_err(|_| LinkError::SignatureMissing)?;
        let signature = self
            .fetch_text(
                &signature_url,
                SIGNATURE_LIMIT,
                LinkError::SignatureMissing,
                false,
            )
            .await?;
        let publisher_pem = if fetch_publisher_key {
            let url = format!(
                "{}/repos/{}/{}/contents/cosign.pub?ref={}",
                self.api_base, link.owner, link.repo, selected.tag
            );
            Some(
                self.fetch_text(&url, PUBLIC_KEY_LIMIT, LinkError::AssetMissing, true)
                    .await?,
            )
        } else {
            None
        };
        Ok(SigningMetadata {
            signature,
            publisher_pem,
        })
    }

    async fn fetch_text(
        &self,
        url: &str,
        limit: usize,
        not_found: LinkError,
        raw: bool,
    ) -> Result<String, LinkError> {
        let response = self
            .send_get_with_raw(url, API_TIMEOUT, not_found, raw)
            .await?;
        String::from_utf8(read_body(response, limit).await?).map_err(|_| LinkError::DownloadFailed)
    }

    async fn release_by_tag(&self, link: &GitHubLink, version: &str) -> Result<Release, LinkError> {
        let version = triplet(version)
            .map(|_| version)
            .ok_or(LinkError::ReleaseNotFound)?;
        let tag = format!("{}-v{version}", link.package);
        let url = format!(
            "{}/repos/{}/{}/releases/tags/{tag}",
            self.api_base, link.owner, link.repo
        );
        let response = self
            .send_get(&url, API_TIMEOUT, LinkError::ReleaseNotFound)
            .await?;
        let release: Release = read_json(response, API_BODY_LIMIT).await?;
        if release.tag_name != tag || release.draft || release.prerelease {
            return Err(LinkError::ReleaseNotFound);
        }
        Ok(release)
    }

    /// The highest `<package>-v<X.Y.Z>` release across at most `MAX_PAGES` pages.
    async fn newest_release(&self, link: &GitHubLink) -> Result<Release, LinkError> {
        let mut url = format!(
            "{}/repos/{}/{}/releases?per_page=100",
            self.api_base, link.owner, link.repo
        );
        let mut best: Option<((u64, u64, u64), Release)> = None;
        for _ in 0..MAX_PAGES {
            let response = self
                .send_get(&url, API_TIMEOUT, LinkError::RepoNotFound)
                .await?;
            let next = next_page(response.headers());
            let releases: Vec<Release> = read_json(response, API_BODY_LIMIT).await?;
            for release in releases {
                if release.draft || release.prerelease {
                    continue;
                }
                let Some(version) = plain_version(&release.tag_name, &link.package) else {
                    continue;
                };
                let Some(parsed) = triplet(version) else {
                    continue;
                };
                let newer = match &best {
                    Some((current, _)) => parsed > *current,
                    None => true,
                };
                if newer {
                    best = Some((parsed, release));
                }
            }
            match next {
                Some(next) => url = next,
                None => break,
            }
        }
        best.map(|(_, release)| release)
            .ok_or(LinkError::ReleaseNotFound)
    }

    async fn fetch_zip(&self, release: &ResolvedRelease, path: &Path) -> Result<(), LinkError> {
        let expected = if let Some(url) = &release.sha256_url {
            Some(self.fetch_checksum(url).await?)
        } else {
            None
        };
        let mut response = self
            .send_get(&release.zip_url, DOWNLOAD_TIMEOUT, LinkError::AssetMissing)
            .await?;
        if response
            .content_length()
            .is_some_and(|length| length > ZIP_LIMIT)
        {
            return Err(LinkError::Limit);
        }
        // Created synchronously: a cancelled future cannot leave a queued open behind.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|_| LinkError::DownloadFailed)?;
        let mut file = tokio::fs::File::from_std(file);
        let mut hasher = Sha256::new();
        let mut written: u64 = 0;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| LinkError::DownloadFailed)?
        {
            written += chunk.len() as u64;
            if written > ZIP_LIMIT {
                return Err(LinkError::Limit);
            }
            hasher.update(&chunk);
            file.write_all(&chunk)
                .await
                .map_err(|_| LinkError::DownloadFailed)?;
        }
        file.flush().await.map_err(|_| LinkError::DownloadFailed)?;
        file.sync_all()
            .await
            .map_err(|_| LinkError::DownloadFailed)?;
        if let Some(expected) = expected {
            if hex(&hasher.finalize()) != expected {
                return Err(LinkError::ChecksumMismatch);
            }
        }
        Ok(())
    }

    /// Reads the first field of a `.sha256` asset, lowercased. Anything else is a mismatch.
    async fn fetch_checksum(&self, url: &str) -> Result<String, LinkError> {
        let response = self
            .send_get(url, API_TIMEOUT, LinkError::AssetMissing)
            .await?;
        let body = read_body(response, CHECKSUM_LIMIT)
            .await
            .map_err(|error| match error {
                LinkError::Limit => LinkError::ChecksumMismatch,
                other => other,
            })?;
        let field = std::str::from_utf8(&body)
            .ok()
            .and_then(|text| text.split_whitespace().next())
            .filter(|field| field.len() == 64 && field.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or(LinkError::ChecksumMismatch)?;
        Ok(field.to_ascii_lowercase())
    }

    /// GET with the URL rule applied. HTTP status failures become the §2 codes.
    async fn send_get(
        &self,
        url: &str,
        timeout: Duration,
        not_found: LinkError,
    ) -> Result<reqwest::Response, LinkError> {
        self.send_get_with_raw(url, timeout, not_found, false).await
    }

    async fn send_get_with_raw(
        &self,
        url: &str,
        timeout: Duration,
        not_found: LinkError,
        raw: bool,
    ) -> Result<reqwest::Response, LinkError> {
        let parsed = Url::parse(url).map_err(|_| LinkError::DownloadFailed)?;
        if !(self.allowed)(&parsed) {
            return Err(LinkError::DownloadFailed);
        }
        let mut request = self.http.get(parsed);
        if raw {
            request = request.header(header::ACCEPT, "application/vnd.github.raw+json");
        }
        let response = request
            .timeout(timeout)
            .send()
            .await
            .map_err(|_| LinkError::DownloadFailed)?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let headers = response.headers();
        let rate_limited = headers
            .get("x-ratelimit-remaining")
            .is_some_and(|value| value.to_str().is_ok_and(|value| value == "0"))
            || headers.contains_key(header::RETRY_AFTER);
        Err(match status {
            StatusCode::NOT_FOUND => not_found,
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS if rate_limited => {
                LinkError::RateLimited
            }
            _ => LinkError::DownloadFailed,
        })
    }
}

/// The production allowlist. An explicit port is refused, so a host can't be reached on a second
/// service; `Url` drops the default HTTPS port, so `:443` is still allowed. Used for the first
/// request and every redirect.
fn is_github_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.host_str().is_some_and(|host| {
            host == "github.com"
                || host == "api.github.com"
                || host.ends_with(".githubusercontent.com")
        })
}

fn asset_url(release: &Release, name: &str) -> Option<String> {
    release
        .assets
        .iter()
        .find(|asset| asset.name == name)
        .map(|asset| asset.browser_download_url.clone())
}

fn unique_asset_url(release: &Release, name: &str) -> Result<String, LinkError> {
    let mut assets = release.assets.iter().filter(|asset| asset.name == name);
    let asset = assets.next().ok_or(LinkError::AssetMissing)?;
    if assets.next().is_some() {
        return Err(LinkError::AssetMissing);
    }
    Ok(asset.browser_download_url.clone())
}

/// `<package>-v<X.Y.Z>` exactly; returns the `X.Y.Z` part.
fn plain_version<'a>(tag: &'a str, package: &str) -> Option<&'a str> {
    let version = tag.strip_prefix(package)?.strip_prefix("-v")?;
    triplet(version).map(|_| version)
}

/// The numbers of a strict `X.Y.Z` version, or `None`.
pub(crate) fn triplet(version: &str) -> Option<(u64, u64, u64)> {
    let parts: Vec<&str> = version.split('.').collect();
    let [major, minor, patch] = parts.as_slice() else {
        return None;
    };
    Some((number(major)?, number(minor)?, number(patch)?))
}

fn number(part: &str) -> Option<u64> {
    let canonical = !part.is_empty()
        && part.bytes().all(|b| b.is_ascii_digit())
        && (part == "0" || !part.starts_with('0'));
    if canonical {
        part.parse().ok()
    } else {
        None
    }
}

/// The `rel="next"` target of the first page's `Link` header, if any.
fn next_page(headers: &header::HeaderMap) -> Option<String> {
    headers
        .get_all(header::LINK)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .find_map(|link| {
            let mut parts = link.split(';');
            let target = parts.next()?.trim().strip_prefix('<')?.strip_suffix('>')?;
            parts
                .any(|param| matches!(param.trim(), "rel=\"next\"" | "rel=next"))
                .then(|| target.to_owned())
        })
}

async fn read_body(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, LinkError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(LinkError::Limit);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| LinkError::DownloadFailed)?
    {
        if body.len() + chunk.len() > limit {
            return Err(LinkError::Limit);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn read_json<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
    limit: usize,
) -> Result<T, LinkError> {
    let body = read_body(response, limit).await?;
    serde_json::from_slice(&body).map_err(|_| LinkError::DownloadFailed)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn remove_partial(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// A new, unique download path in `dir`.
pub(crate) fn staging_path(dir: &Path) -> PathBuf {
    dir.join(format!(".link-{}.zip.part", uuid::Uuid::new_v4()))
}

/// A download file that is removed when the guard drops, so every path out of a request leaves
/// no partial or unpublished ZIP behind.
pub(crate) struct Staged(PathBuf);

impl Staged {
    pub(crate) fn new(dir: &Path) -> Self {
        Self(staging_path(dir))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        remove_partial(&self.0);
    }
}

#[cfg(test)]
impl LinkClient {
    /// Downloads into a fresh path in `dir`. `None` when cancelled.
    pub(crate) async fn download_into(
        &self,
        release: &ResolvedRelease,
        dir: &Path,
        cancel: &CancellationToken,
    ) -> Result<Option<PathBuf>, LinkError> {
        let path = staging_path(dir);
        Ok(self.download(release, &path, cancel).await?.then_some(path))
    }

    /// Plain HTTP and the given hosts only, for loopback test servers.
    pub(crate) fn for_test(api_base: &str, hosts: &[&str]) -> Self {
        let hosts: Vec<String> = hosts.iter().map(|host| (*host).to_owned()).collect();
        let rule: HostRule = Arc::new(move |url: &Url| {
            matches!(url.scheme(), "http" | "https")
                && url
                    .host_str()
                    .is_some_and(|host| hosts.iter().any(|allowed| allowed == host))
        });
        Self::build(api_base.to_owned(), rule).expect("test client builds")
    }
}

/// A loopback GitHub stand-in shared with the host tests in `lifecycle`.
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::Uri;
    use axum::response::{IntoResponse, Response};
    use axum::Router;
    use futures_util::{stream, StreamExt};
    use serde_json::{json, Value};
    use std::convert::Infallible;

    #[derive(Clone)]
    pub(crate) enum Payload {
        Bytes(Vec<u8>),
        /// More than the ZIP limit, streamed.
        Huge,
        /// One chunk, then never ends.
        Stall(Vec<u8>),
    }

    #[derive(Clone)]
    pub(crate) struct Reply {
        pub(crate) status: StatusCode,
        pub(crate) headers: Vec<(&'static str, String)>,
        pub(crate) payload: Payload,
    }

    impl Reply {
        pub(crate) fn ok(body: Vec<u8>) -> Self {
            Self {
                status: StatusCode::OK,
                headers: Vec::new(),
                payload: Payload::Bytes(body),
            }
        }

        pub(crate) fn json(value: Value) -> Self {
            Self::ok(value.to_string().into_bytes())
        }

        /// A 200 whose body starts with `first` and then never finishes.
        pub(crate) fn stalled(first: Vec<u8>) -> Self {
            Self {
                status: StatusCode::OK,
                headers: Vec::new(),
                payload: Payload::Stall(first),
            }
        }

        fn status(status: StatusCode, headers: Vec<(&'static str, String)>) -> Self {
            Self {
                status,
                headers,
                payload: Payload::Bytes(Vec::new()),
            }
        }
    }

    type Routes = Arc<Vec<(String, Reply)>>;

    /// Serves `build(base)` on a loopback port and returns the base URL.
    pub(crate) async fn serve(build: impl FnOnce(&str) -> Vec<(String, Reply)>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes: Routes = Arc::new(build(&base));
        let app = Router::new().fallback(handle).with_state(routes);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    async fn handle(State(routes): State<Routes>, uri: Uri) -> Response {
        let key = match uri.query() {
            Some(query) => format!("{}?{query}", uri.path()),
            None => uri.path().to_owned(),
        };
        let Some((_, reply)) = routes.iter().find(|(path, _)| *path == key) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let mut builder = Response::builder().status(reply.status);
        for (name, value) in &reply.headers {
            builder = builder.header(*name, value.as_str());
        }
        let body = match &reply.payload {
            Payload::Bytes(bytes) => Body::from(bytes.clone()),
            Payload::Huge => Body::from_stream(stream::iter(
                (0..129).map(|_| Ok::<_, Infallible>(vec![0u8; 1 << 20])),
            )),
            Payload::Stall(first) => Body::from_stream(
                stream::once({
                    let first = first.clone();
                    async move { Ok::<_, Infallible>(first) }
                })
                .chain(stream::pending::<Result<Vec<u8>, Infallible>>()),
            ),
        };
        builder.body(body).unwrap()
    }

    fn link() -> GitHubLink {
        parse("https://github.com/o/r#pkg").unwrap()
    }

    pub(crate) fn release_json(
        tag: &str,
        draft: bool,
        prerelease: bool,
        assets: &[(&str, String)],
    ) -> Value {
        let assets: Vec<Value> = assets
            .iter()
            .map(|(name, url)| json!({ "name": name, "browser_download_url": url }))
            .collect();
        json!({ "tag_name": tag, "draft": draft, "prerelease": prerelease, "assets": assets })
    }

    fn zip_asset(base: &str) -> Vec<(&'static str, String)> {
        vec![("pkg.zip", format!("{base}/dl/pkg.zip"))]
    }

    /// The routes of `owner/r`, a package `race`: one tagged release per `(tag, zip)`, each with
    /// `race.zip`. Pinned lookups, the newest listing and the downloads all answer.
    pub(crate) fn release_routes(
        base: &str,
        owner: &str,
        releases: &[(&str, Vec<u8>)],
    ) -> Vec<(String, Reply)> {
        let mut routes = Vec::new();
        let mut listed = Vec::new();
        for (tag, zip) in releases {
            let url = format!("{base}/dl/{owner}/{tag}/race.zip");
            let sig_url = format!("{base}/dl/{owner}/{tag}/race.zip.sig");
            let release = release_json(
                tag,
                false,
                false,
                &[("race.zip", url), ("race.zip.sig", sig_url)],
            );
            routes.push((
                format!("/repos/{owner}/r/releases/tags/{tag}"),
                Reply::json(release.clone()),
            ));
            routes.push((
                format!("/dl/{owner}/{tag}/race.zip"),
                Reply::ok(zip.clone()),
            ));
            routes.push((
                format!("/dl/{owner}/{tag}/race.zip.sig"),
                Reply::ok(test_signature(zip, 1).into_bytes()),
            ));
            routes.push((
                format!("/repos/{owner}/r/contents/cosign.pub?ref={tag}"),
                Reply::ok(test_public_key(1).into_bytes()),
            ));
            listed.push(release);
        }
        routes.push((
            format!("/repos/{owner}/r/releases?per_page=100"),
            Reply::json(Value::Array(listed)),
        ));
        routes
    }

    /// A plugin ZIP with a manifest and a main file. The reader takes only Deflate entries, so each
    /// file is one stored Deflate block.
    pub(crate) fn plugin_zip(id: &str, version: &str) -> Vec<u8> {
        plugin_zip_with_main(id, version, PLUGIN_MAIN)
    }

    pub(crate) const PLUGIN_MAIN: &str = r#"peppy.register({ views: { inbox: {
  render(ctx) { return { version: 1, root: { type: "text", text: "Inbox" } }; },
} } });"#;

    /// A plugin ZIP whose main file is `main`. Other content, such as the version, stays as given.
    pub(crate) fn plugin_zip_with_main(id: &str, version: &str, main: &str) -> Vec<u8> {
        let manifest = json!({
            "id": id, "name": "Race", "version": version, "apiVersion": 1, "main": "main.js",
            "permissions": [], "origins": [],
            "contributes": { "views": [{ "id": "inbox", "title": "Inbox" }] }
        })
        .to_string();
        plugin_zip_manifest(&manifest, main)
    }

    /// Deterministic keys exclusively for tests; never use these for real packages.
    pub(crate) fn test_public_key(seed: u8) -> String {
        use p256::pkcs8::{EncodePublicKey, LineEnding};
        let key = p256::ecdsa::SigningKey::from_bytes((&[seed; 32]).into()).unwrap();
        key.verifying_key()
            .to_public_key_pem(LineEnding::LF)
            .unwrap()
    }

    pub(crate) fn test_signature(bytes: &[u8], seed: u8) -> String {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use p256::ecdsa::{signature::Signer, Signature, SigningKey};
        let key = SigningKey::from_bytes((&[seed; 32]).into()).unwrap();
        let signature: Signature = key.sign(bytes);
        STANDARD.encode(signature.to_der().as_bytes())
    }

    pub(crate) fn plugin_zip_manifest(manifest: &str, main: &str) -> Vec<u8> {
        let files = [
            ("peppy-plugin.json", manifest.as_bytes().to_vec()),
            ("main.js", main.as_bytes().to_vec()),
        ];
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in &files {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let deflated = stored_deflate(data);
            let size = deflated.len() as u32;
            let plain = data.len() as u32;
            let name = name.as_bytes();
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&8u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0x21u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&plain.to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name);
            out.extend_from_slice(&deflated);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&8u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0x21u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&size.to_le_bytes());
            central.extend_from_slice(&plain.to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0u8; 12]);
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name);
        }
        let central_offset = out.len() as u32;
        let central_size = central.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&central_size.to_le_bytes());
        out.extend_from_slice(&central_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    /// One final stored block: a valid Deflate stream for data under 64 KiB.
    fn stored_deflate(data: &[u8]) -> Vec<u8> {
        let len = data.len() as u16;
        let mut out = vec![0x01];
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn client(base: &str) -> LinkClient {
        LinkClient::for_test(base, &["127.0.0.1"])
    }

    fn temp_is_empty(dir: &Path) -> bool {
        std::fs::read_dir(dir).unwrap().next().is_none()
    }

    #[tokio::test]
    async fn signing_metadata_uses_the_selected_tag() {
        let base = serve(|base| {
            vec![
                (
                    "/repos/o/r/releases/tags/pkg-v1.2.3".into(),
                    Reply::json(release_json(
                        "pkg-v1.2.3",
                        false,
                        false,
                        &[
                            ("pkg.zip", format!("{base}/dl/pkg.zip")),
                            ("pkg.zip.sig", format!("{base}/dl/pkg.zip.sig")),
                        ],
                    )),
                ),
                ("/dl/pkg.zip.sig".into(), Reply::ok(b"signature".to_vec())),
                (
                    "/repos/o/r/contents/cosign.pub?ref=pkg-v1.2.3".into(),
                    Reply::ok(b"public key".to_vec()),
                ),
            ]
        })
        .await;
        let client = client(&base);
        let release = client.resolve(&link(), Some("1.2.3")).await.unwrap();
        let metadata = client
            .signing_metadata(&link(), &release, true, &CancellationToken::new())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(metadata.signature, "signature");
        assert_eq!(metadata.publisher_pem.as_deref(), Some("public key"));
    }

    #[tokio::test]
    async fn signing_metadata_rejects_missing_duplicate_and_untrusted_assets() {
        for mode in ["missing", "duplicate", "host", "duplicate-zip"] {
            let base = serve(|base| {
                let mut assets = zip_asset(base);
                match mode {
                    "missing" => {}
                    "duplicate" => {
                        assets.push(("pkg.zip.sig", format!("{base}/sig")));
                        assets.push(("pkg.zip.sig", format!("{base}/other")));
                    }
                    "host" => assets.push(("pkg.zip.sig", "https://example.org/sig".into())),
                    _ => {
                        assets.push(("pkg.zip", format!("{base}/other")));
                        assets.push(("pkg.zip.sig", format!("{base}/sig")));
                    }
                }
                vec![(
                    "/repos/o/r/releases/tags/pkg-v1.2.3".into(),
                    Reply::json(release_json("pkg-v1.2.3", false, false, &assets)),
                )]
            })
            .await;
            let client = client(&base);
            let release = client.resolve(&link(), Some("1.2.3")).await.unwrap();
            let error = client
                .signing_metadata(&link(), &release, false, &CancellationToken::new())
                .await
                .unwrap_err();
            let expected = match mode {
                "host" => LinkError::DownloadFailed,
                "duplicate-zip" => LinkError::AssetMissing,
                _ => LinkError::SignatureMissing,
            };
            assert_eq!(error, expected, "{mode}");
        }
    }

    #[tokio::test]
    async fn unavailable_signature_asset_is_a_signature_error_and_keeps_rate_limits() {
        for (mode, expected) in [
            ("404", LinkError::SignatureMissing),
            ("limited", LinkError::RateLimited),
        ] {
            let base = serve(|base| {
                let release = release_json(
                    "pkg-v1.2.3",
                    false,
                    false,
                    &[
                        ("pkg.zip", format!("{base}/dl/pkg.zip")),
                        ("pkg.zip.sig", format!("{base}/sig")),
                    ],
                );
                let mut routes = vec![(
                    "/repos/o/r/releases/tags/pkg-v1.2.3".into(),
                    Reply::json(release),
                )];
                if mode == "limited" {
                    routes.push((
                        "/sig".into(),
                        Reply::status(
                            StatusCode::FORBIDDEN,
                            vec![("x-ratelimit-remaining", "0".to_owned())],
                        ),
                    ));
                }
                routes
            })
            .await;
            let client = client(&base);
            let release = client.resolve(&link(), Some("1.2.3")).await.unwrap();
            assert_eq!(
                client
                    .signing_metadata(&link(), &release, false, &CancellationToken::new())
                    .await
                    .unwrap_err(),
                expected,
                "{mode}"
            );
        }
    }

    #[test]
    fn signature_missing_has_a_stable_code() {
        assert_eq!(
            LinkError::SignatureMissing.code(),
            "plugin-release-signature-missing"
        );
    }

    #[tokio::test]
    async fn signing_text_is_bounded_utf8_and_cancellable() {
        for (body, expected) in [
            (vec![b'a'; SIGNATURE_LIMIT + 1], LinkError::Limit),
            (vec![0xff], LinkError::DownloadFailed),
        ] {
            let base = serve(|base| {
                vec![
                    (
                        "/repos/o/r/releases/tags/pkg-v1.2.3".into(),
                        Reply::json(release_json(
                            "pkg-v1.2.3",
                            false,
                            false,
                            &[
                                ("pkg.zip", format!("{base}/dl/pkg.zip")),
                                ("pkg.zip.sig", format!("{base}/sig")),
                            ],
                        )),
                    ),
                    ("/sig".into(), Reply::ok(body)),
                ]
            })
            .await;
            let client = client(&base);
            let release = client.resolve(&link(), Some("1.2.3")).await.unwrap();
            assert_eq!(
                client
                    .signing_metadata(&link(), &release, false, &CancellationToken::new())
                    .await
                    .unwrap_err(),
                expected
            );
        }
        let base = serve(|base| {
            vec![
                (
                    "/repos/o/r/releases/tags/pkg-v1.2.3".into(),
                    Reply::json(release_json(
                        "pkg-v1.2.3",
                        false,
                        false,
                        &[
                            ("pkg.zip", format!("{base}/dl/pkg.zip")),
                            ("pkg.zip.sig", format!("{base}/sig")),
                        ],
                    )),
                ),
                ("/sig".into(), Reply::stalled(b"partial".to_vec())),
            ]
        })
        .await;
        let client = client(&base);
        let release = client.resolve(&link(), Some("1.2.3")).await.unwrap();
        let cancel = CancellationToken::new();
        let source = link();
        let future = client.signing_metadata(&source, &release, false, &cancel);
        tokio::pin!(future);
        tokio::select! {
            result = &mut future => panic!("unexpected completion: {result:?}"),
            () = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
        cancel.cancel();
        assert_eq!(future.await.unwrap(), None);
    }

    #[tokio::test]
    async fn publisher_key_text_is_bounded_and_utf8() {
        for (body, expected) in [
            (vec![b'a'; PUBLIC_KEY_LIMIT + 1], LinkError::Limit),
            (vec![0xff], LinkError::DownloadFailed),
        ] {
            let base = serve(|base| {
                vec![
                    (
                        "/repos/o/r/releases/tags/pkg-v1.2.3".into(),
                        Reply::json(release_json(
                            "pkg-v1.2.3",
                            false,
                            false,
                            &[
                                ("pkg.zip", format!("{base}/dl/pkg.zip")),
                                ("pkg.zip.sig", format!("{base}/sig")),
                            ],
                        )),
                    ),
                    ("/sig".into(), Reply::ok(b"signature".to_vec())),
                    (
                        "/repos/o/r/contents/cosign.pub?ref=pkg-v1.2.3".into(),
                        Reply::ok(body),
                    ),
                ]
            })
            .await;
            let client = client(&base);
            let release = client.resolve(&link(), Some("1.2.3")).await.unwrap();
            assert_eq!(
                client
                    .signing_metadata(&link(), &release, true, &CancellationToken::new())
                    .await
                    .unwrap_err(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn resolves_a_pinned_version_by_tag() {
        let base = serve(|base| {
            let mut assets = zip_asset(base);
            assets.push(("pkg.zip.sha256", format!("{base}/dl/pkg.zip.sha256")));
            vec![(
                "/repos/o/r/releases/tags/pkg-v1.2.3".to_owned(),
                Reply::json(release_json("pkg-v1.2.3", false, false, &assets)),
            )]
        })
        .await;
        let release = client(&base).resolve(&link(), Some("1.2.3")).await.unwrap();
        assert_eq!(release.tag, "pkg-v1.2.3");
        assert_eq!(release.version, "1.2.3");
        assert_eq!(release.zip_url, format!("{base}/dl/pkg.zip"));
        assert_eq!(
            release.sha256_url,
            Some(format!("{base}/dl/pkg.zip.sha256"))
        );
    }

    #[tokio::test]
    async fn finds_the_newest_release_on_a_later_page() {
        let base = serve(|base| {
            let next = format!("<{base}/repos/o/r/releases?page=2>; rel=\"next\"");
            vec![
                (
                    "/repos/o/r/releases?per_page=100".to_owned(),
                    Reply {
                        status: StatusCode::OK,
                        headers: vec![("link", next)],
                        payload: Payload::Bytes(
                            json!([release_json("pkg-v1.0.0", false, false, &zip_asset(base))])
                                .to_string()
                                .into_bytes(),
                        ),
                    },
                ),
                (
                    "/repos/o/r/releases?page=2".to_owned(),
                    Reply::json(json!([release_json(
                        "pkg-v1.1.0",
                        false,
                        false,
                        &zip_asset(base)
                    )])),
                ),
            ]
        })
        .await;
        let release = client(&base).resolve(&link(), None).await.unwrap();
        assert_eq!(release.version, "1.1.0");
    }

    #[tokio::test]
    async fn ignores_drafts_prereleases_and_look_alike_tags() {
        let base = serve(|base| {
            let releases = json!([
                release_json("pkg-v9.0.0", true, false, &zip_asset(base)),
                release_json("pkg-v8.0.0", false, true, &zip_asset(base)),
                release_json("pkg-v7.0.0-beta.1", false, false, &zip_asset(base)),
                release_json("pkg-v7.0.0.1", false, false, &zip_asset(base)),
                release_json("pkg-v07.0.0", false, false, &zip_asset(base)),
                release_json("other-v6.0.0", false, false, &zip_asset(base)),
                release_json("pkg-v5.0.0", false, false, &zip_asset(base)),
            ]);
            vec![(
                "/repos/o/r/releases?per_page=100".to_owned(),
                Reply::json(releases),
            )]
        })
        .await;
        let release = client(&base).resolve(&link(), None).await.unwrap();
        assert_eq!(release.tag, "pkg-v5.0.0");
    }

    #[tokio::test]
    async fn reports_missing_release_asset_and_missing_tag() {
        let base = serve(|base| {
            vec![(
                "/repos/o/r/releases?per_page=100".to_owned(),
                Reply::json(json!([release_json(
                    "pkg-v2.0.0",
                    false,
                    false,
                    &[("pkg.zip.sha256", format!("{base}/x"))]
                )])),
            )]
        })
        .await;
        let client = client(&base);
        assert_eq!(
            client.resolve(&link(), None).await.unwrap_err(),
            LinkError::AssetMissing
        );
        assert_eq!(
            client.resolve(&link(), Some("9.9.9")).await.unwrap_err(),
            LinkError::ReleaseNotFound
        );
    }

    #[tokio::test]
    async fn downloads_and_verifies_the_checksum() {
        let data = b"zip-bytes".to_vec();
        let digest = hex(&Sha256::digest(&data));
        let payload = data.clone();
        let base = serve(move |_| {
            vec![
                ("/dl/pkg.zip".to_owned(), Reply::ok(payload)),
                (
                    "/dl/pkg.zip.sha256".to_owned(),
                    Reply::ok(format!("{digest}  pkg.zip\n").into_bytes()),
                ),
            ]
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let release = ResolvedRelease {
            tag: "pkg-v1.0.0".into(),
            version: "1.0.0".into(),
            zip_url: format!("{base}/dl/pkg.zip"),
            sha256_url: Some(format!("{base}/dl/pkg.zip.sha256")),
        };
        let path = client(&base)
            .download_into(&release, dir.path(), &CancellationToken::new())
            .await
            .unwrap()
            .expect("not cancelled");
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert_eq!(path.parent(), Some(dir.path()));
    }

    #[tokio::test]
    async fn checksum_mismatch_leaves_no_file() {
        let base = serve(|_| {
            vec![
                ("/dl/pkg.zip".to_owned(), Reply::ok(b"zip-bytes".to_vec())),
                (
                    "/dl/pkg.zip.sha256".to_owned(),
                    Reply::ok(format!("{}  pkg.zip\n", "0".repeat(64)).into_bytes()),
                ),
            ]
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let release = ResolvedRelease {
            tag: "pkg-v1.0.0".into(),
            version: "1.0.0".into(),
            zip_url: format!("{base}/dl/pkg.zip"),
            sha256_url: Some(format!("{base}/dl/pkg.zip.sha256")),
        };
        let error = client(&base)
            .download_into(&release, dir.path(), &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error, LinkError::ChecksumMismatch);
        assert!(temp_is_empty(dir.path()));
    }

    #[tokio::test]
    async fn oversized_download_is_a_limit_error_with_no_file() {
        let base = serve(|_| vec![("/dl/pkg.zip".to_owned(), huge_reply())]).await;
        let dir = tempfile::tempdir().unwrap();
        let release = ResolvedRelease {
            tag: "pkg-v1.0.0".into(),
            version: "1.0.0".into(),
            zip_url: format!("{base}/dl/pkg.zip"),
            sha256_url: None,
        };
        let error = client(&base)
            .download_into(&release, dir.path(), &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error, LinkError::Limit);
        assert_eq!(error.code(), "plugin-limit");
        assert!(temp_is_empty(dir.path()));
    }

    fn huge_reply() -> Reply {
        Reply {
            status: StatusCode::OK,
            headers: Vec::new(),
            payload: Payload::Huge,
        }
    }

    #[tokio::test]
    async fn redirect_off_the_allowlist_is_refused() {
        let base = serve(|_| {
            vec![(
                "/dl/pkg.zip".to_owned(),
                Reply::status(
                    StatusCode::FOUND,
                    vec![("location", "http://localhost:1/evil.zip".to_owned())],
                ),
            )]
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let release = ResolvedRelease {
            tag: "pkg-v1.0.0".into(),
            version: "1.0.0".into(),
            zip_url: format!("{base}/dl/pkg.zip"),
            sha256_url: None,
        };
        let error = client(&base)
            .download_into(&release, dir.path(), &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error, LinkError::DownloadFailed);
        assert!(temp_is_empty(dir.path()));
    }

    #[tokio::test]
    async fn rate_limited_responses_map_to_rate_limited() {
        let base = serve(|_| {
            vec![
                (
                    "/repos/o/r/releases?per_page=100".to_owned(),
                    Reply::status(
                        StatusCode::FORBIDDEN,
                        vec![("x-ratelimit-remaining", "0".to_owned())],
                    ),
                ),
                (
                    "/repos/o/r/releases/tags/pkg-v1.0.0".to_owned(),
                    Reply::status(
                        StatusCode::TOO_MANY_REQUESTS,
                        vec![("retry-after", "60".to_owned())],
                    ),
                ),
            ]
        })
        .await;
        let client = client(&base);
        assert_eq!(
            client.resolve(&link(), None).await.unwrap_err(),
            LinkError::RateLimited
        );
        assert_eq!(
            client.resolve(&link(), Some("1.0.0")).await.unwrap_err(),
            LinkError::RateLimited
        );
    }

    #[tokio::test]
    async fn cancel_mid_download_leaves_no_file() {
        let base = serve(|_| {
            vec![(
                "/dl/pkg.zip".to_owned(),
                Reply {
                    status: StatusCode::OK,
                    headers: Vec::new(),
                    payload: Payload::Stall(vec![1u8; 1024]),
                },
            )]
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let release = ResolvedRelease {
            tag: "pkg-v1.0.0".into(),
            version: "1.0.0".into(),
            zip_url: format!("{base}/dl/pkg.zip"),
            sha256_url: None,
        };
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            trigger.cancel();
        });
        let outcome = client(&base)
            .download_into(&release, dir.path(), &cancel)
            .await
            .unwrap();
        assert_eq!(outcome, None);
        assert!(temp_is_empty(dir.path()));
    }

    #[tokio::test]
    async fn a_download_cancelled_before_it_starts_creates_no_file() {
        let base = serve(|_| Vec::new()).await;
        let dir = tempfile::tempdir().unwrap();
        let release = ResolvedRelease {
            tag: "pkg-v1.0.0".into(),
            version: "1.0.0".into(),
            zip_url: format!("{base}/dl/pkg.zip"),
            sha256_url: None,
        };
        let cancel = CancellationToken::new();
        cancel.cancel();
        let path = staging_path(dir.path());
        assert!(!client(&base)
            .download(&release, &path, &cancel)
            .await
            .unwrap());
        assert!(!path.exists(), "no file is created for a cancelled request");
    }

    #[test]
    fn a_staged_file_is_removed_when_its_guard_drops() {
        let dir = tempfile::tempdir().unwrap();
        let staged = Staged::new(dir.path());
        std::fs::write(staged.path(), b"partial").unwrap();
        let path = staged.path().to_path_buf();
        drop(staged);
        assert!(!path.exists());
    }

    #[test]
    fn version_components_use_the_full_semver_integer_range() {
        assert_eq!(triplet("1234567890.0.0"), Some((1_234_567_890, 0, 0)));
        assert_eq!(triplet("18446744073709551615.0.0"), Some((u64::MAX, 0, 0)));
        assert_eq!(
            triplet("18446744073709551616.0.0"),
            None,
            "beyond u64 is refused"
        );
    }

    #[test]
    fn the_production_rule_refuses_an_explicit_port() {
        let allowed = |url: &str| is_github_url(&Url::parse(url).unwrap());
        assert!(allowed("https://github.com/o/r"));
        assert!(
            allowed("https://github.com:443/o/r"),
            "the default port is not explicit"
        );
        assert!(allowed("https://objects.githubusercontent.com/x"));
        assert!(!allowed("https://github.com:8443/o/r"));
        assert!(!allowed("https://api.github.com:4433/repos"));
        assert!(!allowed("https://objects.githubusercontent.com:8443/x"));
    }

    #[tokio::test]
    async fn a_production_client_refuses_an_explicit_port_on_its_first_request() {
        // The rule runs before any request is sent, so no network is used.
        let client = LinkClient::build(
            "https://api.github.com:8443".to_owned(),
            Arc::new(is_github_url),
        )
        .unwrap();
        let error = client.resolve(&link(), None).await.unwrap_err();
        assert_eq!(error, LinkError::DownloadFailed);
    }

    #[test]
    fn plugin_zip_reads_as_a_package() {
        let files = peppy_plugin_package::read_zip(&plugin_zip("com.example.race", "1.0.0"));
        assert_eq!(files.map(|files| files.len()).ok(), Some(2));
    }

    #[test]
    fn version_and_link_helpers_are_strict() {
        assert_eq!(plain_version("pkg-v1.10.0", "pkg"), Some("1.10.0"));
        assert_eq!(plain_version("pkg-v1.10", "pkg"), None);
        assert_eq!(plain_version("pkg-v01.0.0", "pkg"), None);
        assert_eq!(plain_version("pkg-v1.0.0-rc", "pkg"), None);
        assert_eq!(plain_version("pkg2-v1.0.0", "pkg"), None);
        assert!(is_github_url(
            &Url::parse("https://objects.githubusercontent.com/a").unwrap()
        ));
        assert!(!is_github_url(&Url::parse("http://github.com/a").unwrap()));
        assert!(!is_github_url(
            &Url::parse("https://evil.example/a").unwrap()
        ));
        assert!(!is_github_url(
            &Url::parse("https://github.com.evil.example/a").unwrap()
        ));
    }
}
