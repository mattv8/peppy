use super::payload::{NetworkSendRequest, NetworkSendResult};
use crate::{Ctx, Error};
use peppy_domain::DeviceId;
use rusqlite::Connection;

#[allow(dead_code)] // Called from the apply dispatch added by W2-N-CORE.
pub(crate) fn apply_request(
    _conn: &Connection,
    _ctx: &Ctx<'_>,
    _payload: &NetworkSendRequest,
    _producer: DeviceId,
    _key_epoch: u32,
    _historical: bool,
) -> Result<(), Error> {
    Ok(())
}

#[allow(dead_code)] // Called from the apply dispatch added by W2-N-CORE.
pub(crate) fn apply_result(
    _conn: &Connection,
    _ctx: &Ctx<'_>,
    _payload: &NetworkSendResult,
    _producer: DeviceId,
    _key_epoch: u32,
    _historical: bool,
) -> Result<(), Error> {
    Ok(())
}
