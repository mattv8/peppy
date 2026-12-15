use std::{env, fmt, net::SocketAddr, path::PathBuf, time::Duration};

use ipnet::IpNet;
use thiserror::Error;
use url::{Origin, Url};

use crate::web_client::WebClientConfig;

pub const DEFAULT_REPLAY_RETENTION_DAYS: u32 = 30;
const MAX_REPLAY_RETENTION_DAYS: u32 = 3650;

#[derive(Clone)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub database_url: String,
    /// Safe build identity exposed by the deployment health contract.
    pub release_identity: String,
    pub s3: Option<S3Config>,
    pub public_api_url: Option<Url>,
    pub vault_attachment_quota_bytes: i64,
    pub trusted_proxy_cidrs: Vec<IpNet>,
    /// Transport replay retention. Immutable snapshot records are retained separately.
    pub replay_retention: Duration,
    /// Fixed operator relay origin. The server never receives provider/manage credentials.
    pub relay_url: Option<Url>,
    /// Fixed private MCP worker endpoint and its separate control-token file.
    pub mcp_worker_url: Option<Url>,
    pub mcp_worker_token_file: Option<PathBuf>,
    /// Fixed private connector worker endpoint and its separate control-token file (0400).
    pub connector_worker_url: Option<Url>,
    pub connector_worker_token_file: Option<PathBuf>,
    pub web_client: Option<WebClientConfig>,
    /// Trusted browser live origin derived from the web-client configuration.
    pub web_live_trusted_origin: Option<Origin>,
}

impl fmt::Debug for Config {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Config")
            .field("bind_addr", &self.bind_addr)
            .field("database_url", &"[redacted]")
            .field("release_identity", &self.release_identity)
            .field("s3_configured", &self.s3.is_some())
            .field("public_api_url", &self.public_api_url)
            .field(
                "vault_attachment_quota_bytes",
                &self.vault_attachment_quota_bytes,
            )
            .field("trusted_proxy_cidrs", &self.trusted_proxy_cidrs)
            .field("replay_retention", &self.replay_retention)
            .field("relay_configured", &self.relay_url.is_some())
            .field("web_client_configured", &self.web_client.is_some())
            .finish()
    }
}

/// Size of the storage contract proved before the server serves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum S3StartupContract {
    /// 20 MiB object with a ranged read from a non-first chunk; required for stores that encrypt
    /// per chunk, such as SeaweedFS filer chunk encryption.
    #[default]
    Full,
    /// 256 KiB object; only for stores whose encryption is not chunk-scoped. Never use it with
    /// SeaweedFS filer chunk encryption. `storage-check` still proves the full contract.
    Quick,
}

#[derive(Clone)]
pub struct S3Config {
    pub endpoint: Url,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    /// S3-compatible providers such as B2 require their configured signing region.
    pub signing_region: String,
    /// The deployment operator has already created the bucket.
    pub precreated_bucket: bool,
    pub readiness_timeout: Duration,
    pub startup_contract: S3StartupContract,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0} is required")]
    Missing(&'static str),
    #[error("invalid {name}: {message}")]
    Invalid { name: &'static str, message: String },
    #[error("BIND_ADDR must be loopback outside a container")]
    UnsafeBind,
    #[error("{name} must be an external HTTP(S) URL, not an internal service URL")]
    InternalPublicUrl { name: &'static str },
    #[error("{name} must use HTTPS when PEPPY_ENV=production")]
    InsecureProductionUrl { name: &'static str },
    #[error("S3_INTERNAL_ENDPOINT, S3_ACCESS_KEY, and S3_SECRET_KEY must be configured together")]
    IncompleteS3,
    #[error("PEPPY_MCP_WORKER_URL and PEPPY_MCP_WORKER_TOKEN_FILE must be configured together")]
    IncompleteMcpWorker,
    #[error(
        "PEPPY_CONNECTOR_WORKER_URL and PEPPY_CONNECTOR_WORKER_TOKEN_FILE must be configured together"
    )]
    IncompleteConnectorWorker,
    #[error("S3_INTERNAL_ENDPOINT must be an origin without a path, query, or fragment")]
    S3EndpointMustBeOrigin,
    #[error("{name} contains characters unsafe for the SeaweedFS JSON configuration")]
    UnsafeS3Credential { name: &'static str },
    #[error("S3_BUCKET must be 3-63 lowercase DNS-compatible characters")]
    InvalidS3Bucket,
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_get(|name| env::var(name).ok())
    }

    /// Parses the configuration from `get`, which returns a variable's value by name.
    /// Embedding servers use it to hide variables they don't support before parsing.
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let bind_addr = get("BIND_ADDR").unwrap_or_else(|| "127.0.0.1:8080".into());
        let bind_addr = bind_addr
            .parse::<SocketAddr>()
            .map_err(|source| ConfigError::Invalid {
                name: "BIND_ADDR",
                message: source.to_string(),
            })?;
        if !bind_addr.ip().is_loopback() && get("RUNNING_IN_CONTAINER").as_deref() != Some("1") {
            return Err(ConfigError::UnsafeBind);
        }

        let database_url = required(&get, "DATABASE_URL")?;
        let release_identity = get("PEPPY_RELEASE_ID").unwrap_or_else(|| "unknown".into());
        if release_identity.is_empty()
            || release_identity.len() > 128
            || !release_identity.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':')
            })
        {
            return Err(ConfigError::Invalid {
                name: "PEPPY_RELEASE_ID",
                message: "must be a non-empty safe release identifier".into(),
            });
        }
        let production = get("PEPPY_ENV").as_deref() == Some("production");
        let public_api_url = public_url(&get, "PUBLIC_API_URL", production)?;
        let vault_attachment_quota_bytes = get("VAULT_ATTACHMENT_QUOTA_BYTES")
            .map(|value| {
                value.parse::<i64>().map_err(|source| ConfigError::Invalid {
                    name: "VAULT_ATTACHMENT_QUOTA_BYTES",
                    message: source.to_string(),
                })
            })
            .transpose()?
            .unwrap_or(512 * 1024 * 1024);
        if vault_attachment_quota_bytes < 1 {
            return Err(ConfigError::Invalid {
                name: "VAULT_ATTACHMENT_QUOTA_BYTES",
                message: "must be positive".into(),
            });
        }
        let replay_retention_days = get("PEPPY_REPLAY_RETENTION_DAYS")
            .map(|value| {
                value.parse::<u32>().map_err(|source| ConfigError::Invalid {
                    name: "PEPPY_REPLAY_RETENTION_DAYS",
                    message: source.to_string(),
                })
            })
            .transpose()?
            .unwrap_or(DEFAULT_REPLAY_RETENTION_DAYS);
        if !(1..=MAX_REPLAY_RETENTION_DAYS).contains(&replay_retention_days) {
            return Err(ConfigError::Invalid {
                name: "PEPPY_REPLAY_RETENTION_DAYS",
                message: format!("must be between 1 and {MAX_REPLAY_RETENTION_DAYS}"),
            });
        }
        let replay_retention = Duration::from_secs(u64::from(replay_retention_days) * 86_400);
        let relay_url = relay_url(&get, production)?;
        let (mcp_worker_url, mcp_worker_token_file) = match (
            get("PEPPY_MCP_WORKER_URL").filter(|value| !value.is_empty()),
            get("PEPPY_MCP_WORKER_TOKEN_FILE").filter(|value| !value.is_empty()),
        ) {
            (None, None) => (None, None),
            (Some(url), Some(token_file)) => {
                let url = url.parse::<Url>().map_err(|source| ConfigError::Invalid {
                    name: "PEPPY_MCP_WORKER_URL",
                    message: source.to_string(),
                })?;
                if !matches!(url.scheme(), "http" | "https")
                    || url.path() != "/"
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    return Err(ConfigError::Invalid {
                        name: "PEPPY_MCP_WORKER_URL",
                        message: "must be an HTTP(S) origin".into(),
                    });
                }
                (Some(url), Some(PathBuf::from(token_file)))
            }
            _ => return Err(ConfigError::IncompleteMcpWorker),
        };
        let (connector_worker_url, connector_worker_token_file) = match (
            get("PEPPY_CONNECTOR_WORKER_URL").filter(|value| !value.is_empty()),
            get("PEPPY_CONNECTOR_WORKER_TOKEN_FILE").filter(|value| !value.is_empty()),
        ) {
            (None, None) => (None, None),
            (Some(url), Some(token_file)) => {
                let url = url.parse::<Url>().map_err(|source| ConfigError::Invalid {
                    name: "PEPPY_CONNECTOR_WORKER_URL",
                    message: source.to_string(),
                })?;
                if !matches!(url.scheme(), "http" | "https")
                    || url.path() != "/"
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    return Err(ConfigError::Invalid {
                        name: "PEPPY_CONNECTOR_WORKER_URL",
                        message: "must be an HTTP(S) origin".into(),
                    });
                }
                let internal_host =
                    get("PEPPY_CONNECTOR_WORKER_INTERNAL_HOST").filter(|value| !value.is_empty());
                if production
                    && url.scheme() != "https"
                    && !is_private_worker_host(&url, internal_host.as_deref())
                {
                    return Err(ConfigError::InsecureProductionUrl {
                        name: "PEPPY_CONNECTOR_WORKER_URL",
                    });
                }
                (Some(url), Some(PathBuf::from(token_file)))
            }
            _ => return Err(ConfigError::IncompleteConnectorWorker),
        };
        let web_client = web_client_config(&get, public_api_url.as_ref())?;
        let web_live_trusted_origin = web_client
            .as_ref()
            .and_then(WebClientConfig::browser_origin);
        let trusted_proxy_cidrs = get("TRUSTED_PROXY_CIDRS")
            .unwrap_or_default()
            .split(',')
            .filter(|value| !value.is_empty())
            .map(|value| {
                value
                    .parse()
                    .map_err(|source: ipnet::AddrParseError| ConfigError::Invalid {
                        name: "TRUSTED_PROXY_CIDRS",
                        message: source.to_string(),
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;

        let endpoint = get("S3_INTERNAL_ENDPOINT");
        let access_key = get("S3_ACCESS_KEY");
        let secret_key = get("S3_SECRET_KEY");
        let bucket = get("S3_BUCKET");
        let s3 = match (endpoint, access_key, secret_key) {
            (None, None, None) => None,
            (Some(endpoint), Some(access_key), Some(secret_key))
                if !access_key.is_empty() && !secret_key.is_empty() =>
            {
                Some(S3Config {
                    endpoint: endpoint.parse().map_err(|source: url::ParseError| {
                        ConfigError::Invalid {
                            name: "S3_INTERNAL_ENDPOINT",
                            message: source.to_string(),
                        }
                    })?,
                    bucket: bucket.ok_or(ConfigError::Missing("S3_BUCKET"))?,
                    access_key,
                    secret_key,
                    signing_region: get("S3_SIGNING_REGION")
                        .filter(|value| !value.is_empty())
                        .unwrap_or_else(|| "us-east-1".into()),
                    precreated_bucket: bool_env(&get, "S3_PRECREATED_BUCKET")?,
                    readiness_timeout: Duration::from_secs(2),
                    startup_contract: match get("S3_STARTUP_CONTRACT").as_deref() {
                        None | Some("") | Some("full") => S3StartupContract::Full,
                        Some("quick") => S3StartupContract::Quick,
                        Some(_) => {
                            return Err(ConfigError::Invalid {
                                name: "S3_STARTUP_CONTRACT",
                                message: "must be full or quick".into(),
                            });
                        }
                    },
                })
            }
            _ => return Err(ConfigError::IncompleteS3),
        };

        if let Some(s3) = &s3 {
            if s3.endpoint.path() != "/"
                || s3.endpoint.query().is_some()
                || s3.endpoint.fragment().is_some()
            {
                return Err(ConfigError::S3EndpointMustBeOrigin);
            }
            if !(3..=63).contains(&s3.bucket.len())
                || !s3
                    .bucket
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                || s3.bucket.starts_with('-')
                || s3.bucket.ends_with('-')
            {
                return Err(ConfigError::InvalidS3Bucket);
            }
            for (name, value) in [
                ("S3_ACCESS_KEY", &s3.access_key),
                ("S3_SECRET_KEY", &s3.secret_key),
            ] {
                if !value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                {
                    return Err(ConfigError::UnsafeS3Credential { name });
                }
            }
        }

        Ok(Self {
            bind_addr,
            database_url,
            release_identity,
            s3,
            public_api_url,
            vault_attachment_quota_bytes,
            trusted_proxy_cidrs,
            replay_retention,
            relay_url,
            mcp_worker_url,
            mcp_worker_token_file,
            connector_worker_url,
            connector_worker_token_file,
            web_client,
            web_live_trusted_origin,
        })
    }
}

fn web_client_config(
    get: &impl Fn(&str) -> Option<String>,
    public_api_url: Option<&Url>,
) -> Result<Option<WebClientConfig>, ConfigError> {
    let root = bool_env(get, "PEPPY_WEB_CLIENT_ROOT")?;
    let host = get("PEPPY_WEB_CLIENT_HOST").filter(|value| !value.is_empty());
    let asset_dir = get("PEPPY_WEB_CLIENT_DIR").filter(|value| !value.is_empty());
    let account_url = get("PEPPY_WEB_CLIENT_ACCOUNT_URL").filter(|value| !value.is_empty());
    let diagnostics_url = get("PEPPY_DIAGNOSTICS_INGEST_URL")
        .filter(|value| !value.is_empty())
        .map(|value| {
            // `Url::parse` silently strips tabs and newlines, so reject them in the raw value.
            if value
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
            {
                return Err(ConfigError::Invalid {
                    name: "PEPPY_DIAGNOSTICS_INGEST_URL",
                    message: "must not contain whitespace or control characters".into(),
                });
            }
            value.parse::<Url>().map_err(|error| ConfigError::Invalid {
                name: "PEPPY_DIAGNOSTICS_INGEST_URL",
                message: error.to_string(),
            })
        })
        .transpose()?;
    if root {
        if host.is_some() {
            return Err(ConfigError::Invalid {
                name: "PEPPY_WEB_CLIENT_ROOT",
                message: "cannot be enabled with PEPPY_WEB_CLIENT_HOST".into(),
            });
        }
        let asset_dir = asset_dir.ok_or_else(|| ConfigError::Invalid {
            name: "PEPPY_WEB_CLIENT_ROOT",
            message: "requires PEPPY_WEB_CLIENT_DIR".into(),
        })?;
        let api_origin = public_api_url.ok_or(ConfigError::Missing("PUBLIC_API_URL"))?;
        let config = WebClientConfig::for_all_hosts(PathBuf::from(asset_dir), api_origin.clone())
            .map_err(|message| ConfigError::Invalid {
            name: "PEPPY_WEB_CLIENT_ROOT",
            message,
        })?;
        let config = match account_url {
            Some(account_url) => parse_account_url(config, account_url)?,
            None => config,
        };
        return diagnostics_config(config, diagnostics_url).map(Some);
    }
    let (host, asset_dir) = match (host, asset_dir) {
        // Images may provide a harmless default asset directory. Dedicated-host
        // hosting remains opt-in when root mode is disabled.
        (None, _) => return Ok(None),
        (Some(host), Some(asset_dir)) => (host, asset_dir),
        _ => {
            return Err(ConfigError::Invalid {
                name: "PEPPY_WEB_CLIENT_HOST",
                message:
                    "PEPPY_WEB_CLIENT_HOST and PEPPY_WEB_CLIENT_DIR must be configured together"
                        .into(),
            });
        }
    };
    let api_origin = public_api_url.ok_or(ConfigError::Missing("PUBLIC_API_URL"))?;
    let config = WebClientConfig::new(host, PathBuf::from(asset_dir), api_origin.clone()).map_err(
        |message| ConfigError::Invalid {
            name: "PEPPY_WEB_CLIENT_HOST",
            message,
        },
    )?;
    let config = match account_url {
        Some(account_url) => parse_account_url(config, account_url)?,
        None => config,
    };
    diagnostics_config(config, diagnostics_url).map(Some)
}

fn diagnostics_config(
    config: WebClientConfig,
    url: Option<Url>,
) -> Result<WebClientConfig, ConfigError> {
    config
        .with_diagnostics_ingest_url(url)
        .map_err(|message| ConfigError::Invalid {
            name: "PEPPY_DIAGNOSTICS_INGEST_URL",
            message,
        })
}

#[cfg(test)]
mod diagnostics_url_tests {
    use super::*;

    #[test]
    fn rejects_invalid_diagnostics_urls() {
        let config = || {
            WebClientConfig::new(
                "app.example.com".into(),
                std::env::temp_dir(),
                Url::parse("https://api.example.com").unwrap(),
            )
            .unwrap()
        };
        for value in [
            "http://diagnostics.example.com",
            "https://user@diagnostics.example.com",
            "https://diagnostics.example.com/?query",
            "https://diagnostics.example.com/#fragment",
        ] {
            assert!(matches!(
                diagnostics_config(config(), Some(value.parse().unwrap())),
                Err(ConfigError::Invalid {
                    name: "PEPPY_DIAGNOSTICS_INGEST_URL",
                    ..
                })
            ));
        }
    }

    #[test]
    fn rejects_raw_whitespace_control_and_ipv6_diagnostics_urls() {
        let origin = Url::parse("https://api.example.com").unwrap();
        for value in [
            "https://diagnostics\t.example.com",
            "https://diagnostics.example.com\n",
            " https://diagnostics.example.com",
            "https://[2001:db8::1]",
        ] {
            let get = |name: &str| match name {
                "PEPPY_WEB_CLIENT_ROOT" => Some("true".to_owned()),
                "PEPPY_WEB_CLIENT_DIR" => Some(std::env::temp_dir().to_string_lossy().into_owned()),
                "PEPPY_DIAGNOSTICS_INGEST_URL" => Some(value.to_owned()),
                _ => None,
            };
            assert!(
                matches!(
                    web_client_config(&get, Some(&origin)),
                    Err(ConfigError::Invalid {
                        name: "PEPPY_DIAGNOSTICS_INGEST_URL",
                        ..
                    })
                ),
                "accepted {value:?}"
            );
        }
    }

    #[test]
    fn unset_and_empty_diagnostics_urls_are_none() {
        let origin = Url::parse("https://api.example.com").unwrap();
        for value in [None, Some("")] {
            let get = |name: &str| match name {
                "PEPPY_WEB_CLIENT_ROOT" => Some("true".to_owned()),
                "PEPPY_WEB_CLIENT_DIR" => Some(std::env::temp_dir().to_string_lossy().into_owned()),
                "PEPPY_DIAGNOSTICS_INGEST_URL" => value.map(str::to_owned),
                _ => None,
            };
            let config = web_client_config(&get, Some(&origin)).unwrap().unwrap();
            assert!(config.diagnostics_ingest_url().is_none());
        }
    }

    #[test]
    fn reads_diagnostics_url_from_environment_configuration() {
        let origin = Url::parse("https://api.example.com").unwrap();
        let get = |name: &str| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("true".to_owned()),
            "PEPPY_WEB_CLIENT_DIR" => Some(std::env::temp_dir().to_string_lossy().into_owned()),
            "PEPPY_DIAGNOSTICS_INGEST_URL" => Some("https://diagnostics.example.com".to_owned()),
            _ => None,
        };
        let config = web_client_config(&get, Some(&origin)).unwrap().unwrap();
        assert_eq!(
            config.diagnostics_ingest_url().unwrap().as_str(),
            "https://diagnostics.example.com/"
        );
    }

    #[tokio::test]
    async fn unset_and_empty_diagnostics_urls_are_equivalent() {
        use tower::ServiceExt;
        let origin = Url::parse("https://api.example.com").unwrap();
        let mut original_policy = None;
        for value in [None, Some("")] {
            let get = |name: &str| match name {
                "PEPPY_WEB_CLIENT_ROOT" => Some("true".to_owned()),
                "PEPPY_WEB_CLIENT_DIR" => Some(std::env::temp_dir().to_string_lossy().into_owned()),
                "PEPPY_DIAGNOSTICS_INGEST_URL" => value.map(str::to_owned),
                _ => None,
            };
            let config = web_client_config(&get, Some(&origin)).unwrap().unwrap();
            assert!(config.diagnostics_ingest_url().is_none());
            let response = crate::web_client::wrap(axum::Router::new(), config)
                .oneshot(
                    axum::http::Request::builder()
                        .uri("/web/config.json")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let policy = response.headers()[axum::http::header::CONTENT_SECURITY_POLICY].clone();
            if let Some(expected) = &original_policy {
                assert_eq!(&policy, expected);
            } else {
                original_policy = Some(policy);
            }
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert!(body.get("diagnosticsIngestUrl").is_none());
        }
    }
}

fn parse_account_url(
    config: WebClientConfig,
    account_url: String,
) -> Result<WebClientConfig, ConfigError> {
    config
        .with_account_url(account_url.parse().map_err(|source: url::ParseError| {
            ConfigError::Invalid {
                name: "PEPPY_WEB_CLIENT_ACCOUNT_URL",
                message: source.to_string(),
            }
        })?)
        .map_err(|message| ConfigError::Invalid {
            name: "PEPPY_WEB_CLIENT_ACCOUNT_URL",
            message,
        })
}

fn required(
    get: &impl Fn(&str) -> Option<String>,
    name: &'static str,
) -> Result<String, ConfigError> {
    get(name)
        .filter(|value| !value.is_empty())
        .ok_or(ConfigError::Missing(name))
}

fn bool_env(
    get: &impl Fn(&str) -> Option<String>,
    name: &'static str,
) -> Result<bool, ConfigError> {
    match get(name).as_deref().unwrap_or("false") {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        value => Err(ConfigError::Invalid {
            name,
            message: format!("expected true or false, got {value:?}"),
        }),
    }
}

fn public_url(
    get: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    production: bool,
) -> Result<Option<Url>, ConfigError> {
    let Some(value) = get(name).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let url: Url = value
        .parse()
        .map_err(|source: url::ParseError| ConfigError::Invalid {
            name,
            message: source.to_string(),
        })?;
    let host = url.host_str().unwrap_or_default();
    if !matches!(url.scheme(), "http" | "https")
        || host.ends_with(".internal")
        || matches!(host, "api" | "migrate" | "postgres" | "seaweedfs")
    {
        return Err(ConfigError::InternalPublicUrl { name });
    }
    if production && url.scheme() != "https" {
        return Err(ConfigError::InsecureProductionUrl { name });
    }
    Ok(Some(url))
}

/// Worker hosts that may use plaintext HTTP even in production: loopback, whose traffic never
/// leaves the machine, and the one internal service name the operator declares in
/// `PEPPY_CONNECTOR_WORKER_INTERNAL_HOST` (the compose overlay sets `connector`, on an internal-only
/// network). Hostname shape alone proves nothing about locality, so every other origin must use
/// HTTPS there, and the control token is never sent in clear across a network.
fn is_private_worker_host(url: &Url, internal_host: Option<&str>) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        Some(url::Host::Domain(domain)) => {
            domain.eq_ignore_ascii_case("localhost")
                || internal_host.is_some_and(|host| domain.eq_ignore_ascii_case(host))
        }
        None => false,
    }
}

/// Relay paths are optional operator-configured prefixes, but credentials and
/// query parameters must never influence a fixed relay destination.
fn relay_url(
    get: &impl Fn(&str) -> Option<String>,
    production: bool,
) -> Result<Option<Url>, ConfigError> {
    let url = public_url(get, "PEPPY_RELAY_URL", production)?;
    if let Some(url) = &url
        && (url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some())
    {
        return Err(ConfigError::Invalid {
            name: "PEPPY_RELAY_URL",
            message: "must not contain credentials, query, or fragment".into(),
        });
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(name: &str) -> Option<String> {
        match name {
            "DATABASE_URL" => Some("postgres://peppy:secret@localhost/peppy".into()),
            _ => None,
        }
    }

    #[test]
    fn live_origin_uses_dedicated_web_client_host() {
        let assets = tempfile::tempdir().unwrap();
        let config = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_HOST" => Some("app.example.com".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            "PUBLIC_API_URL" => Some("https://api.example.com".into()),
            _ => base(name),
        })
        .unwrap();
        assert_eq!(
            config.web_live_trusted_origin,
            Some(Url::parse("https://app.example.com").unwrap().origin())
        );
    }

    #[test]
    fn live_origin_uses_https_root_web_client_origin() {
        let assets = tempfile::tempdir().unwrap();
        let config = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("true".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            "PUBLIC_API_URL" => Some("https://peppy.example.com".into()),
            _ => base(name),
        })
        .unwrap();
        assert_eq!(
            config.web_live_trusted_origin,
            Some(Url::parse("https://peppy.example.com").unwrap().origin())
        );
    }

    #[test]
    fn live_origin_uses_the_normalized_dedicated_host() {
        let assets = tempfile::tempdir().unwrap();
        let config = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_HOST" => Some("App.Example.com.".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            "PUBLIC_API_URL" => Some("https://api.example.com".into()),
            _ => base(name),
        })
        .unwrap();
        assert_eq!(
            config.web_live_trusted_origin,
            Some(Url::parse("https://app.example.com").unwrap().origin())
        );
    }

    #[test]
    fn live_origin_keeps_the_root_port_with_an_account_url() {
        let assets = tempfile::tempdir().unwrap();
        let config = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("true".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            "PEPPY_WEB_CLIENT_ACCOUNT_URL" => Some("https://account.example.com/account".into()),
            "PUBLIC_API_URL" => Some("https://peppy.example.com:8443".into()),
            _ => base(name),
        })
        .unwrap();
        assert_eq!(
            config.web_live_trusted_origin,
            Some(
                Url::parse("https://peppy.example.com:8443")
                    .unwrap()
                    .origin()
            )
        );
    }

    #[test]
    fn live_origin_is_absent_for_http_root_and_missing_web_client() {
        let assets = tempfile::tempdir().unwrap();
        let config = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("true".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            "PUBLIC_API_URL" => Some("http://127.0.0.1:7000".into()),
            _ => base(name),
        })
        .unwrap();
        assert!(config.web_live_trusted_origin.is_none());
        assert!(
            Config::from_get(base)
                .unwrap()
                .web_live_trusted_origin
                .is_none()
        );
    }

    #[test]
    fn obsolete_live_origin_setting_is_ignored() {
        let assets = tempfile::tempdir().unwrap();
        for value in ["https://other.example.com", "http://x/"] {
            let config = Config::from_get(|name| match name {
                "PEPPY_WEB_CLIENT_ROOT" => Some("true".into()),
                "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
                "PUBLIC_API_URL" => Some("https://peppy.example.com".into()),
                "PEPPY_WEB_LIVE_TRUSTED_ORIGIN" => Some(value.into()),
                _ => base(name),
            })
            .unwrap();
            assert_eq!(
                config.web_live_trusted_origin,
                Some(Url::parse("https://peppy.example.com").unwrap().origin())
            );
            let config = Config::from_get(|name| match name {
                "PEPPY_WEB_LIVE_TRUSTED_ORIGIN" => Some(value.into()),
                _ => base(name),
            })
            .unwrap();
            assert!(config.web_live_trusted_origin.is_none());
        }
    }

    #[test]
    fn connector_worker_is_absent_unless_fully_configured() {
        let config = Config::from_get(base).unwrap();
        assert!(config.connector_worker_url.is_none());
        assert!(config.connector_worker_token_file.is_none());
        let error = Config::from_get(|name| match name {
            "PEPPY_CONNECTOR_WORKER_URL" => Some("http://127.0.0.1:9100/".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(error, ConfigError::IncompleteConnectorWorker));
    }

    #[test]
    fn connector_worker_url_must_be_an_origin() {
        for value in [
            "ftp://127.0.0.1:9100/",
            "http://127.0.0.1:9100/internal",
            "http://127.0.0.1:9100/?token=x",
        ] {
            let error = Config::from_get(|name| match name {
                "PEPPY_CONNECTOR_WORKER_URL" => Some(value.into()),
                "PEPPY_CONNECTOR_WORKER_TOKEN_FILE" => Some("/run/secrets/connector".into()),
                _ => base(name),
            })
            .unwrap_err();
            assert!(
                matches!(
                    error,
                    ConfigError::Invalid {
                        name: "PEPPY_CONNECTOR_WORKER_URL",
                        ..
                    }
                ),
                "{value}"
            );
        }
        let config = Config::from_get(|name| match name {
            "PEPPY_CONNECTOR_WORKER_URL" => Some("http://127.0.0.1:9100/".into()),
            "PEPPY_CONNECTOR_WORKER_TOKEN_FILE" => Some("/run/secrets/connector".into()),
            _ => base(name),
        })
        .unwrap();
        assert_eq!(
            config.connector_worker_url.unwrap().as_str(),
            "http://127.0.0.1:9100/"
        );
        assert_eq!(
            config.connector_worker_token_file,
            Some(PathBuf::from("/run/secrets/connector"))
        );
    }

    #[test]
    fn connector_worker_origin_requires_https_in_production_except_loopback() {
        let with_worker = |url: &'static str| {
            move |name: &str| match name {
                "PEPPY_ENV" => Some("production".into()),
                "PUBLIC_API_URL" => Some("https://example.test".into()),
                "PEPPY_CONNECTOR_WORKER_URL" => Some(url.into()),
                "PEPPY_CONNECTOR_WORKER_TOKEN_FILE" => Some("/run/secrets/connector".into()),
                _ => base(name),
            }
        };
        let error = Config::from_get(with_worker("http://192.0.2.1/")).unwrap_err();
        assert!(matches!(
            error,
            ConfigError::InsecureProductionUrl {
                name: "PEPPY_CONNECTOR_WORKER_URL"
            }
        ));
        let config = Config::from_get(with_worker("https://192.0.2.1/")).unwrap();
        assert!(config.connector_worker_url.is_some());
        let config = Config::from_get(with_worker("http://127.0.0.1:9100/")).unwrap();
        assert!(config.connector_worker_url.is_some());
        let config = Config::from_get(with_worker("http://localhost:9100/")).unwrap();
        assert!(config.connector_worker_url.is_some());
        let config = Config::from_get(with_worker("http://[::1]:9100/")).unwrap();
        assert!(config.connector_worker_url.is_some());
        // Hostname shape proves nothing about locality: a bare name may resolve anywhere through a
        // search domain, so it is refused unless the operator names it as the internal host.
        for routable in [
            "http://connector:8092/",
            "http://untrusted:8092/",
            "http://connector.example.test:8092/",
            "http://connector.:8092/",
        ] {
            let error = Config::from_get(with_worker(routable)).unwrap_err();
            assert!(
                matches!(error, ConfigError::InsecureProductionUrl { .. }),
                "{routable}"
            );
        }
        let with_internal_host = |url: &'static str| {
            move |name: &str| match name {
                "PEPPY_CONNECTOR_WORKER_INTERNAL_HOST" => Some("connector".into()),
                _ => with_worker(url)(name),
            }
        };
        let config = Config::from_get(with_internal_host("http://connector:8092/")).unwrap();
        assert!(config.connector_worker_url.is_some());
        for other in [
            "http://untrusted:8092/",
            "http://connector.example.test:8092/",
        ] {
            let error = Config::from_get(with_internal_host(other)).unwrap_err();
            assert!(
                matches!(error, ConfigError::InsecureProductionUrl { .. }),
                "{other}"
            );
        }
    }

    #[test]
    fn connector_worker_origin_may_be_plaintext_outside_production() {
        let config = Config::from_get(|name| match name {
            "PEPPY_CONNECTOR_WORKER_URL" => Some("http://192.0.2.1/".into()),
            "PEPPY_CONNECTOR_WORKER_TOKEN_FILE" => Some("/run/secrets/connector".into()),
            _ => base(name),
        })
        .unwrap();
        assert!(config.connector_worker_url.is_some());
    }

    #[test]
    fn rejects_wildcard_development_bind() {
        let error = Config::from_get(|name| {
            if name == "BIND_ADDR" {
                Some("0.0.0.0:8080".into())
            } else {
                base(name)
            }
        })
        .unwrap_err();
        assert!(matches!(error, ConfigError::UnsafeBind));
    }

    #[test]
    fn rejects_internal_public_url() {
        let error = Config::from_get(|name| {
            if name == "PUBLIC_API_URL" {
                Some("http://seaweedfs:8333".into())
            } else {
                base(name)
            }
        })
        .unwrap_err();
        assert!(matches!(error, ConfigError::InternalPublicUrl { .. }));
    }

    #[test]
    fn rejects_incomplete_s3_credentials() {
        let error = Config::from_get(|name| {
            if name == "S3_INTERNAL_ENDPOINT" {
                Some("http://localhost:8333".into())
            } else {
                base(name)
            }
        })
        .unwrap_err();
        assert!(matches!(error, ConfigError::IncompleteS3));
    }

    #[test]
    fn rejects_plaintext_production_origin() {
        let error = Config::from_get(|name| match name {
            "PEPPY_ENV" => Some("production".into()),
            "PUBLIC_API_URL" => Some("http://example.test".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(error, ConfigError::InsecureProductionUrl { .. }));
    }

    #[test]
    fn relay_url_allows_a_path_prefix_but_not_request_components() {
        let config = Config::from_get(|name| match name {
            "PEPPY_RELAY_URL" => Some("https://relay.example/prefix".into()),
            _ => base(name),
        })
        .unwrap();
        assert_eq!(config.relay_url.unwrap().path(), "/prefix");
        let error = Config::from_get(|name| match name {
            "PEPPY_RELAY_URL" => Some("https://relay.example/prefix?secret".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(
            error,
            ConfigError::Invalid {
                name: "PEPPY_RELAY_URL",
                ..
            }
        ));
    }

    #[test]
    fn replay_retention_defaults_to_thirty_days_and_rejects_zero() {
        let config = Config::from_get(base).unwrap();
        assert_eq!(config.replay_retention, Duration::from_secs(30 * 86_400));
        let config = Config::from_get(|name| match name {
            "PEPPY_REPLAY_RETENTION_DAYS" => Some("7".into()),
            _ => base(name),
        })
        .unwrap();
        assert_eq!(config.replay_retention, Duration::from_secs(7 * 86_400));
        let error = Config::from_get(|name| match name {
            "PEPPY_REPLAY_RETENTION_DAYS" => Some("0".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(
            error,
            ConfigError::Invalid {
                name: "PEPPY_REPLAY_RETENTION_DAYS",
                ..
            }
        ));
    }

    #[test]
    fn rejects_invalid_s3_startup_contract() {
        for value in ["invalid", "Quick", " quick", "quick ", "FULL"] {
            let result = Config::from_get(|name| match name {
                "S3_INTERNAL_ENDPOINT" => Some("http://localhost:8333".into()),
                "S3_ACCESS_KEY" | "S3_SECRET_KEY" => Some("safe_key-1".into()),
                "S3_BUCKET" => Some("peppy-private".into()),
                "S3_STARTUP_CONTRACT" => Some(value.into()),
                _ => base(name),
            });
            assert!(
                matches!(
                    result,
                    Err(ConfigError::Invalid {
                        name: "S3_STARTUP_CONTRACT",
                        ..
                    })
                ),
                "accepted invalid startup contract {value:?}"
            );
        }
    }

    #[test]
    fn parses_s3_startup_contract() {
        for (value, expected) in [
            (None, S3StartupContract::Full),
            (Some(""), S3StartupContract::Full),
            (Some("full"), S3StartupContract::Full),
            (Some("quick"), S3StartupContract::Quick),
        ] {
            let config = Config::from_get(|name| match name {
                "S3_INTERNAL_ENDPOINT" => Some("http://localhost:8333".into()),
                "S3_ACCESS_KEY" | "S3_SECRET_KEY" => Some("safe_key-1".into()),
                "S3_BUCKET" => Some("peppy-private".into()),
                "S3_STARTUP_CONTRACT" => value.map(str::to_owned),
                _ => base(name),
            })
            .unwrap();
            assert_eq!(config.s3.unwrap().startup_contract, expected);
        }
    }

    #[test]
    fn rejects_s3_endpoint_paths() {
        let error = Config::from_get(|name| match name {
            "S3_INTERNAL_ENDPOINT" => Some("http://localhost:8333/not-an-origin".into()),
            "S3_ACCESS_KEY" | "S3_SECRET_KEY" => Some("safe_key-1".into()),
            "S3_BUCKET" => Some("peppy-private".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(error, ConfigError::S3EndpointMustBeOrigin));
    }

    #[test]
    fn s3_signing_configuration_defaults_and_validates_precreated_bucket() {
        let config = Config::from_get(|name| match name {
            "S3_INTERNAL_ENDPOINT" => Some("http://localhost:8333".into()),
            "S3_ACCESS_KEY" | "S3_SECRET_KEY" => Some("safe_key-1".into()),
            "S3_BUCKET" => Some("peppy-private".into()),
            _ => base(name),
        })
        .unwrap();
        let s3 = config.s3.unwrap();
        assert_eq!(s3.signing_region, "us-east-1");
        assert!(!s3.precreated_bucket);

        let config = Config::from_get(|name| match name {
            "S3_INTERNAL_ENDPOINT" => Some("http://localhost:8333".into()),
            "S3_ACCESS_KEY" | "S3_SECRET_KEY" => Some("safe_key-1".into()),
            "S3_BUCKET" => Some("peppy-private".into()),
            "S3_SIGNING_REGION" => Some("us-west-004".into()),
            "S3_PRECREATED_BUCKET" => Some("true".into()),
            _ => base(name),
        })
        .unwrap();
        let s3 = config.s3.unwrap();
        assert_eq!(s3.signing_region, "us-west-004");
        assert!(s3.precreated_bucket);

        let error = Config::from_get(|name| match name {
            "S3_INTERNAL_ENDPOINT" => Some("http://localhost:8333".into()),
            "S3_ACCESS_KEY" | "S3_SECRET_KEY" => Some("safe_key-1".into()),
            "S3_BUCKET" => Some("peppy-private".into()),
            "S3_PRECREATED_BUCKET" => Some("sometimes".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(
            error,
            ConfigError::Invalid {
                name: "S3_PRECREATED_BUCKET",
                ..
            }
        ));
    }

    #[test]
    fn release_identity_is_safe_to_expose() {
        let config = Config::from_get(|name| match name {
            "PEPPY_RELEASE_ID" => Some("sha256:abc-123".into()),
            _ => base(name),
        })
        .unwrap();
        assert_eq!(config.release_identity, "sha256:abc-123");
        let error = Config::from_get(|name| match name {
            "PEPPY_RELEASE_ID" => Some("not safe/for headers".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(
            error,
            ConfigError::Invalid {
                name: "PEPPY_RELEASE_ID",
                ..
            }
        ));
    }

    #[test]
    fn web_client_configuration_is_optional_but_complete_when_enabled() {
        assert!(Config::from_get(base).unwrap().web_client.is_none());
        let assets = tempfile::tempdir().unwrap();
        let directory_only = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            _ => base(name),
        })
        .unwrap();
        assert!(directory_only.web_client.is_none());
        let account_url_without_host = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            "PEPPY_WEB_CLIENT_ACCOUNT_URL" => Some("https://account.example.test/account".into()),
            _ => base(name),
        })
        .unwrap();
        assert!(account_url_without_host.web_client.is_none());
        let missing_directory = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_HOST" => Some("app.example.test".into()),
            "PUBLIC_API_URL" => Some("https://api.example.test".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(
            missing_directory,
            ConfigError::Invalid {
                name: "PEPPY_WEB_CLIENT_HOST",
                ..
            }
        ));

        let missing_origin = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_HOST" => Some("app.example.test".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(
            missing_origin,
            ConfigError::Missing("PUBLIC_API_URL")
        ));
    }

    #[test]
    fn root_web_client_requires_assets_and_public_origin_and_conflicts_with_host() {
        let assets = tempfile::tempdir().unwrap();
        let configured = || {
            Config::from_get(|variable| match variable {
                "PEPPY_WEB_CLIENT_ROOT" => Some("true".into()),
                "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
                "PUBLIC_API_URL" => Some("http://localhost:7000/v1".into()),
                _ => base(variable),
            })
        };

        let config = configured().unwrap();
        let web_client = config.web_client.unwrap();
        assert!(web_client.serves_all_hosts());
        assert_eq!(web_client.api_origin.as_str(), "http://localhost:7000/");

        let ipv6 = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("true".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            "PUBLIC_API_URL" => Some("http://[::1]:7000/v1".into()),
            _ => base(name),
        })
        .unwrap()
        .web_client
        .unwrap();
        assert_eq!(ipv6.host, "[::1]");

        let config = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("true".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            "PUBLIC_API_URL" => Some("https://api.example.test:7443/v1".into()),
            "PEPPY_WEB_CLIENT_ACCOUNT_URL" => Some("https://account.example.test/account".into()),
            _ => base(name),
        })
        .unwrap();
        assert_eq!(
            config.web_client.unwrap().account_url.unwrap().as_str(),
            "https://account.example.test/account"
        );

        let error = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("true".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            "PUBLIC_API_URL" => Some("https://api.example.test:7443/v1".into()),
            "PEPPY_WEB_CLIENT_ACCOUNT_URL" => Some("https://api.example.test/account".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(
            error,
            ConfigError::Invalid {
                name: "PEPPY_WEB_CLIENT_ACCOUNT_URL",
                ..
            }
        ));

        let missing_directory = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("true".into()),
            "PUBLIC_API_URL" => Some("http://localhost:7000/v1".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(
            missing_directory,
            ConfigError::Invalid {
                name: "PEPPY_WEB_CLIENT_ROOT",
                ..
            }
        ));

        let missing_origin = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("true".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(
            missing_origin,
            ConfigError::Missing("PUBLIC_API_URL")
        ));

        let host_conflict = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("true".into()),
            "PEPPY_WEB_CLIENT_HOST" => Some("app.example.test".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            "PUBLIC_API_URL" => Some("http://localhost:7000/v1".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(
            host_conflict,
            ConfigError::Invalid {
                name: "PEPPY_WEB_CLIENT_ROOT",
                ..
            }
        ));

        let error = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("enabled".into()),
            _ => base(name),
        })
        .unwrap_err();
        assert!(matches!(
            error,
            ConfigError::Invalid {
                name: "PEPPY_WEB_CLIENT_ROOT",
                ..
            }
        ));

        let dedicated = Config::from_get(|name| match name {
            "PEPPY_WEB_CLIENT_ROOT" => Some("false".into()),
            "PEPPY_WEB_CLIENT_HOST" => Some("app.example.test".into()),
            "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
            "PUBLIC_API_URL" => Some("http://localhost:7000/v1".into()),
            _ => base(name),
        })
        .unwrap()
        .web_client
        .unwrap();
        assert!(!dedicated.serves_all_hosts());
        assert_eq!(dedicated.host, "app.example.test");
    }

    #[test]
    fn web_client_account_url_is_optional_and_must_be_safe_when_configured() {
        let assets = tempfile::tempdir().unwrap();
        let configured = |account_url: &str| {
            Config::from_get(|name| match name {
                "PEPPY_WEB_CLIENT_HOST" => Some("app.example.test".into()),
                "PEPPY_WEB_CLIENT_DIR" => Some(assets.path().display().to_string()),
                "PUBLIC_API_URL" => Some("https://api.example.test".into()),
                "PEPPY_WEB_CLIENT_ACCOUNT_URL" => Some(account_url.into()),
                _ => base(name),
            })
        };

        assert!(
            configured("")
                .unwrap()
                .web_client
                .unwrap()
                .account_url
                .is_none()
        );
        assert_eq!(
            configured("https://account.example.test/account")
                .unwrap()
                .web_client
                .unwrap()
                .account_url
                .unwrap()
                .as_str(),
            "https://account.example.test/account"
        );
        for account_url in [
            "http://account.example.test",
            "https://app.example.test/account",
            "https://account.example.test/?next=/",
        ] {
            assert!(matches!(
                configured(account_url),
                Err(ConfigError::Invalid {
                    name: "PEPPY_WEB_CLIENT_ACCOUNT_URL",
                    ..
                })
            ));
        }
    }
}
