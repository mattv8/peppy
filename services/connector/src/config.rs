use std::path::PathBuf;

use thiserror::Error;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerConfig {
    /// Fixed private API transport endpoint. Never selected by a caller.
    pub api_url: String,
    /// Canonical public origin used in the authenticated enrollment context.
    pub public_api_url: String,
    pub state_dir: PathBuf,
    pub key_file: PathBuf,
    pub worker_token_file: PathBuf,
    pub bind_addr: std::net::SocketAddr,
    /// Directory that holds the bridge's `bridge.sock`.
    pub socket_dir: PathBuf,
    /// Runtime directory where the per-handshake `boot-token` is written.
    pub token_dir: PathBuf,
    /// UID the bridge process runs as; the socket peer must match it.
    pub bridge_uid: u32,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("PUBLIC_API_URL must be a canonical HTTPS origin, or loopback HTTP for development")]
    InvalidPublicApiUrl,
    #[error("PEPPY_CONNECTOR_API_URL must be a canonical private HTTP(S) origin")]
    InvalidPrivateApiUrl,
    #[error("PEPPY_CONNECTOR_BIND_ADDR must be a socket address")]
    InvalidBindAddress,
    #[error("PEPPY_CONNECTOR_BRIDGE_UID must be a numeric UID")]
    InvalidBridgeUid,
    #[error("PEPPY_CONNECTOR_SOCKET_DIR must be an absolute path")]
    InvalidSocketDir,
    #[error("PEPPY_CONNECTOR_TOKEN_DIR must be an absolute path")]
    InvalidTokenDir,
}

impl WorkerConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_getter(|name| std::env::var(name).ok())
    }

    fn from_getter(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let public_api_url = get("PUBLIC_API_URL").ok_or(ConfigError::InvalidPublicApiUrl)?;
        let public_api_url = canonical_public_api_url(&public_api_url)?;
        let state_dir = get("PEPPY_CONNECTOR_STATE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/var/lib/peppy-connector"));
        let api_url = get("PEPPY_CONNECTOR_API_URL").ok_or(ConfigError::InvalidPrivateApiUrl)?;
        let api_url = canonical_private_api_url(&api_url)?;
        let key_file = get("PEPPY_CONNECTOR_KEY_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| state_dir.join("storage-key"));
        let worker_token_file = get("PEPPY_CONNECTOR_WORKER_TOKEN_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/run/peppy-connector/control-token"));
        let bind_addr = get("PEPPY_CONNECTOR_BIND_ADDR")
            .unwrap_or_else(|| "0.0.0.0:8092".into())
            .parse()
            .map_err(|_| ConfigError::InvalidBindAddress)?;
        let socket_dir = absolute_path(
            get("PEPPY_CONNECTOR_SOCKET_DIR"),
            "/run/peppy-connector/bridge",
            ConfigError::InvalidSocketDir,
        )?;
        let token_dir = absolute_path(
            get("PEPPY_CONNECTOR_TOKEN_DIR"),
            "/run/peppy-connector/runtime",
            ConfigError::InvalidTokenDir,
        )?;
        let bridge_uid = get("PEPPY_CONNECTOR_BRIDGE_UID")
            .ok_or(ConfigError::InvalidBridgeUid)?
            .parse()
            .map_err(|_| ConfigError::InvalidBridgeUid)?;
        Ok(Self {
            api_url,
            public_api_url,
            state_dir,
            key_file,
            worker_token_file,
            bind_addr,
            socket_dir,
            token_dir,
            bridge_uid,
        })
    }
}

fn absolute_path(
    value: Option<String>,
    default: &str,
    error: ConfigError,
) -> Result<PathBuf, ConfigError> {
    let path = PathBuf::from(value.unwrap_or_else(|| default.into()));
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(error)
    }
}

pub(crate) fn canonical_public_api_url(value: &str) -> Result<String, ConfigError> {
    let parsed = url::Url::parse(value).map_err(|_| ConfigError::InvalidPublicApiUrl)?;
    let loopback = match parsed.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    if (!matches!(parsed.scheme(), "https") && !(parsed.scheme() == "http" && loopback))
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(ConfigError::InvalidPublicApiUrl);
    }
    Ok(parsed.origin().ascii_serialization())
}

fn canonical_private_api_url(value: &str) -> Result<String, ConfigError> {
    let parsed = url::Url::parse(value).map_err(|_| ConfigError::InvalidPrivateApiUrl)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(ConfigError::InvalidPrivateApiUrl);
    }
    Ok(parsed.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_env(name: &str) -> Option<String> {
        match name {
            "PUBLIC_API_URL" => Some("https://api.example.test".into()),
            "PEPPY_CONNECTOR_API_URL" => Some("http://api:8080".into()),
            "PEPPY_CONNECTOR_BRIDGE_UID" => Some("501".into()),
            _ => None,
        }
    }

    #[test]
    fn public_api_url_matches_enrollment_origin_policy() {
        assert_eq!(
            canonical_public_api_url("https://api.example.test/").unwrap(),
            "https://api.example.test"
        );
        assert_eq!(
            canonical_public_api_url("http://localhost:8080").unwrap(),
            "http://localhost:8080"
        );
        for value in [
            "http://api.example.test",
            "https://user@api.example.test",
            "https://api.example.test/path",
            "https://api.example.test?query=1",
        ] {
            assert!(canonical_public_api_url(value).is_err(), "accepted {value}");
        }
    }

    #[test]
    fn private_api_url_allows_compose_http_but_not_request_components() {
        assert_eq!(
            canonical_private_api_url("http://api:8080/").unwrap(),
            "http://api:8080"
        );
        assert_eq!(
            canonical_private_api_url("https://api.example.test").unwrap(),
            "https://api.example.test"
        );
        for value in [
            "ftp://api:8080",
            "http://user@api:8080",
            "http://api:8080/path",
            "http://api:8080?query=1",
        ] {
            assert!(
                canonical_private_api_url(value).is_err(),
                "accepted {value}"
            );
        }
    }

    #[test]
    fn defaults_use_connector_paths_and_bridge_directories() {
        let config = WorkerConfig::from_getter(base_env).unwrap();
        assert_eq!(config.public_api_url, "https://api.example.test");
        assert_eq!(config.state_dir, PathBuf::from("/var/lib/peppy-connector"));
        assert_eq!(
            config.key_file,
            PathBuf::from("/var/lib/peppy-connector/storage-key")
        );
        assert_eq!(
            config.worker_token_file,
            PathBuf::from("/run/peppy-connector/control-token")
        );
        assert_eq!(config.bind_addr.to_string(), "0.0.0.0:8092");
        assert_eq!(
            config.socket_dir,
            PathBuf::from("/run/peppy-connector/bridge")
        );
        assert_eq!(
            config.token_dir,
            PathBuf::from("/run/peppy-connector/runtime")
        );
        assert_eq!(config.bridge_uid, 501);
    }

    #[test]
    fn explicit_bridge_paths_and_uid_are_read() {
        let config = WorkerConfig::from_getter(|name| match name {
            "PEPPY_CONNECTOR_SOCKET_DIR" => Some("/tmp/bridge".into()),
            "PEPPY_CONNECTOR_TOKEN_DIR" => Some("/tmp/runtime".into()),
            "PEPPY_CONNECTOR_WORKER_TOKEN_FILE" => Some("/tmp/control-token".into()),
            other => base_env(other),
        })
        .unwrap();
        assert_eq!(config.socket_dir, PathBuf::from("/tmp/bridge"));
        assert_eq!(config.token_dir, PathBuf::from("/tmp/runtime"));
        assert_eq!(
            config.worker_token_file,
            PathBuf::from("/tmp/control-token")
        );
    }

    #[test]
    fn bridge_uid_is_required_and_numeric() {
        let missing = WorkerConfig::from_getter(|name| match name {
            "PEPPY_CONNECTOR_BRIDGE_UID" => None,
            other => base_env(other),
        });
        assert!(matches!(missing, Err(ConfigError::InvalidBridgeUid)));
        let text = WorkerConfig::from_getter(|name| match name {
            "PEPPY_CONNECTOR_BRIDGE_UID" => Some("root".into()),
            other => base_env(other),
        });
        assert!(matches!(text, Err(ConfigError::InvalidBridgeUid)));
    }

    #[test]
    fn bridge_directories_must_be_absolute() {
        let relative = WorkerConfig::from_getter(|name| match name {
            "PEPPY_CONNECTOR_SOCKET_DIR" => Some("bridge".into()),
            other => base_env(other),
        });
        assert!(matches!(relative, Err(ConfigError::InvalidSocketDir)));
        let relative_token = WorkerConfig::from_getter(|name| match name {
            "PEPPY_CONNECTOR_TOKEN_DIR" => Some("runtime".into()),
            other => base_env(other),
        });
        assert!(matches!(relative_token, Err(ConfigError::InvalidTokenDir)));
    }
}
