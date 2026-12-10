//! Fixed-destination, content-free APNs and FCM HTTP v1 delivery adapters.

use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{Provider, ProviderError, PushProvider};

const APNS_URL: &str = "https://api.push.apple.com/3/device/";
const APNS_SANDBOX_URL: &str = "https://api.sandbox.push.apple.com/3/device/";
const FCM_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const FCM_API_URL: &str = "https://fcm.googleapis.com";
const FCM_SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct ConfiguredProvider {
    client: Client,
    apns: Option<ApnsConfig>,
    fcm: Option<FcmConfig>,
    fcm_priority: FcmPriority,
    fcm_endpoint: &'static str,
    apns_token: Arc<Mutex<Option<CachedToken>>>,
    fcm_token: Arc<Mutex<Option<CachedToken>>>,
}
#[derive(Clone)]
struct CachedToken {
    value: String,
    expires_at: SystemTime,
}

#[derive(Clone)]
struct ApnsConfig {
    team_id: String,
    key_id: String,
    bundle_id: String,
    key: Arc<String>,
    endpoint: &'static str,
    environment: &'static str,
}
#[derive(Clone)]
struct FcmConfig {
    project_id: String,
    client_email: String,
    private_key: Arc<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FcmPriority {
    Normal,
    High,
}

impl FcmPriority {
    fn from_environment() -> Result<Self, String> {
        Self::parse(std::env::var("PEPPY_RELAY_FCM_PRIORITY").ok().as_deref())
    }

    fn parse(value: Option<&str>) -> Result<Self, String> {
        match value {
            Some("normal") => Ok(Self::Normal),
            Some("high") | None => Ok(Self::High),
            _ => Err("PEPPY_RELAY_FCM_PRIORITY must be normal or high".into()),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::High => "high",
        }
    }
}

#[derive(Deserialize)]
struct FcmSecret {
    project_id: String,
    client_email: String,
    private_key: String,
}

impl ConfiguredProvider {
    /// Empty provider selections are intentionally rejected: the safe default is unconfigured.
    pub fn from_environment(selection: &str) -> Result<Self, String> {
        let fcm_priority = FcmPriority::from_environment()?;
        let selected: Vec<_> = selection
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if selected.is_empty() || selected.iter().any(|p| *p != "apns" && *p != "fcm") {
            return Err("PEPPY_RELAY_PROVIDER must be unconfigured, apns, fcm, or apns,fcm".into());
        }
        let read = |name: &str| -> Result<String, String> {
            if let Ok(value) = std::env::var(name) {
                return Ok(value);
            }
            let path = std::env::var(format!("{name}_FILE"))
                .map_err(|_| format!("{name} or {name}_FILE is required"))?;
            std::fs::read_to_string(path).map_err(|_| format!("cannot read {name}_FILE"))
        };
        let apns: Option<ApnsConfig> = selected
            .contains(&"apns")
            .then(|| {
                let team_id = identifier(
                    read("PEPPY_RELAY_APNS_TEAM_ID")?,
                    "PEPPY_RELAY_APNS_TEAM_ID",
                )?;
                let key_id =
                    identifier(read("PEPPY_RELAY_APNS_KEY_ID")?, "PEPPY_RELAY_APNS_KEY_ID")?;
                let bundle_id = identifier(
                    read("PEPPY_RELAY_APNS_BUNDLE_ID")?,
                    "PEPPY_RELAY_APNS_BUNDLE_ID",
                )?;
                let key = read("PEPPY_RELAY_APNS_PRIVATE_KEY")?.trim().to_owned();
                EncodingKey::from_ec_pem(key.as_bytes()).map_err(|_| "invalid APNs private key")?;
                let (endpoint, environment) = match std::env::var("PEPPY_RELAY_APNS_ENV").as_deref()
                {
                    Ok("sandbox") => (APNS_SANDBOX_URL, "sandbox"),
                    Ok("production") | Err(_) => (APNS_URL, "production"),
                    _ => return Err("PEPPY_RELAY_APNS_ENV must be sandbox or production".into()),
                };
                Ok::<_, String>(ApnsConfig {
                    team_id,
                    key_id,
                    bundle_id,
                    key: Arc::new(key),
                    endpoint,
                    environment,
                })
            })
            .transpose()?;
        let fcm: Option<FcmConfig> = selected
            .contains(&"fcm")
            .then(|| {
                let secret: FcmSecret = serde_json::from_str(&read(
                    "PEPPY_RELAY_FCM_SERVICE_ACCOUNT",
                )?)
                .map_err(|_| "PEPPY_RELAY_FCM_SERVICE_ACCOUNT must be service-account JSON")?;
                let project_id = identifier(secret.project_id, "FCM project_id")?;
                let client_email = identifier(secret.client_email, "FCM client_email")?;
                let private_key = secret.private_key.trim().to_owned();
                EncodingKey::from_rsa_pem(private_key.as_bytes())
                    .map_err(|_| "invalid FCM private key")?;
                Ok::<_, String>(FcmConfig {
                    project_id,
                    client_email,
                    private_key: Arc::new(private_key),
                })
            })
            .transpose()?;
        let client = Client::builder()
            .timeout(PROVIDER_TIMEOUT)
            .build()
            .map_err(|_| "cannot initialize provider HTTP client")?;
        Ok(Self {
            client,
            apns,
            fcm,
            fcm_priority,
            fcm_endpoint: FCM_API_URL,
            apns_token: Arc::new(Mutex::new(None)),
            fcm_token: Arc::new(Mutex::new(None)),
        })
    }

    async fn send(
        &self,
        provider: Provider,
        token: &str,
        kind: &str,
        value: &str,
    ) -> Result<(), ProviderError> {
        match provider {
            Provider::Apns => match &self.apns {
                Some(config) => self.apns_send(config, token, kind, value).await,
                None => Err(ProviderError::Unavailable),
            },
            Provider::Fcm => match &self.fcm {
                Some(config) => self.fcm_send(config, token, kind, value).await,
                None => Err(ProviderError::Unavailable),
            },
        }
    }
    async fn apns_send(
        &self,
        c: &ApnsConfig,
        token: &str,
        kind: &str,
        value: &str,
    ) -> Result<(), ProviderError> {
        if !token.bytes().all(|b| b.is_ascii_hexdigit()) || !(64..=256).contains(&token.len()) {
            return Err(ProviderError::InvalidToken);
        }
        let jwt = self.apns_jwt(c).await?;
        let response = self
            .client
            .post(format!("{}{}", c.endpoint, token))
            .header("authorization", format!("bearer {jwt}"))
            .header("apns-topic", &c.bundle_id)
            .header("apns-push-type", "background")
            .header("apns-priority", "5")
            .json(&serde_json::json!({"aps":{"content-available":1},"peppy":{"kind":kind,"value":value}}))
            .send()
            .await
            .map_err(|_| ProviderError::Retryable)?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let result = classify_apns(status, &body);
        if matches!(result, Err(ProviderError::Retryable))
            && (status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN)
        {
            *self.apns_token.lock().await = None;
        }
        result
    }
    async fn apns_jwt(&self, c: &ApnsConfig) -> Result<String, ProviderError> {
        let mut cache = self.apns_token.lock().await;
        if let Some(token) = cache
            .as_ref()
            .filter(|token| token.expires_at > SystemTime::now())
        {
            return Ok(token.value.clone());
        }
        #[derive(Serialize)]
        struct Claims<'a> {
            iss: &'a str,
            iat: u64,
        }
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(c.key_id.clone());
        let jwt = encode(
            &header,
            &Claims {
                iss: &c.team_id,
                iat: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
            },
            &EncodingKey::from_ec_pem(c.key.as_bytes()).map_err(|_| ProviderError::Unavailable)?,
        )
        .map_err(|_| ProviderError::Unavailable)?;
        *cache = Some(CachedToken {
            value: jwt.clone(),
            expires_at: SystemTime::now() + Duration::from_secs(45 * 60),
        });
        Ok(jwt)
    }
    async fn fcm_send(
        &self,
        c: &FcmConfig,
        token: &str,
        kind: &str,
        value: &str,
    ) -> Result<(), ProviderError> {
        // Serialize cache misses through the token exchange, but never hold the lock
        // during message delivery: rejection also needs to acquire it.
        let mut cache = self.fcm_token.lock().await;
        let cached = cache
            .as_ref()
            .filter(|token| token.expires_at > SystemTime::now())
            .cloned();
        if let Some(cached) = cached {
            drop(cache);
            return self
                .fcm_message(c, token.to_owned(), cached, kind, value)
                .await;
        }
        #[derive(Serialize)]
        struct Claims<'a> {
            iss: &'a str,
            scope: &'a str,
            aud: &'a str,
            iat: u64,
            exp: u64,
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let assertion = encode(
            &Header::new(Algorithm::RS256),
            &Claims {
                iss: &c.client_email,
                scope: FCM_SCOPE,
                aud: FCM_TOKEN_URL,
                iat: now,
                exp: now + 300,
            },
            &EncodingKey::from_rsa_pem(c.private_key.as_bytes())
                .map_err(|_| ProviderError::Unavailable)?,
        )
        .map_err(|_| ProviderError::Unavailable)?;
        #[derive(Deserialize)]
        struct Token {
            access_token: String,
            expires_in: u64,
        }
        let access: Token = self
            .client
            .post(FCM_TOKEN_URL)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", &assertion),
            ])
            .send()
            .await
            .map_err(|_| ProviderError::Retryable)?
            .json()
            .await
            .map_err(|_| ProviderError::Retryable)?;
        let cached = CachedToken {
            value: access.access_token,
            expires_at: SystemTime::now()
                + Duration::from_secs(access.expires_in.saturating_sub(60)),
        };
        *cache = Some(cached.clone());
        drop(cache);
        self.fcm_message(c, token.to_owned(), cached, kind, value)
            .await
    }
    async fn fcm_message(
        &self,
        c: &FcmConfig,
        token: String,
        access: CachedToken,
        kind: &str,
        value: &str,
    ) -> Result<(), ProviderError> {
        let response = self
            .client
            .post(format!(
                "{}/v1/projects/{}/messages:send",
                self.fcm_endpoint, c.project_id
            ))
            .bearer_auth(&access.value)
            .json(&fcm_payload(token, self.fcm_priority, kind, value))
            .send()
            .await
            .map_err(|_| ProviderError::Retryable)?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| retry_after_seconds(value, SystemTime::now()));
        let body = response.text().await.unwrap_or_default();
        let mut result = classify_fcm(status, &body);
        if matches!(result, Err(ProviderError::Retryable))
            && (status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error())
        {
            let delay = if status == StatusCode::TOO_MANY_REQUESTS {
                Some(retry_after.unwrap_or(0).max(60))
            } else {
                retry_after
            };
            if let Some(seconds) = delay {
                result = Err(ProviderError::RetryAfter(seconds));
            }
        }
        if matches!(result, Err(ProviderError::Retryable)) && status == StatusCode::UNAUTHORIZED {
            let mut cache = self.fcm_token.lock().await;
            if cache.as_ref().is_some_and(|token| {
                token.value == access.value && token.expires_at == access.expires_at
            }) {
                *cache = None;
            }
        }
        result
    }
}

fn retry_after_seconds(value: &str, now: SystemTime) -> Option<u64> {
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        return value.parse::<u64>().ok();
    }
    // IMF-fixdate, the HTTP-date form generated by modern HTTP servers.
    let parts: Vec<_> = value.split_ascii_whitespace().collect();
    if parts.len() != 6
        || !["Mon,", "Tue,", "Wed,", "Thu,", "Fri,", "Sat,", "Sun,"].contains(&parts[0])
        || parts[5] != "GMT"
        || parts[1].len() != 2
        || parts[3].len() != 4
        || !parts[1].bytes().all(|b| b.is_ascii_digit())
        || !parts[3].bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let day: u32 = parts[1].parse().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|month| *month == parts[2])? as u32
        + 1;
    let year: u32 = parts[3].parse().ok()?;
    let time: Vec<_> = parts[4].split(':').collect();
    if time.len() != 3
        || time
            .iter()
            .any(|part| part.len() != 2 || !part.bytes().all(|b| b.is_ascii_digit()))
        || !(1970..=9999).contains(&year)
    {
        return None;
    }
    let hour: u32 = time[0].parse().ok()?;
    let minute: u32 = time[1].parse().ok()?;
    let second: u32 = time[2].parse().ok()?;
    let leap = |year: u32| {
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
    };
    let lengths = [
        31,
        28 + u32::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if day == 0 || day > lengths[(month - 1) as usize] || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days: u64 = (1970..year)
        .map(|y| if leap(y) { 366 } else { 365 })
        .sum::<u64>()
        + lengths[..(month - 1) as usize]
            .iter()
            .map(|&n| u64::from(n))
            .sum::<u64>()
        + u64::from(day - 1);
    let deadline = UNIX_EPOCH
        + Duration::from_secs(days * 86400 + u64::from(hour * 3600 + minute * 60 + second));
    let delay = deadline.duration_since(now).unwrap_or_default();
    Some(delay.as_secs() + u64::from(delay.subsec_nanos() != 0))
}

fn fcm_payload(token: String, priority: FcmPriority, kind: &str, value: &str) -> serde_json::Value {
    serde_json::json!({
        "message": {
            "token": token,
            "android": { "priority": priority.as_str() },
            "data": { "kind": kind, "value": value }
        }
    })
}

fn identifier(value: String, name: &str) -> Result<String, String> {
    let value = value.trim().to_owned();
    if value.is_empty()
        || value.len() > 255
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@'))
    {
        Err(format!("invalid {name}"))
    } else {
        Ok(value)
    }
}
fn classify_apns(status: StatusCode, body: &str) -> Result<(), ProviderError> {
    if status.is_success() {
        Ok(())
    } else if body.contains("BadDeviceToken") || body.contains("Unregistered") {
        Err(ProviderError::InvalidToken)
    } else if status == StatusCode::UNAUTHORIZED
        || body.contains("ExpiredProviderToken")
        || status.is_server_error()
        || status == StatusCode::TOO_MANY_REQUESTS
    {
        Err(ProviderError::Retryable)
    } else {
        Err(ProviderError::Permanent)
    }
}
fn classify_fcm(status: StatusCode, body: &str) -> Result<(), ProviderError> {
    if status.is_success() {
        Ok(())
    } else if body.contains("UNREGISTERED") {
        Err(ProviderError::InvalidToken)
    } else if status == StatusCode::UNAUTHORIZED
        || status.is_server_error()
        || status == StatusCode::TOO_MANY_REQUESTS
    {
        Err(ProviderError::Retryable)
    } else {
        Err(ProviderError::Permanent)
    }
}
type ProviderFuture<'a> = Pin<Box<dyn Future<Output = Result<(), ProviderError>> + Send + 'a>>;
impl PushProvider for ConfiguredProvider {
    fn configured(&self) -> bool {
        self.apns.is_some() || self.fcm.is_some()
    }
    fn supports(&self, provider: Provider) -> bool {
        match provider {
            Provider::Apns => self.apns.is_some(),
            Provider::Fcm => self.fcm.is_some(),
        }
    }
    fn provider_name(&self) -> &'static str {
        match (self.apns.is_some(), self.fcm.is_some()) {
            (true, true) => "apns,fcm",
            (true, false) => "apns",
            (false, true) => "fcm",
            _ => "unconfigured",
        }
    }
    fn apns_environment(&self) -> Option<&'static str> {
        self.apns.as_ref().map(|config| config.environment)
    }
    fn send_challenge<'a>(&'a self, p: Provider, t: &'a str, c: &'a str) -> ProviderFuture<'a> {
        Box::pin(async move { self.send(p, t, "challenge", c).await })
    }
    fn send_wake<'a>(&'a self, p: Provider, t: &'a str, n: &'a str) -> ProviderFuture<'a> {
        Box::pin(async move { self.send(p, t, "wake", n).await })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    fn test_key_pair(algorithm: Algorithm) -> (String, String) {
        use aws_lc_rs::encoding::AsDer;
        use aws_lc_rs::signature::KeyPair as _;

        let (private, public) = match algorithm {
            Algorithm::ES256 => {
                let key = aws_lc_rs::signature::EcdsaKeyPair::generate(
                    &aws_lc_rs::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
                )
                .unwrap();
                (
                    key.to_pkcs8v1().unwrap().as_ref().to_vec(),
                    key.public_key().as_der().unwrap().as_ref().to_vec(),
                )
            }
            Algorithm::RS256 => {
                let key =
                    aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
                (
                    key.as_der().unwrap().as_ref().to_vec(),
                    key.public_key().as_der().unwrap().as_ref().to_vec(),
                )
            }
            _ => panic!("unsupported test algorithm"),
        };
        (
            pem::encode(&pem::Pem::new("PRIVATE KEY", private)),
            pem::encode(&pem::Pem::new("PUBLIC KEY", public)),
        )
    }

    #[tokio::test]
    async fn apns_jwt_preserves_header_claims_and_signature() {
        use jsonwebtoken::{DecodingKey, Validation, decode};

        let (provider, _) = unsignable_fcm_provider(None);
        let (private, public) = test_key_pair(Algorithm::ES256);
        let config = ApnsConfig {
            team_id: "fixture-team".into(),
            key_id: "fixture-key".into(),
            bundle_id: "fixture.bundle".into(),
            key: Arc::new(private),
            endpoint: APNS_URL,
            environment: "production",
        };
        let token = provider.apns_jwt(&config).await.unwrap();
        let mut validation = Validation::new(Algorithm::ES256);
        validation.required_spec_claims.clear();
        let decoded = decode::<serde_json::Value>(
            &token,
            &DecodingKey::from_ec_pem(public.as_bytes()).unwrap(),
            &validation,
        )
        .unwrap();
        assert_eq!(decoded.header.alg, Algorithm::ES256);
        assert_eq!(decoded.header.kid.as_deref(), Some("fixture-key"));
        assert_eq!(decoded.claims["iss"], "fixture-team");
        assert!(decoded.claims["iat"].as_u64().is_some());
        assert_eq!(provider.apns_jwt(&config).await.unwrap(), token);
    }

    #[test]
    fn production_response_classification_is_precise() {
        assert_eq!(classify_apns(StatusCode::OK, ""), Ok(()));
        assert_eq!(
            classify_apns(StatusCode::BAD_REQUEST, r#"{"reason":"BadDeviceToken"}"#),
            Err(ProviderError::InvalidToken)
        );
        assert_eq!(
            classify_apns(
                StatusCode::BAD_REQUEST,
                r#"{"reason":"DeviceTokenNotForTopic"}"#
            ),
            Err(ProviderError::Permanent)
        );
        assert_eq!(
            classify_fcm(StatusCode::TOO_MANY_REQUESTS, ""),
            Err(ProviderError::Retryable)
        );
        assert_eq!(
            classify_fcm(
                StatusCode::NOT_FOUND,
                r#"{"error":{"status":"UNREGISTERED"}}"#
            ),
            Err(ProviderError::InvalidToken)
        );
    }

    #[test]
    fn fcm_priority_preserves_high_legacy_default_and_accepts_normal() {
        assert_eq!(FcmPriority::parse(None), Ok(FcmPriority::High));
        assert_eq!(FcmPriority::parse(Some("normal")), Ok(FcmPriority::Normal));
        assert!(FcmPriority::parse(Some("urgent")).is_err());
    }

    /// An FCM provider whose key cannot sign and whose Google hosts resolve to a closed loopback
    /// port, so the test never reaches the network and every signing attempt is observable.
    fn unsignable_fcm_provider(cached: Option<CachedToken>) -> (ConfiguredProvider, FcmConfig) {
        let closed = std::net::SocketAddr::from(([127, 0, 0, 1], 1));
        let config = FcmConfig {
            project_id: "fixture-project".into(),
            client_email: "relay@fixture-project.iam.example".into(),
            private_key: Arc::new("not a PEM private key".into()),
        };
        let provider = ConfiguredProvider {
            client: Client::builder()
                .resolve("fcm.googleapis.com", closed)
                .resolve("oauth2.googleapis.com", closed)
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
            apns: None,
            fcm: Some(config.clone()),
            fcm_priority: FcmPriority::High,
            fcm_endpoint: FCM_API_URL,
            apns_token: Arc::new(Mutex::new(None)),
            fcm_token: Arc::new(Mutex::new(cached)),
        };
        (provider, config)
    }

    /// Serves canned FCM responses on loopback HTTP, one per connection, and counts requests.
    async fn fake_fcm(status: u16, requests: Arc<AtomicUsize>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let reason = StatusCode::from_u16(status)
            .unwrap()
            .canonical_reason()
            .unwrap_or("");
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let valid = read_http_request(&mut stream).await;
                if valid {
                    requests.fetch_add(1, Ordering::SeqCst);
                }
                let (status, reason, body) = if valid {
                    (
                        status,
                        reason,
                        r#"{"error":{"status":"PERMISSION_DENIED"}}"#,
                    )
                } else {
                    (
                        400,
                        "Bad Request",
                        r#"{"error":{"status":"INVALID_ARGUMENT"}}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.ok();
            }
        });
        format!("http://{address}")
    }

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> bool {
        let mut received = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let read = stream.read(&mut chunk).await.unwrap();
            if read == 0 {
                return false;
            }
            received.extend_from_slice(&chunk[..read]);
            if let Some(head_end) = received.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&received[..head_end]).to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if received.len() >= head_end + 4 + length {
                    let headers = String::from_utf8_lossy(&received[..head_end]);
                    let valid_head = headers.lines().next()
                        == Some("POST /v1/projects/fixture-project/messages:send HTTP/1.1")
                        && headers.lines().any(|line| {
                            line.split_once(':').is_some_and(|(name, value)| {
                                name.eq_ignore_ascii_case("authorization")
                                    && value.trim().split_once(' ').is_some_and(
                                        |(scheme, token)| {
                                            scheme.eq_ignore_ascii_case("bearer")
                                                && token == "cached-access-token"
                                        },
                                    )
                            })
                        });
                    let body: Result<serde_json::Value, _> =
                        serde_json::from_slice(&received[head_end + 4..head_end + 4 + length]);
                    return valid_head
                        && body.is_ok_and(|body| {
                            body == serde_json::json!({
                                "message": {
                                    "token": "device-token",
                                    "android": {"priority": "high"},
                                    "data": {"kind": "wake", "value": "nonce"}
                                }
                            })
                        });
                }
            }
        }
    }

    #[tokio::test]
    async fn cached_fcm_access_token_skips_assertion_signing() {
        let (provider, config) = unsignable_fcm_provider(Some(CachedToken {
            value: "cached-access-token".into(),
            expires_at: SystemTime::now() + Duration::from_secs(600),
        }));
        // A cache hit goes straight to delivery; the closed port makes that retryable. Signing
        // first would fail on the invalid key as Unavailable.
        assert_eq!(
            provider
                .fcm_send(&config, "device-token", "wake", "nonce")
                .await,
            Err(ProviderError::Retryable)
        );

        let (expired, config) = unsignable_fcm_provider(Some(CachedToken {
            value: "expired-access-token".into(),
            expires_at: SystemTime::now() - Duration::from_secs(1),
        }));
        assert_eq!(
            expired
                .fcm_send(&config, "device-token", "wake", "nonce")
                .await,
            Err(ProviderError::Unavailable)
        );
    }

    /// A provider whose cached access token the fake FCM answers with `status`.
    async fn cached_fcm_provider(status: u16) -> (ConfiguredProvider, FcmConfig, Arc<AtomicUsize>) {
        let requests = Arc::new(AtomicUsize::new(0));
        let base = fake_fcm(status, Arc::clone(&requests)).await;
        let (mut provider, config) = unsignable_fcm_provider(Some(CachedToken {
            value: "cached-access-token".into(),
            expires_at: SystemTime::now() + Duration::from_secs(600),
        }));
        provider.fcm_endpoint = Box::leak(base.into_boxed_str());
        (provider, config, requests)
    }

    #[tokio::test]
    async fn stale_fcm_rejection_keeps_refreshed_token() {
        let (provider, config, _) = cached_fcm_provider(401).await;
        let old = provider.fcm_token.lock().await.clone().unwrap();
        *provider.fcm_token.lock().await = Some(CachedToken {
            value: "new-access-token".into(),
            expires_at: SystemTime::now() + Duration::from_secs(600),
        });
        assert_eq!(
            provider
                .fcm_message(&config, "device-token".into(), old, "wake", "nonce")
                .await,
            Err(ProviderError::Retryable)
        );
        assert_eq!(
            provider.fcm_token.lock().await.as_ref().unwrap().value,
            "new-access-token"
        );
    }

    #[test]
    fn retry_after_parses_seconds_and_http_dates() {
        assert_eq!(retry_after_seconds("120", UNIX_EPOCH), Some(120));
        assert_eq!(
            retry_after_seconds("Thu, 01 Jan 1970 00:02:00 GMT", UNIX_EPOCH),
            Some(120)
        );
        assert_eq!(retry_after_seconds("invalid", UNIX_EPOCH), None);
    }

    #[test]
    fn retry_after_rejects_noncanonical_tokens() {
        for value in [
            "+60",
            "Nonsense, 06 Nov 1994 08:49:37 GMT",
            "Sun, 6 Nov 1994 08:49:37 GMT",
            "Sun, 06 Nov 1994 8:49:37 GMT",
        ] {
            assert_eq!(retry_after_seconds(value, UNIX_EPOCH), None, "{value}");
        }
    }

    #[tokio::test]
    async fn fcm_quota_response_has_one_minute_floor() {
        let (provider, config, _) = cached_fcm_provider(429).await;
        assert_eq!(
            provider
                .fcm_send(&config, "device-token", "wake", "nonce")
                .await,
            Err(ProviderError::RetryAfter(60))
        );
    }

    #[tokio::test]
    async fn fcm_401_on_cached_token_clears_cache_without_deadlock() {
        let (provider, config, requests) = cached_fcm_provider(401).await;

        let first = tokio::time::timeout(
            Duration::from_secs(5),
            provider.fcm_send(&config, "device-token", "wake", "nonce"),
        )
        .await
        .expect("cached-token rejection must not deadlock");
        assert_eq!(first, Err(ProviderError::Retryable));
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert!(provider.fcm_token.lock().await.is_none());

        // The cache is cleared, so the next send re-enters the signing path and fails fast on
        // the synthetic key instead of waiting on the lock held by the previous send.
        let second = tokio::time::timeout(
            Duration::from_secs(5),
            provider.fcm_send(&config, "device-token", "wake", "nonce"),
        )
        .await
        .expect("second send must not deadlock");
        assert_eq!(second, Err(ProviderError::Unavailable));
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn fcm_403_on_cached_token_is_permanent_and_does_not_deadlock() {
        let (provider, config, requests) = cached_fcm_provider(403).await;

        // 403 stays Permanent and keeps the cache, as before; the point is that the send returns.
        for attempt in 1..=2 {
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                provider.fcm_send(&config, "device-token", "wake", "nonce"),
            )
            .await
            .expect("cached-token 403 must not deadlock");
            assert_eq!(result, Err(ProviderError::Permanent));
            assert_eq!(requests.load(Ordering::SeqCst), attempt);
        }
        assert!(provider.fcm_token.lock().await.is_some());
    }

    #[test]
    fn fcm_payload_uses_configured_priority() {
        let payload = fcm_payload("token".into(), FcmPriority::Normal, "wake", "nonce");
        assert_eq!(payload["message"]["android"]["priority"], "normal");
    }
}
