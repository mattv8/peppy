use peppy_hosted_api::enrollment::EnrollmentRole;

pub(super) fn role_name(role: EnrollmentRole) -> &'static str {
    match role {
        EnrollmentRole::Owner => "owner",
        EnrollmentRole::Device => "device",
        EnrollmentRole::Gateway => "gateway",
    }
}

pub(super) fn hex_digest(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return None;
    }
    hex::decode(value).ok()?.try_into().ok()
}

pub(super) async fn owner_is_valid(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    owner: &super::owner_authorization::OwnerCredential,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM device_credentials c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.token_digest=$1 AND c.vault_id=$2 AND c.device_id=$3 AND c.revoked_at IS NULL AND d.revoked_at IS NULL AND d.role='owner')").bind(&owner.token_digest).bind(owner.vault_id).bind(owner.device_id).fetch_one(&mut **tx).await
}
