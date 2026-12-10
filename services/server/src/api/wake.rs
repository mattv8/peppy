//! Wake-route registration, relay wake delivery, and settlement receipts.

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api) struct WakeRouteRequest {
    pub(in crate::api) route_id: Uuid,
    pub(in crate::api) wake_credential: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api) struct WakeRouteDeleteQuery {
    pub(in crate::api) route_id: Option<Uuid>,
}

pub(in crate::api) async fn push_config(
    State(s): State<ApiState>,
    h: HeaderMap,
) -> ApiResult<Json<PushConfig>> {
    authenticated(&s, &h, Operation::Sync).await?;
    Ok(Json(s.push_config))
}

pub(in crate::api) async fn register_wake_route(
    State(s): State<ApiState>,
    h: HeaderMap,
    Json(x): Json<WakeRouteRequest>,
) -> ApiResult<StatusCode> {
    let p = authenticated(&s, &h, Operation::Sync).await?;
    if x.route_id.is_nil()
        || x.wake_credential.len() != 64
        || !x.wake_credential.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_wake_route",
        ));
    }
    let mut tx = scope::begin(&s.db, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "wake_route_begin"))?;
    sqlx::query("SELECT 1 FROM vaults WHERE vault_id=$1 FOR UPDATE")
        .bind(p.vault)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "wake_route_vault_lock"))?;
    revalidate_principal(&mut tx, &p).await?;
    sqlx::query("INSERT INTO device_wake_routes(vault_id,device_id,route_id,wake_credential) VALUES($1,$2,$3,$4) ON CONFLICT(vault_id,device_id) DO UPDATE SET route_id=EXCLUDED.route_id,wake_credential=EXCLUDED.wake_credential,revoked_at=NULL,created_at=now(),generation=device_wake_routes.generation+1")
        .bind(p.vault).bind(p.device).bind(x.route_id).bind(x.wake_credential).execute(&mut *tx).await.map_err(|error| database_unavailable(&error, "wake_route_register"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "wake_route_commit"))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(in crate::api) async fn revoke_wake_route(
    State(s): State<ApiState>,
    h: HeaderMap,
    Query(query): Query<WakeRouteDeleteQuery>,
) -> ApiResult<StatusCode> {
    let p = authenticated(&s, &h, Operation::Revoke).await?;
    let mut tx = scope::begin(&s.db, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "wake_route_revoke_begin"))?;
    sqlx::query("SELECT 1 FROM vaults WHERE vault_id=$1 FOR UPDATE")
        .bind(p.vault)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "wake_route_revoke_vault_lock"))?;
    revalidate_principal(&mut tx, &p).await?;
    sqlx::query("WITH revoked AS (UPDATE device_wake_routes SET revoked_at=now() WHERE vault_id=$1 AND device_id=$2 AND revoked_at IS NULL AND ($3::uuid IS NULL OR route_id=$3) RETURNING vault_id,device_id) DELETE FROM device_wake_jobs jobs USING revoked WHERE jobs.vault_id=revoked.vault_id AND jobs.device_id=revoked.device_id")
        .bind(p.vault)
        .bind(p.device)
        .bind(query.route_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "wake_route_revoke"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "wake_route_revoke_commit"))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(in crate::api) fn relay_wake_url(
    relay_url: &url::Url,
    route: Uuid,
) -> Result<url::Url, url::ParseError> {
    let mut base = relay_url.clone();
    if !base.path().ends_with('/') {
        base.set_path(&format!("{}/", base.path()));
    }
    base.join(&format!("v1/routes/{route}/wake"))
}

pub(in crate::api) fn spawn_wake_maintenance(
    db: PgPool,
    hints: &tokio::sync::broadcast::Sender<(Uuid, i64)>,
    relay_url: url::Url,
) {
    let weak = hints.downgrade();
    tokio::spawn(async move {
        let client = match reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(error = %error, "wake relay client unavailable");
                return;
            }
        };
        let mut timer = tokio::time::interval(Duration::from_millis(250));
        loop {
            timer.tick().await;
            if weak.strong_count() == 0 || db.is_closed() {
                return;
            }
            for _ in 0..WAKE_BATCH_SIZE {
                let lease = Uuid::new_v4();
                let row = sqlx::query("WITH due AS (SELECT j.vault_id,j.device_id FROM device_wake_jobs j JOIN device_wake_routes r ON r.vault_id=j.vault_id AND r.device_id=j.device_id WHERE j.available_at<=now() AND (j.lease_until IS NULL OR j.lease_until<=now()) AND r.revoked_at IS NULL ORDER BY j.available_at LIMIT 1 FOR UPDATE OF j SKIP LOCKED) UPDATE device_wake_jobs j SET lease_token=$1,lease_until=now()+($2 * interval '1 second'),last_attempt_at=now() FROM due JOIN device_wake_routes r ON r.vault_id=due.vault_id AND r.device_id=due.device_id WHERE j.vault_id=due.vault_id AND j.device_id=due.device_id RETURNING j.vault_id,j.device_id,j.cursor,j.job_id,j.opaque_nonce,j.attempts,j.created_at > now()-($3 * interval '1 hour') fresh,r.route_id,r.generation,r.wake_credential")
                    .bind(lease).bind(WAKE_LEASE_SECONDS).bind(WAKE_MAX_AGE_HOURS).fetch_optional(&db).await;
                let row = match row {
                    Ok(Some(row)) => row,
                    Ok(None) => break,
                    Err(error) => {
                        tracing::warn!(
                            operation = "wake_lease",
                            kind = database_error_kind(&error),
                            "database operation failed"
                        );
                        break;
                    }
                };
                let vault: Uuid = row.get("vault_id");
                let device: Uuid = row.get("device_id");
                let cursor: i64 = row.get("cursor");
                let job_id: Uuid = row.get("job_id");
                let nonce: String = row.get("opaque_nonce");
                let attempts: i32 = row.get("attempts");
                let fresh: bool = row.get("fresh");
                let route: Uuid = row.get("route_id");
                let generation: i64 = row.get("generation");
                let credential: String = row.get("wake_credential");
                let url = match relay_wake_url(&relay_url, route) {
                    Ok(url) => url,
                    Err(error) => {
                        tracing::warn!(error = %error, "invalid wake relay URL");
                        break;
                    }
                };
                let response = client.post(url).json(&json!({"wake_credential":credential,"idempotency_id":job_id,"opaque_nonce":nonce})).send().await;
                let status = response.as_ref().ok().map(|value| value.status());
                if matches!(status, Some(StatusCode::ACCEPTED)) {
                    let result = sqlx::query("DELETE FROM device_wake_jobs WHERE vault_id=$1 AND device_id=$2 AND job_id=$3 AND cursor=$4 AND lease_token=$5").bind(vault).bind(device).bind(job_id).bind(cursor).bind(lease).execute(&db).await;
                    if wake_settlement(result, "wake_accepted_delete").is_none() {
                        continue;
                    }
                } else if matches!(status, Some(StatusCode::UNAUTHORIZED)) {
                    let result = sqlx::query("UPDATE device_wake_routes SET revoked_at=now() WHERE vault_id=$1 AND device_id=$2 AND route_id=$3 AND generation=$4 AND revoked_at IS NULL").bind(vault).bind(device).bind(route).bind(generation).execute(&db).await;
                    let Some(revoked) = wake_settlement(result, "wake_route_revoke") else {
                        continue;
                    };
                    if revoked == 1 {
                        let result = sqlx::query("DELETE FROM device_wake_jobs WHERE vault_id=$1 AND device_id=$2 AND job_id=$3 AND cursor=$4 AND lease_token=$5").bind(vault).bind(device).bind(job_id).bind(cursor).bind(lease).execute(&db).await;
                        if wake_settlement(result, "wake_revoked_delete").is_none() {
                            continue;
                        }
                    } else {
                        let result = sqlx::query("UPDATE device_wake_jobs SET lease_token=NULL,lease_until=NULL,available_at=now() WHERE vault_id=$1 AND device_id=$2 AND job_id=$3 AND lease_token=$4").bind(vault).bind(device).bind(job_id).bind(lease).execute(&db).await;
                        if wake_settlement(result, "wake_stale_release").is_none() {
                            continue;
                        }
                    }
                } else {
                    let permanent = status.is_some_and(|status| {
                        status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS
                    });
                    let terminal = permanent || attempts + 1 >= WAKE_MAX_ATTEMPTS || !fresh;
                    if terminal {
                        let result = sqlx::query("DELETE FROM device_wake_jobs WHERE vault_id=$1 AND device_id=$2 AND job_id=$3 AND cursor=$4 AND lease_token=$5").bind(vault).bind(device).bind(job_id).bind(cursor).bind(lease).execute(&db).await;
                        if wake_settlement(result, "wake_terminal_delete") == Some(1) {
                            tracing::warn!(status = ?status.map(|value| value.as_u16()), "wake relay delivery abandoned");
                        }
                    } else {
                        let delay = 2_i64.pow((attempts.max(0) as u32).min(8));
                        let result = sqlx::query("UPDATE device_wake_jobs SET attempts=attempts+1,lease_token=NULL,lease_until=NULL,available_at=now()+($4 * interval '1 second') WHERE vault_id=$1 AND device_id=$2 AND job_id=$3 AND lease_token=$5").bind(vault).bind(device).bind(job_id).bind(delay).bind(lease).execute(&db).await;
                        if wake_settlement(result, "wake_retry_update").is_none() {
                            continue;
                        }
                    }
                }
            }
        }
    });
}

pub(in crate::api) fn wake_settlement(
    result: Result<sqlx::postgres::PgQueryResult, sqlx::Error>,
    operation: &'static str,
) -> Option<u64> {
    match result {
        Ok(result) => Some(result.rows_affected()),
        Err(error) => {
            database_unavailable(&error, operation);
            None
        }
    }
}
