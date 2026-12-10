//! Network connector routes: owner device enrollment (`device`), the login relay (`login`) and
//! connected accounts (`accounts`). Every call to the connector worker goes through `worker`.

mod accounts;
mod device;
pub(super) mod login;
mod worker;
pub(in crate::api) mod worker_enrollment;

pub(super) use device::spawn_cleanup_maintenance;
pub(crate) use worker::ConnectorWorkerClient;

use crate::api::ApiState;
use axum::Router;

pub(crate) fn routes() -> Router<ApiState> {
    Router::new()
        .merge(device::routes())
        .merge(login::routes())
        .merge(accounts::routes())
}
