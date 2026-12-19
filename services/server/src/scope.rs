use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Starts a transaction whose vault scope is confined to that transaction.
///
/// This deliberately uses `set_config(..., true)` rather than a session SET so
/// a connection returned to the pool cannot retain a previous caller's scope.
pub async fn begin(
    pool: &PgPool,
    vault: Uuid,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = begin_transaction(pool).await?;
    set(&mut tx, vault).await?;
    Ok(tx)
}

/// Starts a fixed-cut read-only snapshot before applying its vault scope.
pub async fn begin_read_only_repeatable(
    pool: &PgPool,
    vault: Uuid,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = begin_transaction(pool).await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    set(&mut tx, vault).await?;
    Ok(tx)
}

async fn begin_transaction(pool: &PgPool) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let connection = peppy_apm::child(
        peppy_apm::Operation::DbAcquire,
        Box::pin(pool.acquire()),
        peppy_apm::Outcome::from_result,
    )
    .await?;
    peppy_apm::child(
        peppy_apm::Operation::DbBegin,
        Transaction::begin(connection, None),
        peppy_apm::Outcome::from_result,
    )
    .await
}

/// Applies the vault scope to a caller-provided transaction, such as hosted
/// provisioning's atomic grant-consumption transaction.
pub async fn set(tx: &mut Transaction<'_, Postgres>, vault: Uuid) -> Result<(), sqlx::Error> {
    peppy_apm::child(
        peppy_apm::Operation::DbQuery,
        sqlx::query("SELECT set_config('peppy.vault_id',$1,true)")
            .bind(vault.to_string())
            .execute(&mut **tx),
        peppy_apm::Outcome::from_result,
    )
    .await?;
    Ok(())
}
