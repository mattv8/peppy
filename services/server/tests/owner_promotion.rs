use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use http_body_util::BodyExt;
use peppy_crypto::{
    KeyProfile, derive_root_key,
    enrollment::{
        AdmissionKeypair, EnrollmentContext, EnrollmentPurpose, EnrollmentRole,
        derive_admission_keypair,
    },
};
use peppy_server::{
    ServerBuilder,
    api::{
        AccessPolicy, AccessPrincipal, CommunityAccessPolicy, CommunityEnrollmentAuthorization,
        EnrollmentAuthContext, EnrollmentAuthorization, EnrollmentAuthorizationFuture,
        EnrollmentAuthorizationRequest, Operation, PolicyFuture,
    },
    config::Config,
    enrollment::promote::{PromotionRouterState, router},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;

mod support;

struct Fixture {
    schema: support::SchemaFixture,
    pool: PgPool,
    app: Router,
    vault: Uuid,
    device: Uuid,
    token: String,
    admission: AdmissionKeypair,
}

impl Fixture {
    async fn new(role: &str, policy: Arc<dyn AccessPolicy>) -> Self {
        let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required");
        let schema = support::SchemaFixture::new(&url, "peppy_promotion_", 1, 4, false).await;
        let pool = schema.pool().clone();
        let vault = Uuid::new_v4();
        let device = Uuid::new_v4();
        let token = "a".repeat(96);
        let profile = KeyProfile::new(vault, 1).unwrap();
        let admission = derive_admission_keypair(
            &derive_root_key("correct horse battery staple", &profile).unwrap(),
        )
        .unwrap();
        sqlx::query("INSERT INTO vaults(vault_id,public_key_profile,encrypted_vault_check_header,key_epoch,profile_fingerprint) VALUES($1,$2,$3,1,$4)")
            .bind(vault).bind(json!({"vault_id":vault,"key_epoch":1})).bind(vec![1u8]).bind("11".repeat(32)).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch,name,kind) VALUES($1,$2,$3,'{}',$4,1,'test','desktop')")
            .bind(vault).bind(device).bind(role).bind("11".repeat(32)).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO device_credentials(token_digest,vault_id,device_id) VALUES($1,$2,$3)",
        )
        .bind(Sha256::digest(token.as_bytes()).as_slice())
        .bind(vault)
        .bind(device)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO vault_admission_keys(vault_id,key_epoch,profile_fingerprint,admission_public_key) VALUES($1,1,$2,$3)")
            .bind(vault).bind("11".repeat(32)).bind(admission.public_key().as_slice()).execute(&pool).await.unwrap();
        let app = router(
            PromotionRouterState::new(
                pool.clone(),
                policy,
                Arc::new(CommunityEnrollmentAuthorization::new(pool.clone())),
                false,
                false,
                "https://peppy.test".into(),
                vec![],
            )
            .unwrap(),
        );
        Self {
            schema,
            pool,
            app,
            vault,
            device,
            token,
            admission,
        }
    }

    fn proof(&self, device: Uuid, token: &str, purpose: EnrollmentPurpose) -> Value {
        let context = EnrollmentContext {
            purpose,
            canonical_origin: "https://peppy.test".into(),
            vault_id: self.vault,
            fingerprint: [0x11; 32],
            key_epoch: 1,
            enrollment_id: Uuid::nil(),
            server_nonce: [0; 32],
            owner_transfer_public_key: [0; 32],
            recipient_transfer_public_key: [0; 32],
            recipient_signing_public_key: [0; 32],
            device_id: device,
            credential_digest: Sha256::digest(token.as_bytes()).into(),
            role: EnrollmentRole::Owner,
        };
        json!({"key_epoch":1,"profile_fingerprint":"11".repeat(32),"admission_signature":URL_SAFE_NO_PAD.encode(self.admission.sign_context(&context).unwrap())})
    }

    async fn post(&self, token: &str, body: Value) -> (StatusCode, Value) {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::post("/v1/enrollment/promote-owner")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn role(&self) -> String {
        sqlx::query_scalar("SELECT role FROM devices WHERE vault_id=$1 AND device_id=$2")
            .bind(self.vault)
            .bind(self.device)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn server(&self, origin: Option<&str>) -> Router {
        let config = Config {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_url: self.schema.url.to_string(),
            release_identity: "owner-promotion-test".into(),
            s3: None,
            public_api_url: origin.map(|value| Url::parse(value).unwrap()),
            vault_attachment_quota_bytes: 123_456,
            trusted_proxy_cidrs: vec![],
            replay_retention: Duration::from_secs(86400),
            relay_url: None,
            mcp_worker_url: None,
            mcp_worker_token_file: None,
            connector_worker_url: None,
            connector_worker_token_file: None,
            web_client: None,
            web_live_trusted_origin: None,
        };
        ServerBuilder::community(config, self.pool.clone())
            .setup_token("owner-promotion-test-setup-token-at-least-32-bytes")
            .build()
            .await
            .unwrap()
            .router()
    }

    async fn request(
        &self,
        app: &Router,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {}", self.token))
            .header("content-type", "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

#[tokio::test]
async fn device_promotion_is_idempotent_and_always_checks_proof() {
    let f = Fixture::new("device", Arc::new(CommunityAccessPolicy)).await;
    let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
    let (status, body) = f.post(&f.token, proof.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"vault_id":f.vault,"device_id":f.device,"role":"owner","already_owner":false})
    );
    assert_eq!(f.role().await, "owner");
    let (status, body) = f.post(&f.token, proof).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["already_owner"], true);
    let proof = f.proof(f.device, &"b".repeat(96), EnrollmentPurpose::OwnerPromotion);
    let (status, body) = f.post(&f.token, proof).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::FORBIDDEN, Some("invalid_admission_proof"))
    );
    f.schema.cleanup().await;
}

#[tokio::test]
async fn rejects_replayed_proofs_and_stale_or_revoked_devices() {
    let f = Fixture::new("device", Arc::new(CommunityAccessPolicy)).await;
    for proof in [
        f.proof(Uuid::new_v4(), &f.token, EnrollmentPurpose::OwnerPromotion),
        f.proof(f.device, &"b".repeat(96), EnrollmentPurpose::OwnerPromotion),
        f.proof(f.device, &f.token, EnrollmentPurpose::Manual),
    ] {
        let (status, body) = f.post(&f.token, proof).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::FORBIDDEN, Some("invalid_admission_proof"))
        );
    }
    let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
    sqlx::query("UPDATE devices SET profile_fingerprint=$1 WHERE device_id=$2")
        .bind("22".repeat(32))
        .bind(f.device)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, body) = f.post(&f.token, proof.clone()).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("stale_device_epoch"))
    );
    sqlx::query("UPDATE devices SET profile_fingerprint=$1,key_epoch=2 WHERE device_id=$2")
        .bind("11".repeat(32))
        .bind(f.device)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, body) = f.post(&f.token, proof.clone()).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("stale_device_epoch"))
    );
    sqlx::query("UPDATE devices SET revoked_at=now() WHERE device_id=$1")
        .bind(f.device)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, body) = f.post(&f.token, proof).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("invalid_bearer"))
    );
    f.schema.cleanup().await;
}

#[tokio::test]
async fn proof_for_one_device_cannot_promote_another_bearer() {
    let f = Fixture::new("device", Arc::new(CommunityAccessPolicy)).await;
    let other = Uuid::new_v4();
    let other_token = "b".repeat(96);
    sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch,name,kind) VALUES($1,$2,'device','{}',$3,1,'other','desktop')")
        .bind(f.vault).bind(other).bind("11".repeat(32)).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO device_credentials(token_digest,vault_id,device_id) VALUES($1,$2,$3)")
        .bind(Sha256::digest(other_token.as_bytes()).as_slice())
        .bind(f.vault)
        .bind(other)
        .execute(&f.pool)
        .await
        .unwrap();
    let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
    let (status, body) = f.post(&other_token, proof).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::FORBIDDEN, Some("invalid_admission_proof"))
    );
    let roles: Vec<String> =
        sqlx::query_scalar("SELECT role FROM devices WHERE vault_id=$1 ORDER BY device_id")
            .bind(f.vault)
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(roles, ["device", "device"]);
    f.schema.cleanup().await;
}

#[tokio::test]
async fn full_server_promotions_report_owner_and_gateway_retains_command_execution() {
    for role in ["device", "gateway"] {
        let f = Fixture::new(role, Arc::new(CommunityAccessPolicy)).await;
        let app = f.server(Some("https://peppy.test")).await;
        let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
        let (status, body) = f
            .request(&app, "POST", "/v1/enrollment/promote-owner", Some(proof))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, vault) = f.request(&app, "GET", "/v1/vault", None).await;
        assert_eq!(status, StatusCode::OK, "{vault}");
        assert_eq!(vault["role"], "owner");
        let (status, devices) = f.request(&app, "GET", "/v1/devices", None).await;
        assert_eq!(status, StatusCode::OK, "{devices}");
        assert!(
            devices["devices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["device_id"] == json!(f.device) && d["role"] == "owner"),
            "{devices}"
        );
        if role == "gateway" {
            let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM device_capabilities WHERE vault_id=$1 AND device_id=$2)")
                .bind(f.vault).bind(f.device).fetch_one(&f.pool).await.unwrap();
            assert!(exists);
            let command_id = Uuid::new_v4();
            let command = json!({
                "protocol_version": 1, "envelope_id": Uuid::new_v4(), "command_id": command_id,
                "vault_id": f.vault, "producer_device_id": f.device, "producer_sequence": "1",
                "key_epoch": 1, "crypto_suite": 1, "profile_fingerprint": "11".repeat(32),
                "purpose": "command", "route": {"gateway_device_id":f.device,"subscription_id":"sim:test"},
                "ciphertext": STANDARD.encode([9,8,7])
            });
            let (status, body) = f.request(&app, "POST", "/v1/commands", Some(command)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let (status, pending) = f.request(&app, "GET", "/v1/commands/pending", None).await;
            assert_eq!(status, StatusCode::OK, "{pending}");
            assert!(
                pending["commands"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|c| c["command_id"] == json!(command_id)),
                "{pending}"
            );
        }
        f.schema.cleanup().await;
    }
}

#[tokio::test]
async fn vault_advertises_promotion_only_with_origin_and_current_admission_key() {
    let f = Fixture::new("device", Arc::new(CommunityAccessPolicy)).await;
    let app = f.server(Some("https://peppy.test")).await;
    let (status, body) = f.request(&app, "GET", "/v1/vault", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["owner_promotion"], true);
    let without_origin = f.server(None).await;
    let (status, body) = f.request(&without_origin, "GET", "/v1/vault", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["owner_promotion"], false);
    sqlx::query("DELETE FROM vault_admission_keys WHERE vault_id=$1")
        .bind(f.vault)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, body) = f.request(&app, "GET", "/v1/vault", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["owner_promotion"], false);
    f.schema.cleanup().await;
}

struct ReadOnly;
impl AccessPolicy for ReadOnly {
    fn authorize(&self, _: AccessPrincipal, operation: Operation) -> PolicyFuture<'_, bool> {
        Box::pin(async move { operation != Operation::Publish })
    }
}

#[tokio::test]
async fn read_only_account_cannot_promote() {
    let f = Fixture::new("device", Arc::new(ReadOnly)).await;
    let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
    let (status, body) = f.post(&f.token, proof).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::FORBIDDEN, Some("operation_not_permitted"))
    );
    assert_eq!(f.role().await, "device");
    f.schema.cleanup().await;
}

#[tokio::test]
async fn gateway_promotion_preserves_or_inserts_capabilities() {
    for existing in [false, true] {
        let f = Fixture::new("gateway", Arc::new(CommunityAccessPolicy)).await;
        if existing {
            sqlx::query("INSERT INTO device_capabilities(vault_id,device_id,simulator,capabilities) VALUES($1,$2,TRUE,$3)")
                .bind(f.vault).bind(f.device).bind(json!({"test":true})).execute(&f.pool).await.unwrap();
        }
        let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
        let (status, body) = f.post(&f.token, proof).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["already_owner"], false);
        let row: (bool, Value) = sqlx::query_as("SELECT simulator,capabilities FROM device_capabilities WHERE vault_id=$1 AND device_id=$2")
            .bind(f.vault).bind(f.device).fetch_one(&f.pool).await.unwrap();
        assert_eq!(
            row,
            if existing {
                (true, json!({"test":true}))
            } else {
                (false, json!({}))
            }
        );
        f.schema.cleanup().await;
    }
}

struct HostedAuthorization {
    result: Result<Uuid, StatusCode>,
    calls: AtomicUsize,
}

impl EnrollmentAuthorization for HostedAuthorization {
    fn authorize_enrollment(
        &self,
        _: EnrollmentAuthorizationRequest,
    ) -> EnrollmentAuthorizationFuture<'_, Result<EnrollmentAuthContext, StatusCode>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            self.result.map(|vault_id| EnrollmentAuthContext {
                vault_id,
                device_id: None,
                role: "account".into(),
            })
        })
    }
}

#[tokio::test]
async fn hosted_authorization_precedes_bearer_resolution_and_rejects_foreign_vault() {
    let mut f = Fixture::new("device", Arc::new(CommunityAccessPolicy)).await;
    let database = format!("promotion_hosted_{}", Uuid::new_v4().simple());
    let admin = PgPool::connect(&std::env::var("TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
        .execute(&admin)
        .await
        .unwrap();
    let mut url: Url = std::env::var("TEST_DATABASE_URL").unwrap().parse().unwrap();
    url.set_path(&format!("/{database}"));
    let hosted_pool = PgPool::connect(url.as_str()).await.unwrap();
    peppy_server::MIGRATOR.run(&hosted_pool).await.unwrap();
    sqlx::query("INSERT INTO vaults(vault_id,public_key_profile,encrypted_vault_check_header,key_epoch,profile_fingerprint) VALUES($1,$2,$3,1,$4)")
        .bind(f.vault).bind(json!({"vault_id":f.vault,"key_epoch":1})).bind(vec![1u8]).bind("11".repeat(32)).execute(&hosted_pool).await.unwrap();
    sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch,name,kind) VALUES($1,$2,'device','{}',$3,1,'test','desktop')")
        .bind(f.vault).bind(f.device).bind("11".repeat(32)).execute(&hosted_pool).await.unwrap();
    sqlx::query("INSERT INTO device_credentials(token_digest,vault_id,device_id) VALUES($1,$2,$3)")
        .bind(Sha256::digest(f.token.as_bytes()).as_slice())
        .bind(f.vault)
        .bind(f.device)
        .execute(&hosted_pool)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE SCHEMA peppy; CREATE FUNCTION peppy.resolve_device_credential(digest bytea) RETURNS TABLE(vault_id uuid,device_id uuid,role text,token_digest bytea) LANGUAGE sql AS $$ SELECT c.vault_id,c.device_id,d.role,c.token_digest FROM public.device_credentials c JOIN public.devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.token_digest=digest AND c.revoked_at IS NULL AND d.revoked_at IS NULL $$").execute(&hosted_pool).await.unwrap();
    for (result, expected, error, token) in [
        (
            Err(StatusCode::UNAUTHORIZED),
            StatusCode::UNAUTHORIZED,
            "enrollment_unauthorized",
            "unknown",
        ),
        (
            Err(StatusCode::FORBIDDEN),
            StatusCode::FORBIDDEN,
            "operation_not_permitted",
            "unknown",
        ),
        (
            Err(StatusCode::SERVICE_UNAVAILABLE),
            StatusCode::SERVICE_UNAVAILABLE,
            "database_unavailable",
            "unknown",
        ),
        (
            Ok(Uuid::new_v4()),
            StatusCode::FORBIDDEN,
            "foreign_vault",
            f.token.as_str(),
        ),
    ] {
        let authorization = Arc::new(HostedAuthorization {
            result,
            calls: AtomicUsize::new(0),
        });
        f.app = router(
            PromotionRouterState::new(
                hosted_pool.clone(),
                Arc::new(ReadOnly),
                authorization.clone(),
                true,
                false,
                "https://peppy.test".into(),
                vec![],
            )
            .unwrap(),
        );
        let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
        let (status, body) = f.post(token, proof).await;
        assert_eq!((status, body["error"].as_str()), (expected, Some(error)));
        assert_eq!(authorization.calls.load(Ordering::SeqCst), 1);
    }
    sqlx::query("DROP FUNCTION peppy.resolve_device_credential(bytea)")
        .execute(&hosted_pool)
        .await
        .unwrap();
    f.app = router(
        PromotionRouterState::new(
            hosted_pool.clone(),
            Arc::new(CommunityAccessPolicy),
            Arc::new(HostedAuthorization {
                result: Ok(f.vault),
                calls: AtomicUsize::new(0),
            }),
            true,
            false,
            "https://peppy.test".into(),
            vec![],
        )
        .unwrap(),
    );
    let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
    let (status, body) = f.post(&f.token, proof).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("database_unavailable")
        )
    );
    hosted_pool.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE {database} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .unwrap();
    admin.close().await;
    f.schema.cleanup().await;
}

#[tokio::test]
async fn promotion_source_limit_is_persisted_by_migration_0041() {
    let mut f = Fixture::new("device", Arc::new(CommunityAccessPolicy)).await;
    let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
    for _ in 0..10 {
        let (status, body) = f.post(&f.token, proof.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let count: i32 = sqlx::query_scalar(
        "SELECT count FROM instance_admission_sources WHERE operation='promote-owner'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(count, 10);
    // Recreate the router to clear the local prefilter and exercise the durable limit.
    f.app = router(
        PromotionRouterState::new(
            f.pool.clone(),
            Arc::new(CommunityAccessPolicy),
            Arc::new(CommunityEnrollmentAuthorization::new(f.pool.clone())),
            false,
            false,
            "https://peppy.test".into(),
            vec![],
        )
        .unwrap(),
    );
    let (status, body) = f.post(&f.token, proof).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::TOO_MANY_REQUESTS, Some("promotion_limited"))
    );
    f.schema.cleanup().await;
}

#[tokio::test]
async fn custody_workers_and_inflight_workers_are_ineligible() {
    for statement in [
        "INSERT INTO mcp_devices(vault_id,device_id) VALUES($1,$2)",
        "INSERT INTO connector_devices(vault_id,device_id,networks) VALUES($1,$2,ARRAY['test'])",
        "INSERT INTO mcp_operations(id,vault_id,owner_device_id,worker_device_id,state) VALUES(gen_random_uuid(),$1,$2,$2,'prepared')",
        "INSERT INTO connector_operations(id,vault_id,owner_device_id,worker_device_id,state) VALUES(gen_random_uuid(),$1,$2,$2,'prepared')",
    ] {
        let f = Fixture::new("device", Arc::new(CommunityAccessPolicy)).await;
        sqlx::query(statement)
            .bind(f.vault)
            .bind(f.device)
            .execute(&f.pool)
            .await
            .unwrap();
        let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
        let (status, body) = f.post(&f.token, proof).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::FORBIDDEN, Some("device_not_eligible")),
            "{statement}"
        );
        assert_eq!(f.role().await, "device");
        f.schema.cleanup().await;
    }
}

#[tokio::test]
async fn community_rls_runtime_can_promote_devices_and_gateways() {
    for role in ["device", "gateway"] {
        let mut f = Fixture::new(role, Arc::new(CommunityAccessPolicy)).await;
        let suffix = Uuid::new_v4().simple().to_string();
        let database = format!("promotion_rls_{suffix}");
        let migration_role = format!("promotion_m_{suffix}");
        let runtime_role = format!("promotion_r_{suffix}");
        let maintenance_role = format!("promotion_maint_{suffix}");
        let password = format!("p_{suffix}");
        let base = std::env::var("TEST_DATABASE_URL").unwrap();
        let admin = PgPool::connect(&base).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE ROLE {migration_role} LOGIN PASSWORD '{password}' NOSUPERUSER NOBYPASSRLS; CREATE ROLE {runtime_role} LOGIN PASSWORD '{password}' NOSUPERUSER NOBYPASSRLS; CREATE ROLE {maintenance_role} LOGIN PASSWORD '{password}' NOSUPERUSER BYPASSRLS"
        ))).execute(&admin).await.unwrap();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE DATABASE {database} OWNER {migration_role}"
        )))
        .execute(&admin)
        .await
        .unwrap();
        let role_url = |role: &str| {
            let mut url: Url = base.parse().unwrap();
            url.set_username(role).unwrap();
            url.set_password(Some(&password)).unwrap();
            url.set_path(&format!("/{database}"));
            url.to_string()
        };
        let migration = PgPool::connect(&role_url(&migration_role)).await.unwrap();
        peppy_server::MIGRATOR.run(&migration).await.unwrap();
        let runtime = PgPool::connect(&role_url(&runtime_role)).await.unwrap();
        peppy_server::rls::grant_runtime_privileges(&migration, &runtime_role)
            .await
            .unwrap();
        peppy_server::rls::grant_maintenance_privileges(&migration, &maintenance_role)
            .await
            .unwrap();
        sqlx::query("INSERT INTO vaults(vault_id,public_key_profile,encrypted_vault_check_header,key_epoch,profile_fingerprint) VALUES($1,$2,$3,1,$4)")
            .bind(f.vault).bind(json!({"vault_id":f.vault,"key_epoch":1})).bind(vec![1u8]).bind("11".repeat(32)).execute(&migration).await.unwrap();
        sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch,name,kind) VALUES($1,$2,$3,'{}',$4,1,'test','desktop')")
            .bind(f.vault).bind(f.device).bind(role).bind("11".repeat(32)).execute(&migration).await.unwrap();
        sqlx::query(
            "INSERT INTO device_credentials(token_digest,vault_id,device_id) VALUES($1,$2,$3)",
        )
        .bind(Sha256::digest(f.token.as_bytes()).as_slice())
        .bind(f.vault)
        .bind(f.device)
        .execute(&migration)
        .await
        .unwrap();
        sqlx::query("INSERT INTO vault_admission_keys(vault_id,key_epoch,profile_fingerprint,admission_public_key) VALUES($1,1,$2,$3)")
            .bind(f.vault).bind("11".repeat(32)).bind(f.admission.public_key().as_slice()).execute(&migration).await.unwrap();
        f.app = router(
            PromotionRouterState::new(
                runtime.clone(),
                Arc::new(CommunityAccessPolicy),
                Arc::new(CommunityEnrollmentAuthorization::new(runtime.clone())),
                false,
                true,
                "https://peppy.test".into(),
                vec![],
            )
            .unwrap(),
        );
        let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
        let (status, body) = f.post(&f.token, proof).await;
        assert_eq!(status, StatusCode::OK, "{role}: {body}");
        assert_eq!(body["role"], "owner");
        let stored: String =
            sqlx::query_scalar("SELECT role FROM devices WHERE vault_id=$1 AND device_id=$2")
                .bind(f.vault)
                .bind(f.device)
                .fetch_one(&migration)
                .await
                .unwrap();
        assert_eq!(stored, "owner");
        sqlx::query("UPDATE devices SET role=$1 WHERE vault_id=$2 AND device_id=$3")
            .bind(role)
            .bind(f.vault)
            .bind(f.device)
            .execute(&migration)
            .await
            .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE SCHEMA peppy; CREATE FUNCTION peppy.resolve_device_credential(digest bytea) RETURNS TABLE(vault_id uuid,device_id uuid,role text,token_digest bytea) LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$ SELECT c.vault_id,c.device_id,d.role,c.token_digest FROM public.device_credentials c JOIN public.devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.token_digest=digest AND c.revoked_at IS NULL AND d.revoked_at IS NULL $$; REVOKE ALL ON FUNCTION peppy.resolve_device_credential(bytea) FROM PUBLIC; GRANT USAGE ON SCHEMA peppy TO {runtime_role}; GRANT EXECUTE ON FUNCTION peppy.resolve_device_credential(bytea) TO {runtime_role}"
        ))).execute(&migration).await.unwrap();
        let maintenance = PgPool::connect(&role_url(&maintenance_role)).await.unwrap();
        let config = Config {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_url: role_url(&runtime_role),
            release_identity: "hosted-owner-promotion-test".into(),
            s3: None,
            public_api_url: Some(Url::parse("https://peppy.test").unwrap()),
            vault_attachment_quota_bytes: 123_456,
            trusted_proxy_cidrs: vec![],
            replay_retention: Duration::from_secs(86400),
            relay_url: None,
            mcp_worker_url: None,
            mcp_worker_token_file: None,
            connector_worker_url: None,
            connector_worker_token_file: None,
            web_client: None,
            web_live_trusted_origin: None,
        };
        let app = ServerBuilder::new(config, runtime.clone())
            .maintenance_database(maintenance.clone())
            .enrollment_authorization(Arc::new(HostedAuthorization {
                result: Ok(f.vault),
                calls: AtomicUsize::new(0),
            }))
            .row_security(true)
            .build()
            .await
            .unwrap()
            .router();
        let proof = f.proof(f.device, &f.token, EnrollmentPurpose::OwnerPromotion);
        let (status, body) = f
            .request(&app, "POST", "/v1/enrollment/promote-owner", Some(proof))
            .await;
        assert_eq!(status, StatusCode::OK, "hosted {role}: {body}");
        assert_eq!(body["role"], "owner");
        let stored: String =
            sqlx::query_scalar("SELECT role FROM devices WHERE vault_id=$1 AND device_id=$2")
                .bind(f.vault)
                .bind(f.device)
                .fetch_one(&migration)
                .await
                .unwrap();
        assert_eq!(stored, "owner");
        maintenance.close().await;
        runtime.close().await;
        migration.close().await;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE {database} WITH (FORCE)"
        )))
        .execute(&admin)
        .await
        .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP ROLE {runtime_role}, {maintenance_role}, {migration_role}"
        )))
        .execute(&admin)
        .await
        .unwrap();
        admin.close().await;
        f.schema.cleanup().await;
    }
}
