//! Native network connector bridge. Proxies the owner-only `/v1/connectors/*` routes and registers
//! the enabled connector device for the networks it reports. Login codes, QR data and account
//! material are never logged or returned to the renderer outside their typed views.
use crate::{
    dialogs,
    error::{BridgeError, BridgeResult},
    hosted::HostedState,
    net::{NetError, MAX_JSON_BYTES, NON_API_ERROR_CODE},
    session::Session,
    AppState,
};
use peppy_client_core::DeviceId;
use peppy_hosted_api::{
    computer_enrollment::{ComputerEnrollmentCreated, ComputerEnrollmentStatus},
    connectors::{
        ConnectorAccountList, ConnectorActivationRequest, ConnectorActivationResponse,
        ConnectorCompletionRequest, ConnectorEnablePreparation, ConnectorStatus, LoginInputRequest,
        LoginStartRequest, LoginStartResponse, LoginSteps, CONNECTOR_LOGIN_STEPS_POLL_MS,
    },
    enrollment::AdmissionComplete,
    mcp::MCP_COMPLETE_REQUEST_TIMEOUT_MS,
    DeviceRosterResponse,
};
use peppy_hosted_client::newenrollment::{ClientKind, EnrollmentClient};
use serde::{de::DeserializeOwned, Serialize};
use std::{collections::BTreeMap, str::FromStr, sync::Arc, time::Duration};
use tauri::{AppHandle, State, WebviewWindow};
use uuid::Uuid;
use zeroize::Zeroizing;

const COMPUTER_ENROLLMENT_PATH: &str = "/v1/enrollment/computers";
const CUSTODY_TITLE: &str = "Connect apps to this vault?";
const CUSTODY_ACCEPT: &str = "Connect";
/// The relay holds a steps request for up to `CONNECTOR_LOGIN_STEPS_POLL_MS`; the host waits longer.
const LOGIN_STEPS_DEADLINE: Duration = Duration::from_secs(30);
const _: () = assert!(LOGIN_STEPS_DEADLINE.as_millis() > CONNECTOR_LOGIN_STEPS_POLL_MS as u128);

pub(crate) fn prepare_computer_enrollment(
    owner_client: &mut EnrollmentClient,
    device_id: &str,
    pairing: &peppy_hosted_api::computer_enrollment::ComputerPairingQr,
    error: impl Fn() -> BridgeError,
) -> BridgeResult<serde_json::Value> {
    let owner_device_id = Uuid::from_str(device_id).map_err(|_| {
        BridgeError::new(
            "credential-mismatch",
            "The active device identity is invalid.",
        )
    })?;
    owner_client
        .configure_computer_owner_device(owner_device_id)
        .map_err(|_| error())?;
    serde_json::from_str(
        &owner_client
            .scan_computer_qr(
                serde_json::to_string(pairing).map_err(|_| BridgeError::host_state())?,
            )
            .map_err(|_| error())?,
    )
    .map_err(|_| BridgeError::host_state())
}

/// The custody prompt names the vault and says what the connector worker will be able to read.
fn custody_message(origin: &str, vault_id: &str) -> String {
    format!(
        "Connected apps use the connector for {origin}, which will be able to decrypt the whole vault {vault_id}, including your texts, contacts and everything else in it. Only connect apps you trust."
    )
}

/// Server codes that the connected apps UI can act on. Unknown codes keep the generic mapping.
const CONNECTOR_ERRORS: &[(&str, &str)] = &[
    (
        "connector_at_capacity",
        "Connected apps are full right now. Try again later.",
    ),
    (
        "connector_in_use",
        "This server's connector is already used by another vault. Ask your server operator to set up a separate connector for this vault.",
    ),
    (
        "connector_enable_in_progress",
        "Connecting apps is already in progress.",
    ),
    (
        "connector_device_conflict",
        "This vault already has a connector. Disable it before connecting another.",
    ),
    ("connector_not_enabled", "Connect apps before using this."),
    (
        "connector_unavailable",
        "The connector service is unavailable.",
    ),
    (
        "connector_worker_unavailable",
        "The connector service is not responding.",
    ),
    (
        "connector_login_rate_limited",
        "Too many attempts. Wait a moment and try again.",
    ),
    (
        "connector_login_polls_busy",
        "Too many sign-in updates are waiting. Try again shortly.",
    ),
    (
        "login_active",
        "Finish or cancel the sign-in that is already open.",
    ),
    ("login_not_found", "This sign-in has ended. Start again."),
    ("login_input_invalid", "Check the details and try again."),
    ("owner_required", "Only an owner can manage connected apps."),
];

/// Maps a server rejection to its bridge code. Unknown codes keep the generic mapping.
pub(crate) fn connector_error(error: NetError) -> BridgeError {
    match error {
        NetError::Status {
            status,
            code: Some(code),
        } => match CONNECTOR_ERRORS.iter().find(|(known, _)| *known == code) {
            Some(&(known, message)) => BridgeError::new(known, message),
            None => BridgeError::from(NetError::Status {
                status,
                code: Some(code),
            }),
        },
        error => error.into(),
    }
}

/// The connector status plus whether this device's registration matches the reported networks.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorsStatusView {
    #[serde(flatten)]
    pub status: ConnectorStatus,
    pub registered: bool,
}

struct ConnectorCommand<'a> {
    state: &'a AppState,
    _operation: crate::update_safety::OperationGuard,
}

fn check_distribution(distribution: crate::distribution::Distribution) -> BridgeResult<()> {
    if distribution == crate::distribution::Distribution::AppStore {
        return Err(BridgeError::new(
            "unsupported",
            "Connected apps are not available in this build.",
        ));
    }
    Ok(())
}

impl<'a> ConnectorCommand<'a> {
    fn admit(state: &'a AppState) -> BridgeResult<Self> {
        check_distribution(crate::distribution::Distribution::detect())?;
        Ok(Self {
            state,
            _operation: crate::admit_update_operation(state)?,
        })
    }

    async fn session(&self) -> BridgeResult<Arc<Session>> {
        self.state.require_session_admitted(&self._operation).await
    }
}

/// The hosted account session that authorizes custody-bearing enrollment calls. Absent when the
/// active server is not Peppy Hosted.
struct Authorization {
    account: Option<Zeroizing<String>>,
    revision: Option<u64>,
}

impl Authorization {
    fn bearer(&self) -> Option<&str> {
        self.account.as_deref().map(String::as_str)
    }
}

async fn authorization(
    state: &AppState,
    hosted: &HostedState,
    session: &Session,
) -> BridgeResult<Authorization> {
    let origin = session.api.origin();
    if origin != crate::hosted::hosted_origin()? {
        return Ok(Authorization {
            account: None,
            revision: None,
        });
    }
    let account = crate::hosted::enrollment_account_session(state, hosted, origin).await?;
    let revision = hosted.capture_mcp_account_session(&account).await?;
    Ok(Authorization {
        account: Some(account),
        revision: Some(revision),
    })
}

async fn account_post<T, B>(
    state: &AppState,
    session: &Arc<Session>,
    hosted: &HostedState,
    auth: &Authorization,
    path: &str,
    body: &B,
) -> BridgeResult<T>
where
    T: DeserializeOwned,
    B: Serialize + ?Sized,
{
    crate::mcp::mcp_account_post_with_timeout(
        state,
        session,
        hosted,
        auth.revision,
        path,
        body,
        crate::mcp::McpAccountPostOptions {
            account: auth.bearer(),
            timeout: None,
        },
    )
    .await
    .map_err(|error| match error {
        crate::mcp::McpAccountPostError::Network(error)
            if error.is_status(409, "connector_at_capacity") =>
        {
            connector_error(error)
        }
        crate::mcp::McpAccountPostError::Network(NetError::Status { status, .. }) => {
            NetError::Status { status, code: None }.into()
        }
        error => error.into_bridge(),
    })
}

/// The same session object for the same binding. A replaced session, even with the same binding,
/// is a different identity.
fn ensure_same_session(expected: &Arc<Session>, current: &Arc<Session>) -> BridgeResult<()> {
    if current.binding != expected.binding || !Arc::ptr_eq(current, expected) {
        return Err(BridgeError::new(
            "session-changed",
            "The active session changed during connector setup.",
        ));
    }
    Ok(())
}

async fn ensure_session_current(state: &AppState, expected: &Arc<Session>) -> BridgeResult<()> {
    let current = state.require_session().await?;
    ensure_same_session(expected, &current)?;
    if state.app_locked.load(std::sync::atomic::Ordering::Acquire) {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    Ok(())
}

fn enrollment_error() -> BridgeError {
    BridgeError::new("enrollment", "Could not prepare connected apps.")
}

fn client_device(device: Uuid) -> BridgeResult<DeviceId> {
    device
        .to_string()
        .parse::<DeviceId>()
        .map_err(|_| BridgeError::host_state())
}

fn network_ids(status: &ConnectorStatus) -> Vec<String> {
    status
        .networks
        .iter()
        .map(|network| network.id.clone())
        .collect()
}

fn same_networks(registered: &[String], reported: &[String]) -> bool {
    let mut registered = registered.to_vec();
    let mut reported = reported.to_vec();
    registered.sort();
    reported.sort();
    registered == reported
}

async fn require_owner(session: &Session) -> BridgeResult<()> {
    let roster: DeviceRosterResponse = session
        .api
        .get_json("/v1/devices", MAX_JSON_BYTES)
        .await
        .map_err(BridgeError::from)?;
    let owner = roster.devices.into_iter().any(|device| {
        device.device_id.to_string() == session.binding.device_id
            && device.role == "owner"
            && !device.revoked
    });
    if owner {
        Ok(())
    } else {
        Err(BridgeError::new(
            "owner_required",
            "Only an owner can manage connected apps.",
        ))
    }
}

async fn fetch_status(session: &Session) -> BridgeResult<ConnectorStatus> {
    session
        .api
        .get_json("/v1/connectors", MAX_JSON_BYTES)
        .await
        .map_err(connector_error)
}

/// The networks this device is registered for: the worker's report, or the stored set when the
/// report is empty (worker unreachable, or no networks reported).
fn effective_networks(reported: &[String], stored: &[String]) -> Vec<String> {
    if reported.is_empty() {
        stored.to_vec()
    } else {
        reported.to_vec()
    }
}

/// Whether `device_id` is the enabled connector device of this vault.
fn is_connector_device(status: &ConnectorStatus, device_id: &str) -> bool {
    status.enabled
        && status.device_id.is_some()
        && Uuid::from_str(device_id).ok() == status.device_id
}

/// Reads the server status. An unreachable worker still returns a status (the server reports
/// `worker_reachable: false`), so the refresh never fails on it and never rewrites the registration
/// from an empty report.
fn status_view(session: &Session, status: ConnectorStatus) -> BridgeResult<ConnectorsStatusView> {
    let Some(device) = status.device_id.filter(|_| status.enabled) else {
        return Ok(ConnectorsStatusView {
            status,
            registered: false,
        });
    };
    let device = client_device(device)?;
    let stored = session
        .client
        .registered_network_connector_networks(device)
        .map_err(crate::error::core_error)?;
    let reported = network_ids(&status);
    let registered =
        !stored.is_empty() && (reported.is_empty() || same_networks(&stored, &reported));
    Ok(ConnectorsStatusView { status, registered })
}

async fn scoped_status_view(
    state: &AppState,
    session: &Arc<Session>,
) -> BridgeResult<ConnectorsStatusView> {
    let status = fetch_status(session).await;
    ensure_session_current(state, session).await?;
    let view = {
        let current = state.session.lock().await;
        if state.app_locked.load(std::sync::atomic::Ordering::Acquire) {
            return Err(BridgeError::new("app-locked", "Peppy is locked."));
        }
        ensure_same_session(
            session,
            current.as_ref().ok_or_else(BridgeError::no_session)?,
        )?;
        status.and_then(|status| status_view(session, status))
    };
    ensure_session_current(state, session).await?;
    view
}

async fn register_completed(
    state: &AppState,
    session: &Arc<Session>,
    status: ConnectorStatus,
) -> BridgeResult<ConnectorsStatusView> {
    let roster: DeviceRosterResponse = session
        .api
        .get_json("/v1/devices", MAX_JSON_BYTES)
        .await
        .map_err(BridgeError::from)?;
    ensure_session_current(state, session).await?;
    if !roster.devices.iter().any(|device| {
        device.device_id.to_string() == session.binding.device_id
            && device.role == "owner"
            && !device.revoked
    }) {
        return Err(BridgeError::new(
            "owner_required",
            "Only an owner can manage connected apps.",
        ));
    }
    let devices = roster
        .devices
        .iter()
        .filter(|device| !device.revoked)
        .map(|device| client_device(device.device_id))
        .collect::<BridgeResult<Vec<_>>>()?;
    let connector = client_device(status.device_id.ok_or_else(enrollment_error)?)?;
    if !devices.contains(&connector) {
        return status_view(session, status);
    }
    let ready = session
        .client
        .network_capability_status(&devices)
        .map_err(crate::error::core_error)?
        .is_ready();
    let networks = network_ids(&status);
    if ready && status.worker_reachable && !networks.is_empty() {
        let device = connector;
        let intended = session
            .client
            .intended_network_connector_networks(device)
            .map_err(crate::error::core_error)?;
        if !same_networks(&intended, &networks) {
            ensure_session_current(state, session).await?;
            let current = state.session.lock().await;
            if state.app_locked.load(std::sync::atomic::Ordering::Acquire) {
                return Err(BridgeError::new("app-locked", "Peppy is locked."));
            }
            ensure_same_session(
                session,
                current.as_ref().ok_or_else(BridgeError::no_session)?,
            )?;
            session
                .client
                .register_network_connector(device, networks, false)
                .map_err(crate::error::core_error)?;
            session.notify();
        }
    }
    ensure_session_current(state, session).await?;
    status_view(session, status)
}

#[tauri::command]
pub async fn connectors_status(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<ConnectorsStatusView> {
    crate::require_main(window.label())?;
    let command = ConnectorCommand::admit(&state)?;
    let session = command.session().await?;
    scoped_status_view(&state, &session).await
}

#[tauri::command]
pub async fn connector_enable(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    hosted: State<'_, HostedState>,
) -> BridgeResult<ConnectorsStatusView> {
    crate::require_main(window.label())?;
    check_distribution(crate::distribution::Distribution::detect())?;
    // The session identity is captured before the prompt. The consent dialog runs before this
    // command holds its operation guard, because the dialog takes the same guard.
    let captured = state.require_session().await?;
    require_owner(&captured).await?;
    let prompt = custody_message(captured.api.origin(), &captured.binding.vault_id);
    let confirmed = dialogs::confirm(&app, CUSTODY_TITLE, &prompt, CUSTODY_ACCEPT).await?;
    let command = ConnectorCommand::admit(&state)?;
    let session = command.session().await?;
    ensure_same_session(&captured, &session)?;
    if !confirmed {
        return scoped_status_view(&state, &session).await;
    }
    let vault = crate::sync::fetch_vault(
        &session.api,
        &session.binding.vault_id,
        &session.binding.device_id,
    )
    .await?;
    ensure_session_current(&state, &session).await?;
    if !vault.owner_only_events {
        return Err(BridgeError::new(
            "connector-server-update-required",
            "Update the server before connecting apps.",
        ));
    }
    let current = fetch_status(&session).await?;
    ensure_session_current(&state, &session).await?;
    let completed = if current.enabled {
        current
    } else {
        enroll(&state, &session, &hosted).await?
    };
    register_completed(&state, &session, completed).await
}

/// The enrollment chain, mirroring `mcp_enable`: prepare, computer enrollment with the pairing QR,
/// activate, confirm, then complete. Returns the status that `complete` reports.
async fn enroll(
    state: &AppState,
    session: &Arc<Session>,
    hosted: &HostedState,
) -> BridgeResult<ConnectorStatus> {
    let binding = session.binding.clone();
    let auth = authorization(state, hosted, session).await?;
    let prepared: ConnectorEnablePreparation = account_post(
        state,
        session,
        hosted,
        &auth,
        "/v1/connectors/device/prepare",
        &(),
    )
    .await?;
    let vault =
        crate::sync::fetch_vault(&session.api, &binding.vault_id, &binding.device_id).await?;
    ensure_session_current(state, session).await?;
    let (profile, header) = crate::sync::vault_header(&vault)?;
    let mut owner_client = EnrollmentClient::for_existing_owner(
        session.api.origin().to_owned(),
        ClientKind::Desktop,
        "Peppy Desktop".into(),
        profile,
        header,
    )
    .map_err(|_| enrollment_error())?;
    let create = prepare_computer_enrollment(
        &mut owner_client,
        &binding.device_id,
        &prepared.pairing,
        enrollment_error,
    )?;
    let invitation_id = prepared.pairing.invitation_id;
    let created: ComputerEnrollmentCreated = account_post(
        state,
        session,
        hosted,
        &auth,
        COMPUTER_ENROLLMENT_PATH,
        &create,
    )
    .await?;
    owner_client
        .accept_computer_created(
            serde_json::to_string(&created).map_err(|_| BridgeError::host_state())?,
        )
        .map_err(|_| enrollment_error())?;
    let client = session.client.clone();
    let (_owner_client, approval) = crate::sync::blocking(move || {
        let result = owner_client.approve_computer_enrollment_with_client(true, &client);
        Ok((owner_client, result))
    })
    .await?;
    let approval = approval.map_err(|_| {
        BridgeError::new(
            "unlock-required",
            "Unlock or re-approval is required before connecting apps.",
        )
    })?;
    let approval: serde_json::Value =
        serde_json::from_str(&approval).map_err(|_| BridgeError::host_state())?;
    let status: ComputerEnrollmentStatus = account_post(
        state,
        session,
        hosted,
        &auth,
        &format!("/v1/enrollment/computers/{invitation_id}/approve"),
        &approval,
    )
    .await?;
    let activation: ConnectorActivationResponse = account_post(
        state,
        session,
        hosted,
        &auth,
        "/v1/connectors/device/activate",
        &ConnectorActivationRequest {
            operation_id: prepared.operation_id,
            status,
        },
    )
    .await?;
    let admission: AdmissionComplete = account_post(
        state,
        session,
        hosted,
        &auth,
        &format!("/v1/enrollment/computers/{invitation_id}/confirm"),
        &activation.confirm,
    )
    .await?;
    complete(
        state,
        session,
        hosted,
        &auth,
        &ConnectorCompletionRequest {
            operation_id: prepared.operation_id,
            admission,
        },
    )
    .await
}

/// `complete` takes longer than the default deadline, so it gets the server's completion timeout.
async fn complete(
    state: &AppState,
    session: &Arc<Session>,
    hosted: &HostedState,
    auth: &Authorization,
    request: &ConnectorCompletionRequest,
) -> BridgeResult<ConnectorStatus> {
    ensure_session_current(state, session).await?;
    if let Some(revision) = auth.revision {
        hosted.ensure_mcp_account_session_current(revision)?;
    }
    session
        .api
        .post_json_with_account_timeout(
            "/v1/connectors/device/complete",
            request,
            auth.bearer(),
            Some(Duration::from_millis(MCP_COMPLETE_REQUEST_TIMEOUT_MS)),
        )
        .await
        .map_err(connector_error)
}

#[tauri::command]
pub async fn connector_disable(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<ConnectorsStatusView> {
    crate::require_main(window.label())?;
    let command = ConnectorCommand::admit(&state)?;
    let session = command.session().await?;
    disable_connector(&session).await
}

/// Writes the revoked registration, then revokes the device. The networks come from the worker
/// report, or from the stored registration when the worker is unreachable or reports none. With
/// nothing stored there is no registration to revoke, and the write is skipped (a registration
/// needs at least one network).
async fn disable_connector(session: &Session) -> BridgeResult<ConnectorsStatusView> {
    require_owner(session).await?;
    let status = fetch_status(session).await?;
    let Some(device) = status.device_id.filter(|_| status.enabled) else {
        return Ok(ConnectorsStatusView {
            status,
            registered: false,
        });
    };
    let client_id = client_device(device)?;
    let stored = session
        .client
        .intended_network_connector_networks(client_id)
        .map_err(crate::error::core_error)?;
    let networks = effective_networks(&network_ids(&status), &stored);
    let supports_owner_events = if networks.is_empty() {
        false
    } else {
        crate::sync::fetch_vault(
            &session.api,
            &session.binding.vault_id,
            &session.binding.device_id,
        )
        .await
        .is_ok_and(|vault| vault.owner_only_events)
    };
    if supports_owner_events {
        session
            .client
            .register_network_connector(client_id, networks, true)
            .map_err(crate::error::core_error)?;
        session.notify();
    }
    crate::devices::revoke(session, &device.to_string()).await?;
    let status = fetch_status(session).await?;
    Ok(ConnectorsStatusView {
        status,
        registered: false,
    })
}

/// Devices revoke must not remove the connector device; Connected apps disables it in order.
pub(crate) async fn refuse_connector_device(
    session: &Session,
    device_id: &str,
) -> BridgeResult<()> {
    let status = session
        .api
        .get_json::<ConnectorStatus>("/v1/connectors", MAX_JSON_BYTES)
        .await;
    let local_connector = match Uuid::from_str(device_id) {
        Ok(device) => !session
            .client
            .intended_network_connector_networks(client_device(device)?)
            .map_err(crate::error::core_error)?
            .is_empty(),
        Err(_) => false,
    };
    revoke_gate(status, device_id, local_connector)
}

/// Whether a failure proves the status route is absent: a 404 or 405 with no structured error code.
/// An older server has no `/v1/connectors`, and its not-found response carries no code.
fn route_absent(error: &NetError) -> bool {
    match error {
        NetError::Status { status, code } => {
            matches!(status, 404 | 405)
                && code
                    .as_deref()
                    .is_none_or(|code| code == NON_API_ERROR_CODE)
        }
        _ => false,
    }
}

fn connector_managed() -> BridgeError {
    BridgeError::new(
        "connector_managed",
        "Disable this connector in Connected apps instead.",
    )
}

/// The Devices revoke gate. The connector device is refused when the status names it, or when the
/// local journal or intent does, even if the route is absent. A proven-absent route otherwise lets
/// the revoke proceed. Any other failure fails closed with the bridge mapping.
fn revoke_gate(
    status: Result<ConnectorStatus, NetError>,
    device_id: &str,
    local_connector: bool,
) -> BridgeResult<()> {
    match status {
        Ok(status) if local_connector || is_connector_device(&status, device_id) => {
            Err(connector_managed())
        }
        Ok(_) => Ok(()),
        Err(error) if route_absent(&error) && local_connector => Err(connector_managed()),
        Err(error) if route_absent(&error) => Ok(()),
        Err(error) => Err(connector_error(error)),
    }
}

fn parse_login_id(value: &str) -> BridgeResult<Uuid> {
    Uuid::from_str(value)
        .ok()
        .filter(|id| id.to_string() == value)
        .ok_or_else(|| BridgeError::new("invalid-request", "The sign-in identifier is invalid."))
}

/// Percent-encodes one path segment, so account identifiers such as JIDs stay one segment.
fn path_segment(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

#[tauri::command]
pub async fn connector_login_start(
    window: WebviewWindow,
    state: State<'_, AppState>,
    network: String,
    flow: String,
) -> BridgeResult<LoginStartResponse> {
    crate::require_main(window.label())?;
    let command = ConnectorCommand::admit(&state)?;
    let session = command.session().await?;
    session
        .api
        .post_json(
            "/v1/connectors/login/start",
            &LoginStartRequest { network, flow },
        )
        .await
        .map_err(connector_error)
}

#[tauri::command]
pub async fn connector_login_input(
    window: WebviewWindow,
    state: State<'_, AppState>,
    login_id: String,
    fields: BTreeMap<String, String>,
) -> BridgeResult<()> {
    crate::require_main(window.label())?;
    let login_id = parse_login_id(&login_id)?;
    let command = ConnectorCommand::admit(&state)?;
    let session = command.session().await?;
    session
        .api
        .post_discard(
            &format!("/v1/connectors/login/{login_id}/input"),
            &LoginInputRequest { fields },
        )
        .await
        .map_err(connector_error)
}

#[tauri::command]
pub async fn connector_login_cancel(
    window: WebviewWindow,
    state: State<'_, AppState>,
    login_id: String,
) -> BridgeResult<()> {
    crate::require_main(window.label())?;
    let login_id = parse_login_id(&login_id)?;
    let command = ConnectorCommand::admit(&state)?;
    let session = command.session().await?;
    session
        .api
        .post_discard(&format!("/v1/connectors/login/{login_id}/cancel"), &())
        .await
        .map_err(connector_error)
}

#[tauri::command]
pub async fn connector_login_steps(
    window: WebviewWindow,
    state: State<'_, AppState>,
    login_id: String,
    after: u64,
) -> BridgeResult<LoginSteps> {
    crate::require_main(window.label())?;
    let login_id = parse_login_id(&login_id)?;
    let command = ConnectorCommand::admit(&state)?;
    let session = command.session().await?;
    let result = session
        .api
        .get_json_with_timeout(
            &format!("/v1/connectors/login/{login_id}/steps?after={after}"),
            MAX_JSON_BYTES,
            LOGIN_STEPS_DEADLINE,
        )
        .await
        .map_err(connector_error);
    ensure_session_current(&state, &session).await?;
    result
}

#[tauri::command]
pub async fn connector_accounts(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<ConnectorAccountList> {
    crate::require_main(window.label())?;
    let command = ConnectorCommand::admit(&state)?;
    let session = command.session().await?;
    let result = session
        .api
        .get_json("/v1/connectors/accounts", MAX_JSON_BYTES)
        .await
        .map_err(connector_error);
    ensure_session_current(&state, &session).await?;
    result
}

#[tauri::command]
pub async fn connector_logout(
    window: WebviewWindow,
    state: State<'_, AppState>,
    network: String,
    account_id: String,
) -> BridgeResult<()> {
    crate::require_main(window.label())?;
    if network.is_empty() || account_id.is_empty() {
        return Err(BridgeError::new(
            "invalid-request",
            "The account identifier is invalid.",
        ));
    }
    let command = ConnectorCommand::admit(&state)?;
    let session = command.session().await?;
    session
        .api
        .post_discard(
            &format!(
                "/v1/connectors/accounts/{}/{}/logout",
                path_segment(&network),
                path_segment(&account_id)
            ),
            &(),
        )
        .await
        .map_err(connector_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connector_commands_reject_app_store_distribution() {
        assert!(check_distribution(crate::distribution::Distribution::Direct).is_ok());
        let error = check_distribution(crate::distribution::Distribution::AppStore)
            .expect_err("App Store must reject connector commands");
        assert_eq!(error.code, "unsupported");
    }

    fn status(code: &str) -> NetError {
        NetError::Status {
            status: 409,
            code: Some(code.into()),
        }
    }

    #[test]
    fn connector_errors_map_known_codes_with_copy() {
        for code in [
            "connector_in_use",
            "connector_at_capacity",
            "login_active",
            "login_not_found",
            "login_input_invalid",
            "owner_required",
        ] {
            let mapped = connector_error(status(code));
            assert_eq!(mapped.code, code);
            assert!(!mapped.message.is_empty());
            assert!(!mapped.message.contains(code));
        }
    }

    #[test]
    fn connector_errors_keep_unknown_and_transport_errors_generic() {
        assert_eq!(
            connector_error(status("connector_worker_secret_detail")).code,
            "server-rejected"
        );
        assert_eq!(connector_error(NetError::Offline).code, "offline");
    }

    #[tokio::test]
    async fn enrollment_prepare_preserves_only_capacity_from_http() {
        for (http_status, code, expected) in [
            (
                "409 Conflict",
                "connector_at_capacity",
                "connector_at_capacity",
            ),
            (
                "400 Bad Request",
                "connector_at_capacity",
                "server-rejected",
            ),
            ("409 Conflict", "worker_private_detail", "server-rejected"),
        ] {
            let (origin, listener) = bind_fake_server().await;
            let body = format!(r#"{{"code":"{code}","detail":"secret"}}"#);
            let server = serve_json(listener, vec![(http_status, body)]);
            let fixture = crate::tests::fixture_at(&origin);
            let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
            let store = Arc::new(crate::secure_store::MemoryStore::default());
            let root = tempfile::tempdir().unwrap();
            let state = AppState::new(root.keep(), store, Arc::new(|| {}));
            state
                .update_config(|config| {
                    config.origin = Some(fixture.binding.origin.clone());
                    config.remember(&fixture.binding);
                    config.active = Some(fixture.binding.clone());
                })
                .unwrap();
            *state.session.lock().await = Some(session.clone());
            let hosted = HostedState::default();
            let auth = Authorization {
                account: Some(Zeroizing::new("account".into())),
                revision: None,
            };
            let error = account_post::<serde_json::Value, _>(
                &state,
                &session,
                &hosted,
                &auth,
                "/v1/connectors/device/prepare",
                &(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, expected);
            assert!(!error.message.contains("secret"));
            assert!(!error.message.contains("worker_private_detail"));
            let requests = server.await.unwrap();
            assert_eq!(requests.len(), 1);
            assert!(requests[0].starts_with("POST /v1/connectors/device/prepare "));
        }
    }

    #[test]
    fn account_segments_are_percent_encoded_as_one_segment() {
        assert_eq!(path_segment("whatsapp"), "whatsapp");
        assert_eq!(path_segment("123@s.whatsapp.net"), "123%40s.whatsapp.net");
        assert_eq!(path_segment("a/b?c"), "a%2Fb%3Fc");
    }

    #[test]
    fn login_ids_require_canonical_uuids() {
        assert!(parse_login_id("550e8400-e29b-41d4-a716-446655440000").is_ok());
        assert!(parse_login_id("550E8400-E29B-41D4-A716-446655440000").is_err());
        assert!(parse_login_id("not-a-uuid").is_err());
    }

    fn net_status(status: u16, code: Option<&str>) -> NetError {
        NetError::Status {
            status,
            code: code.map(str::to_owned),
        }
    }

    #[test]
    fn revoke_gate_proceeds_only_when_the_route_is_proven_absent() {
        let device = "550e8400-e29b-41d4-a716-446655440002";
        // An older server: no structured body on a 404 or 405 proves the route does not exist.
        for absent in [
            net_status(404, None),
            net_status(404, Some(crate::net::NON_API_ERROR_CODE)),
            net_status(405, None),
        ] {
            assert!(revoke_gate(Err(absent), device, false).is_ok());
        }
        // Anything else fails closed with the existing bridge mapping.
        assert_eq!(
            revoke_gate(Err(net_status(500, None)), device, false)
                .unwrap_err()
                .code,
            "server-rejected"
        );
        assert_eq!(
            revoke_gate(Err(NetError::Offline), device, false)
                .unwrap_err()
                .code,
            "offline"
        );
        assert_eq!(
            revoke_gate(Err(NetError::Invalid), device, false)
                .unwrap_err()
                .code,
            "server-response"
        );
        assert_eq!(
            revoke_gate(Err(NetError::Revoked), device, false)
                .unwrap_err()
                .code,
            "revoked"
        );
    }

    #[test]
    fn revoke_gate_refuses_the_connector_even_when_the_route_is_absent() {
        let device = "550e8400-e29b-41d4-a716-446655440002";
        let refusal = revoke_gate(Err(net_status(404, None)), device, true).unwrap_err();
        assert_eq!(refusal.code, "connector_managed");
    }

    #[test]
    fn revoke_gate_refuses_the_enabled_connector_from_the_status() {
        let device = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let status = ConnectorStatus {
            available: true,
            worker_reachable: true,
            enabled: true,
            device_id: Some(device),
            networks: Vec::new(),
            status: peppy_hosted_api::connectors::ConnectorStatusState::Ready,
            waiting_devices: Vec::new(),
        };
        assert_eq!(
            revoke_gate(Ok(status), &device.to_string(), false)
                .unwrap_err()
                .code,
            "connector_managed"
        );
    }

    #[tokio::test]
    async fn revoke_against_a_server_without_the_status_route_proceeds() {
        let (origin, listener) = bind_fake_server().await;
        let server = serve_json(listener, vec![("404 Not Found", String::new())]);
        let fixture = crate::tests::fixture_at(&origin);
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        let other = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440009").unwrap();

        assert!(refuse_connector_device(&session, &other.to_string())
            .await
            .is_ok());
        assert_eq!(server.await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn revoke_against_an_absent_route_still_refuses_a_journaled_connector() {
        let (origin, listener) = bind_fake_server().await;
        let server = serve_json(listener, vec![("404 Not Found", String::new())]);
        let fixture = crate::tests::fixture_at(&origin);
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        let connector = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let device: peppy_client_core::DeviceId = connector.to_string().parse().unwrap();
        peppy_client_core::NetworkSeed::register(&session.client, device, vec!["whatsapp".into()])
            .unwrap();

        let refusal = refuse_connector_device(&session, &connector.to_string())
            .await
            .unwrap_err();
        assert_eq!(refusal.code, "connector_managed");
        assert_eq!(server.await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn revoke_fails_closed_on_server_errors_malformed_bodies_and_offline_servers() {
        let other = "550e8400-e29b-41d4-a716-446655440009";
        for (response, code) in [
            (
                ("500 Internal Server Error", "{}".to_owned()),
                "server-rejected",
            ),
            (("200 OK", "not json".to_owned()), "server-response"),
        ] {
            let (origin, listener) = bind_fake_server().await;
            let server = serve_json(listener, vec![response]);
            let fixture = crate::tests::fixture_at(&origin);
            let session = crate::tests::open(&fixture, &fixture.binding, &[]);
            session
                .client
                .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
                .unwrap();
            assert_eq!(
                refuse_connector_device(&session, other)
                    .await
                    .unwrap_err()
                    .code,
                code
            );
            server.await.unwrap();
        }
        // Nothing listens on the discard port: the request cannot connect.
        let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        assert_eq!(
            refuse_connector_device(&session, other)
                .await
                .unwrap_err()
                .code,
            "offline"
        );
    }

    #[test]
    fn custody_message_names_the_vault_and_what_the_worker_can_decrypt() {
        let vault = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440001").unwrap();
        let message = custody_message("https://peppy.example", &vault.to_string());
        assert!(message.contains(&vault.to_string()));
        assert!(message.contains("https://peppy.example"));
        assert!(message.contains("decrypt"));
        assert!(message.contains("whole vault"));
    }

    #[tokio::test]
    async fn a_session_switched_during_the_prompt_is_refused() {
        let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
        let first = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
        assert!(ensure_same_session(&first, &first).is_ok());
        let second = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
        assert_eq!(
            ensure_same_session(&first, &second).unwrap_err().code,
            "session-changed"
        );
    }

    #[tokio::test]
    async fn current_session_fence_refuses_lock_and_same_binding_replacement() {
        let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
        let first = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
        let replacement = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
        let root = tempfile::tempdir().unwrap();
        let state = AppState::new(
            root.path().to_path_buf(),
            Arc::new(crate::secure_store::MemoryStore::default()),
            crate::tests::noop(),
        );
        state
            .update_config(|config| {
                config.origin = Some(fixture.binding.origin.clone());
                config.active = Some(fixture.binding.clone());
            })
            .unwrap();
        *state.session.lock().await = Some(first.clone());
        state
            .app_locked
            .store(false, std::sync::atomic::Ordering::Release);
        assert!(ensure_session_current(&state, &first).await.is_ok());
        state
            .app_locked
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(ensure_session_current(&state, &first).await.is_err());
        state
            .app_locked
            .store(false, std::sync::atomic::Ordering::Release);
        *state.session.lock().await = Some(replacement);
        assert!(ensure_session_current(&state, &first).await.is_err());
    }

    #[tokio::test]
    async fn held_status_response_does_not_reconcile_after_lock() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (origin, listener) = bind_fake_server().await;
        let fixture = crate::tests::fixture_at(&origin);
        let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new(
            root.path().to_path_buf(),
            Arc::new(crate::secure_store::MemoryStore::default()),
            crate::tests::noop(),
        ));
        state
            .update_config(|config| {
                config.origin = Some(fixture.binding.origin.clone());
                config.active = Some(fixture.binding.clone());
            })
            .unwrap();
        *state.session.lock().await = Some(session.clone());
        state
            .app_locked
            .store(false, std::sync::atomic::Ordering::Release);
        let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let connector = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 8192];
            let received = socket.read(&mut buffer).await.unwrap();
            assert!(received > 0, "expected the status request before locking");
            reached_tx.send(()).unwrap();
            release_rx.await.unwrap();
            let body = serde_json::json!({
                "available": true, "workerReachable": true, "enabled": true,
                "deviceId": connector, "networks": [{"id": "whatsapp", "name": "WhatsApp", "sendSupported": false}],
                "status": "ready", "waitingDevices": []
            }).to_string();
            let response = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let before = session.client.pending_outbox_count().unwrap();
        let request = tokio::spawn({
            let state = state.clone();
            let session = session.clone();
            async move { scoped_status_view(&state, &session).await }
        });
        reached_rx.await.unwrap();
        state
            .app_locked
            .store(true, std::sync::atomic::Ordering::Release);
        release_tx.send(()).unwrap();
        assert_eq!(request.await.unwrap().err().unwrap().code, "app-locked");
        assert_eq!(session.client.pending_outbox_count().unwrap(), before);
        server.await.unwrap();
    }

    #[test]
    fn disable_networks_prefer_the_worker_report_then_the_stored_set() {
        let stored = vec!["whatsapp".to_owned()];
        assert_eq!(effective_networks(&[], &stored), stored);
        assert_eq!(
            effective_networks(&["signal".to_owned()], &stored),
            vec!["signal".to_owned()]
        );
    }

    #[test]
    fn only_the_enabled_connector_device_is_refused_by_devices_revoke() {
        let device = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let mut status = ConnectorStatus {
            available: true,
            worker_reachable: true,
            enabled: true,
            device_id: Some(device),
            networks: Vec::new(),
            status: peppy_hosted_api::connectors::ConnectorStatusState::Ready,
            waiting_devices: Vec::new(),
        };
        assert!(is_connector_device(&status, &device.to_string()));
        assert!(!is_connector_device(
            &status,
            "550e8400-e29b-41d4-a716-446655440003"
        ));
        status.enabled = false;
        assert!(!is_connector_device(&status, &device.to_string()));
    }

    async fn bind_fake_server() -> (String, tokio::net::TcpListener) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        (
            format!("http://{}", listener.local_addr().unwrap()),
            listener,
        )
    }

    /// Serves one canned JSON response per connection and returns each request's first line.
    fn serve_json(
        listener: tokio::net::TcpListener,
        responses: Vec<(&'static str, String)>,
    ) -> tokio::task::JoinHandle<Vec<String>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        tokio::spawn(async move {
            let mut lines = Vec::new();
            for (status, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0; 8192];
                let read = socket.read(&mut buffer).await.unwrap();
                let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
                lines.push(request.lines().next().unwrap_or_default().to_owned());
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            lines
        })
    }

    fn status_json(device: Uuid, reachable: bool, enabled: bool) -> String {
        serde_json::json!({
            "available": true,
            "workerReachable": reachable,
            "enabled": enabled,
            "deviceId": device,
            "networks": [],
            "status": "unavailable",
            "waitingDevices": [],
        })
        .to_string()
    }

    #[test]
    fn status_view_preserves_flows_and_defaults_older_networks() {
        for flows in [
            None,
            Some(serde_json::json!([
                {"id": "qr", "kind": "qr", "label": "Scan QR code"},
                {"id": "code", "kind": "code", "label": "Link with phone number"}
            ])),
        ] {
            let mut network =
                serde_json::json!({"id": "whatsapp", "name": "WhatsApp", "sendSupported": true});
            if let Some(ref flows) = flows {
                network["loginFlows"] = flows.clone();
            }
            let mut json: serde_json::Value =
                serde_json::from_str(&status_json(Uuid::nil(), true, false)).unwrap();
            json["networks"] = serde_json::json!([network]);
            let status: ConnectorStatus = serde_json::from_value(json).unwrap();
            let view = ConnectorsStatusView {
                status,
                registered: false,
            };
            let serialized = serde_json::to_value(view).unwrap();
            assert_eq!(
                serialized["networks"][0]["loginFlows"],
                flows.unwrap_or_else(|| serde_json::json!([]))
            );
        }
    }

    fn owner_roster(device: &str) -> String {
        serde_json::json!({"devices": [{
            "device_id": device, "name": null, "kind": null, "role": "owner",
            "revoked": false, "profile_fingerprint": "fingerprint", "key_epoch": 1,
        }]})
        .to_string()
    }

    fn vault_json(binding: &crate::credentials::Binding, owner_only_events: bool) -> String {
        serde_json::json!({
            "vault_id": binding.vault_id, "device_id": binding.device_id,
            "public_key_profile": {}, "encrypted_vault_check_header": "",
            "profile_fingerprint": "", "owner_only_events": owner_only_events
        })
        .to_string()
    }

    #[tokio::test]
    async fn status_with_an_unreachable_worker_neither_fails_nor_rewrites_the_registration() {
        let connector = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let (origin, listener) = bind_fake_server().await;
        let fixture = crate::tests::fixture_at(&origin);
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        let server = serve_json(
            listener,
            vec![("200 OK", status_json(connector, false, true))],
        );
        let before = session.client.pending_outbox_count().unwrap();

        let view = status_view(&session, fetch_status(&session).await.unwrap()).unwrap();
        assert!(!view.status.worker_reachable);
        assert!(view.status.enabled);
        assert_eq!(
            session.client.pending_outbox_count().unwrap(),
            before,
            "an empty worker report must not write a registration"
        );
        assert_eq!(server.await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn status_read_does_not_authorize_reported_networks() {
        let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        let device = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let status: ConnectorStatus = serde_json::from_value(serde_json::json!({
            "available": true, "workerReachable": true, "enabled": true, "deviceId": device,
            "networks": [{"id": "whatsapp", "name": "WhatsApp", "sendSupported": false}],
            "status": "ready", "waitingDevices": []
        }))
        .unwrap();
        let before = session.client.pending_outbox_count().unwrap();
        let view = status_view(&session, status).unwrap();
        assert!(!view.registered);
        assert_eq!(session.client.pending_outbox_count().unwrap(), before);
    }

    #[tokio::test]
    async fn registration_waits_for_the_new_connector_capability() {
        let connector = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let (origin, listener) = bind_fake_server().await;
        let fixture = crate::tests::fixture_at(&origin);
        let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let state = AppState::new(
            root.path().to_path_buf(),
            Arc::new(crate::secure_store::MemoryStore::default()),
            crate::tests::noop(),
        );
        state
            .update_config(|config| {
                config.origin = Some(fixture.binding.origin.clone());
                config.active = Some(fixture.binding.clone());
            })
            .unwrap();
        *state.session.lock().await = Some(session.clone());
        state
            .app_locked
            .store(false, std::sync::atomic::Ordering::Release);
        let mut roster: serde_json::Value =
            serde_json::from_str(&owner_roster(&fixture.binding.device_id)).unwrap();
        roster["devices"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "device_id": connector, "name": null, "kind": "connector", "role": "device",
                "revoked": false, "profile_fingerprint": "fingerprint", "key_epoch": 1
            }));
        let server = serve_json(listener, vec![("200 OK", roster.to_string())]);
        let status: ConnectorStatus = serde_json::from_value(serde_json::json!({
            "available": true, "workerReachable": true, "enabled": true, "deviceId": connector,
            "networks": [{"id": "whatsapp", "name": "WhatsApp", "sendSupported": false}],
            "status": "ready", "waitingDevices": []
        }))
        .unwrap();
        let before = session.client.pending_outbox_count().unwrap();
        let view = register_completed(&state, &session, status).await.unwrap();
        assert!(!view.registered);
        assert_eq!(session.client.pending_outbox_count().unwrap(), before);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn disable_with_an_unreachable_worker_still_revokes_the_device() {
        let connector = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let (origin, listener) = bind_fake_server().await;
        let fixture = crate::tests::fixture_at(&origin);
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        let server = serve_json(
            listener,
            vec![
                ("200 OK", owner_roster(&fixture.binding.device_id)),
                ("200 OK", status_json(connector, false, true)),
                ("200 OK", "{}".into()),
                ("200 OK", status_json(connector, false, false)),
            ],
        );

        let view = disable_connector(&session).await.unwrap();
        assert!(!view.registered);
        let lines = server.await.unwrap();
        assert!(
            lines[2].starts_with(&format!("POST /v1/devices/{connector}/revoke ")),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn status_keeps_a_journaled_registration_when_the_worker_is_unreachable() {
        let connector = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let device: peppy_client_core::DeviceId = connector.to_string().parse().unwrap();
        let (origin, listener) = bind_fake_server().await;
        let fixture = crate::tests::fixture_at(&origin);
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        peppy_client_core::NetworkSeed::register(&session.client, device, vec!["whatsapp".into()])
            .unwrap();
        let server = serve_json(
            listener,
            vec![("200 OK", status_json(connector, false, true))],
        );
        let before = session.client.pending_outbox_count().unwrap();

        let view = status_view(&session, fetch_status(&session).await.unwrap()).unwrap();
        assert!(view.registered, "the journaled registration still counts");
        assert_eq!(session.client.pending_outbox_count().unwrap(), before);
        assert_eq!(server.await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn disable_right_after_enable_revokes_with_the_worker_unreachable() {
        let connector = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let device: peppy_client_core::DeviceId = connector.to_string().parse().unwrap();
        let (origin, listener) = bind_fake_server().await;
        let fixture = crate::tests::fixture_at(&origin);
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        // Enable just completed: the registration is queued by this device and not yet journaled.
        session
            .client
            .register_network_connector(device, vec!["whatsapp".into()], false)
            .unwrap();
        let server = serve_json(
            listener,
            vec![
                ("200 OK", owner_roster(&fixture.binding.device_id)),
                ("200 OK", status_json(connector, false, true)),
                ("200 OK", vault_json(&fixture.binding, true)),
                ("200 OK", "{}".into()),
                ("200 OK", status_json(connector, false, false)),
            ],
        );
        let before = session.client.pending_outbox_count().unwrap();

        let view = disable_connector(&session).await.unwrap();
        assert!(!view.registered);
        assert_eq!(
            session.client.pending_outbox_count().unwrap(),
            before + 1,
            "the revoked registration is queued before the device revoke"
        );
        assert!(
            session
                .client
                .intended_network_connector_networks(device)
                .unwrap()
                .is_empty(),
            "the queued revoked registration is the newest intent"
        );
        assert_eq!(server.await.unwrap().len(), 5);
    }

    #[tokio::test]
    async fn disable_uses_the_journaled_networks_when_the_worker_is_unreachable() {
        let connector = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let device: peppy_client_core::DeviceId = connector.to_string().parse().unwrap();
        let (origin, listener) = bind_fake_server().await;
        let fixture = crate::tests::fixture_at(&origin);
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        peppy_client_core::NetworkSeed::register(&session.client, device, vec!["whatsapp".into()])
            .unwrap();
        let server = serve_json(
            listener,
            vec![
                ("200 OK", owner_roster(&fixture.binding.device_id)),
                ("200 OK", status_json(connector, false, true)),
                ("200 OK", vault_json(&fixture.binding, true)),
                ("200 OK", "{}".into()),
                ("200 OK", status_json(connector, false, false)),
            ],
        );
        let before = session.client.pending_outbox_count().unwrap();

        disable_connector(&session).await.unwrap();
        assert_eq!(session.client.pending_outbox_count().unwrap(), before + 1);
        assert!(session
            .client
            .intended_network_connector_networks(device)
            .unwrap()
            .is_empty());
        assert_eq!(server.await.unwrap().len(), 5);
    }

    #[tokio::test]
    async fn disable_on_old_server_revokes_device_without_enqueuing_owner_event() {
        let connector = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap();
        let device = client_device(connector).unwrap();
        let (origin, listener) = bind_fake_server().await;
        let fixture = crate::tests::fixture_at(&origin);
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        peppy_client_core::NetworkSeed::register(&session.client, device, vec!["whatsapp".into()])
            .unwrap();
        let server = serve_json(
            listener,
            vec![
                ("200 OK", owner_roster(&fixture.binding.device_id)),
                ("200 OK", status_json(connector, false, true)),
                ("200 OK", vault_json(&fixture.binding, false)),
                ("200 OK", "{}".into()),
                ("200 OK", status_json(connector, false, false)),
            ],
        );
        let before = session.client.pending_outbox_count().unwrap();
        disable_connector(&session).await.unwrap();
        assert_eq!(session.client.pending_outbox_count().unwrap(), before);
        assert!(
            server.await.unwrap()[3].starts_with(&format!("POST /v1/devices/{connector}/revoke "))
        );
    }

    #[test]
    fn registration_comparison_ignores_network_order() {
        let a = vec!["whatsapp".to_owned(), "signal".to_owned()];
        let b = vec!["signal".to_owned(), "whatsapp".to_owned()];
        assert!(same_networks(&a, &b));
        assert!(!same_networks(&a, &["whatsapp".to_owned()]));
        assert!(same_networks(&[], &[]));
    }
}
