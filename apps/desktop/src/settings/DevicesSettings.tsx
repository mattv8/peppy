import { useCallback, useEffect, useRef, useState } from "react";
import { Modal, Plus } from "@peppy/desktop-ui";
import { bridge, type DeviceRosterView, type ManagedDeviceView } from "../bridge/bridge";
import { CONNECTOR_MANAGED_TEXT, errorCode, errorMessage } from "../bridge/bridgeErrors";
import { peppyCopy } from "../generated/peppyCopy";
import { formatRelativeAge } from "../shared/relativeAge";
import { McpDeviceSettings } from "./McpDeviceSettings";
import { DeviceRenameDialog } from "./DeviceRenameDialog";
import "./device-settings.css";

export const deviceKind = (kind: string | null) => ({ android: "Android", ios: "iPhone or iPad", desktop: "Desktop", browser: "Browser" }[kind ?? ""] ?? "Unknown platform");
const deviceRole = (role: string) => ({ owner: "Owner", gateway: "Phone gateway", device: "Device" }[role] ?? "Unknown role");
const deviceName = (device: ManagedDeviceView) => device.name.trim() || "Unnamed device";
const presenceLabel = (device: ManagedDeviceView) => {
  if (!device.presence) return "Status unknown";
  if (device.presence.state === "connected") return "Connected";
  if (device.presence.state === "never") return "Never connected";
  const seconds = device.presence.last_seen_age_seconds;
  if (seconds === null) return "Status unknown";
  return `Last seen ${formatRelativeAge(seconds)} ago`;
};
/** While the account is read-only, a stale phone is expected: its writes are refused, so the age is neutral. */
const presenceState = (device: ManagedDeviceView, accountPaused: boolean) => {
  if (!device.presence) return "unknown";
  if (device.presence.state === "never") return "never";
  if (device.presence.state === "connected") return "connected";
  return accountPaused ? "paused" : "delayed";
};
const DEVICES_DESCRIPTION = "Devices can access this encrypted vault. Removing a device revokes server access; it does not erase local data or secrets.";
const OFFLINE_REMOVE_ERROR = "The device may not have been removed because the server is offline. The list refreshes when Peppy reconnects, or you can retry now.";
const loadError = (error: unknown) => errorMessage(error) ?? "The device roster could not be loaded.";
const revokeError = (error: unknown) => {
  const code = errorCode(error) ?? "";
  if (code === "owner_required") return "Only an owner can remove another device.";
  if (code === "last_active_owner") return "At least one active owner must remain.";
  if (code === "device_already_revoked") return "This device was already removed.";
  if (code === "device_not_found") return "This device is no longer enrolled.";
  if (code === "invalid_bearer") return "This device no longer has permission to manage the roster.";
  if (code === "app-locked" || code === "app_lock") return "Unlock this app before managing devices.";
  if (code === "connector_managed") return CONNECTOR_MANAGED_TEXT;
  return "The removal outcome is unknown. The roster was reloaded to check it.";
};

const promotionError = (error: unknown) => {
  switch (errorCode(error)) {
    case "wrong-passphrase": return peppyCopy.owner_promotion_wrong_phrase;
    case "operation_not_permitted": return peppyCopy.owner_promotion_read_only;
    case "promotion_limited": return peppyCopy.owner_promotion_limited;
    case "device_not_eligible": return peppyCopy.owner_promotion_ineligible;
    case "stale_device_epoch": return peppyCopy.owner_promotion_stale_epoch;
    case "secure-store-unavailable": return peppyCopy.owner_promotion_storage_unavailable;
    case "hosted-session-required": return peppyCopy.owner_promotion_account_required;
    case "offline": return peppyCopy.owner_promotion_offline;
    default: return peppyCopy.owner_promotion_failed;
  }
};

export function DevicesSettings({ serverOffline = false, accountReadOnly = false, browserHost = false, sessionKey = "unavailable", unlocked = false, ownerPromotionSupported = false, localOwnerMetadataPending = false, onOwnerPromoted, onAddDevice, onOpenConnectedApps }: { onOpenConnectedApps?: () => void; serverOffline?: boolean; accountReadOnly?: boolean; browserHost?: boolean; sessionKey?: string; unlocked?: boolean; ownerPromotionSupported?: boolean; localOwnerMetadataPending?: boolean; onOwnerPromoted?: () => void; onAddDevice?: () => void }) {
  const [roster, setRoster] = useState<DeviceRosterView | null>(null);
  const [promotionForm, setPromotionForm] = useState(false);
  const [phrase, setPhrase] = useState("");
  const [promotionPending, setPromotionPending] = useState(false);
  const promotionPendingRef = useRef(false);
  const promotionButton = useRef<HTMLButtonElement>(null);
  const promotionPassphrase = useRef<HTMLInputElement>(null);
  const restorePromotionFocus = useRef(false);
  const [promotionMessage, setPromotionMessage] = useState("");
  const [promotionFailure, setPromotionFailure] = useState("");
  const [loading, setLoading] = useState(true);
  const [target, setTarget] = useState<ManagedDeviceView | null>(null);
  const [renameTarget, setRenameTarget] = useState<ManagedDeviceView | null>(null);
  const [pending, setPending] = useState(false);
  const pendingRef = useRef(false);
  const [error, setError] = useState("");
  const [offlineFromFailure, setOfflineFromFailure] = useState(false);
  const [loadFailed, setLoadFailed] = useState(false);
  const [mcpDeviceId, setMcpDeviceId] = useState<string | null>(null);
  const [connectorDeviceId, setConnectorDeviceId] = useState<string | null>(null);
  /** The last removal was refused because the device is the connector; the error offers a route to Connected apps. */
  const [connectorManaged, setConnectorManaged] = useState(false);
  useEffect(() => {
    if (browserHost || !bridge.connectors_status) return;
    let active = true;
    void bridge.connectors_status().then(status => { if (active) setConnectorDeviceId(status.deviceId ?? null); }).catch(() => undefined);
    return () => { active = false; };
  }, [browserHost]);
  const [mcpRefreshToken, setMcpRefreshToken] = useState(0);
  const mounted = useRef(true);
  const loadSequence = useRef(0);
  const invoker = useRef<HTMLButtonElement | null>(null);
  const titleHeading = useRef<HTMLHeadingElement>(null);
  const previousServerOffline = useRef(serverOffline);
  const offline = serverOffline || offlineFromFailure;
  /* Server-offline takes precedence: the offline wording stays exactly as before. */
  const accountPaused = accountReadOnly && !serverOffline;
  const addDeviceNote = offline ? "Unavailable while offline." : !unlocked ? "Unlock Peppy to add a device." : accountReadOnly ? "Adding devices is paused while the account is read-only." : "";

  const load = useCallback(async () => {
    const sequence = ++loadSequence.current;
    setLoading(true);
    try {
      const next = await bridge.list_devices();
      if (mounted.current && sequence === loadSequence.current) {
        setRoster(next);
        setError("");
        setOfflineFromFailure(false);
        setLoadFailed(false);
      }
      return true;
    } catch (error) {
      if (mounted.current && sequence === loadSequence.current) {
        setLoadFailed(true);
        if (errorCode(error) === "offline") {
          setOfflineFromFailure(true);
          setError("");
        } else setError(loadError(error));
      }
      return false;
    } finally {
      if (mounted.current && sequence === loadSequence.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    mounted.current = true;
    void load();
    return () => { mounted.current = false; };
  }, [load]);
  useEffect(() => {
    if (previousServerOffline.current && !serverOffline) void load();
    previousServerOffline.current = serverOffline;
  }, [load, serverOffline]);
  useEffect(() => {
    if (offline && target && !pending) setTarget(null);
  }, [offline, pending, target]);
  useEffect(() => {
    if (promotionForm) promotionPassphrase.current?.focus();
    else if (restorePromotionFocus.current) {
      promotionButton.current?.focus();
      restorePromotionFocus.current = false;
    }
  }, [promotionForm]);

  const current = roster?.devices.find(device => device.id === roster.currentDeviceId);
  const canPromote = unlocked && ownerPromotionSupported && current && !current.revoked && (current.role !== "owner" || localOwnerMetadataPending) && typeof bridge.enrollment_promote_owner === "function";
  const promote = async (passphrase?: string) => {
    if (!canPromote || offline || accountReadOnly || promotionPendingRef.current) return;
    promotionPendingRef.current = true;
    setPromotionPending(true);
    setPhrase("");
    setPromotionFailure("");
    setPromotionMessage("");
    try {
      const result = browserHost ? await bridge.enrollment_promote_owner!(passphrase) : await bridge.enrollment_promote_owner!();
      if (result.outcome === "cancelled") return;
      setPhrase("");
      setPromotionForm(false);
      await load();
      onOwnerPromoted?.();
      setPromotionMessage(result.outcome === "already_owner" ? peppyCopy.owner_promotion_already_owner : peppyCopy.owner_promotion_success);
    } catch (error) {
      setPromotionFailure(promotionError(error));
    } finally {
      promotionPendingRef.current = false;
      setPromotionPending(false);
    }
  };
  const activeOwners = roster?.devices.filter(device => !device.revoked && device.role === "owner") ?? [];
  const canRemove = (device: ManagedDeviceView) => current?.role === "owner" && !current.revoked && device.id !== roster?.currentDeviceId && !device.revoked && (device.role !== "owner" || activeOwners.length > 1);
  const canRename = (device: ManagedDeviceView) => !!current && !current.revoked && !device.revoked;
  const openRename = (device: ManagedDeviceView, opener: HTMLButtonElement) => { invoker.current = opener; setRenameTarget(device); };
  const restriction = (device: ManagedDeviceView) => {
    if (current?.revoked) return "This device no longer has access to manage the roster.";
    if (!current) return "This device is not listed in the roster.";
    if (device.id === roster?.currentDeviceId) return "This device cannot remove itself here.";
    if (current?.role !== "owner") return "Only an owner can remove another device.";
    if (device.role === "owner" && activeOwners.length <= 1) return "At least one active owner must remain.";
    return "";
  };
  const close = () => { if (!pendingRef.current) setTarget(null); };
  const remove = async () => {
    if (!target || pendingRef.current || offline) return;
    pendingRef.current = true;
    setPending(true);
    setConnectorManaged(false);
    const selected = target;
    try {
      await bridge.revoke_device(selected.id);
      setMcpRefreshToken(token => token + 1);
      if (!await load()) setError("Removal was accepted, but the latest roster could not be loaded. Reload before managing devices again.");
    } catch (error) {
      if (errorCode(error) === "offline") {
        if (mounted.current) {
          setOfflineFromFailure(true);
          setError(OFFLINE_REMOVE_ERROR);
        }
        return;
      }
      const message = revokeError(error);
      const reloaded = await load();
      if (mounted.current) {
        setConnectorManaged(errorCode(error) === "connector_managed");
        setError(reloaded ? message : `${message} The latest roster could not be loaded.`);
      }
    } finally {
      pendingRef.current = false;
      if (mounted.current) { setPending(false); setTarget(null); }
    }
  };
  const rows = (revoked: boolean) => roster?.devices.filter(device => device.revoked === revoked) ?? [];
  const row = (device: ManagedDeviceView) => <li id={`device-${device.id}`} key={device.id} data-device-id={device.id}>
    <div data-device-details={device.id}>
      <strong>{deviceName(device)}</strong>
      <span data-device-metadata={device.id}>
        <span data-device-badge="platform">{deviceKind(device.kind)}</span>
        <span data-device-badge="role">{deviceRole(device.role)}</span>
        <span data-device-badge="enrollment">{device.revoked ? "Removed" : "Active"}</span>
        {device.id === roster?.currentDeviceId && <span data-device-badge="current">This device</span>}
        {!device.revoked && <span data-device-badge="presence" data-presence-state={presenceState(device, accountPaused)}>{presenceLabel(device)}</span>}
        {!device.revoked && device.settingUp && device.presence?.state === "connected" && <span data-device-badge="setup" data-setup-state="importing">{peppyCopy.devices_setting_up_badge}</span>}
        {accountPaused && device.role === "gateway" && !device.revoked && <span data-device-badge="account-paused">{peppyCopy.devices_sending_paused_badge}</span>}
      </span>
      {device.kind === "ios" && !device.revoked && <small data-ios-sms-note>Can't send SMS through Peppy on iPhone</small>}
      {!device.revoked && device.settingUp && device.presence?.state === "connected" && <small data-device-setup-note={device.id}>{peppyCopy.devices_setting_up_note}</small>}
      {!device.revoked && !canRemove(device) && <small>{restriction(device)}</small>}
    </div>
    <span data-device-actions={device.id}>
      {canRename(device) && (offline ? <small data-rename-offline={device.id}>Unavailable while offline</small> : <button id={`device-rename-${device.id}`} className="secondary-button" type="button" aria-label={`Rename ${deviceName(device)}`} onClick={event => openRename(device, event.currentTarget)}>Rename</button>)}
      {canRemove(device) && !offline && device.id === connectorDeviceId && <button id={`device-connector-turn-off-${device.id}`} className="secondary-button" type="button" onClick={() => onOpenConnectedApps?.()}>Turn off in Connected apps</button>}
      {canRemove(device) && !offline && device.id !== connectorDeviceId && <button id={`device-remove-${device.id}`} className="secondary-button" type="button" aria-label={`Remove ${deviceName(device)}`} disabled={pending} onClick={event => { invoker.current = event.currentTarget; setTarget(device); }}>Remove</button>}
    </span>
  </li>;

  return <section id="settings-devices" className="settings-card" data-settings-section="devices" aria-labelledby="settings-devices-title" aria-busy={loading}>
    <h2 id="settings-devices-title" ref={titleHeading} tabIndex={-1}>Devices</h2>
    {onAddDevice ? <div id="devices-intro-row" className="settings-action-row">
      <div data-devices-intro-copy className="settings-action-row-copy">
        <p className="settings-note">{DEVICES_DESCRIPTION}</p>
        {addDeviceNote && <span id="devices-add-device-note" className="settings-note">{addDeviceNote}</span>}
      </div>
      <div className="settings-action-row-actions">
        <button id="devices-add-device" type="button" className="secondary-button" disabled={Boolean(addDeviceNote)} aria-describedby={addDeviceNote ? "devices-add-device-note" : undefined} onClick={onAddDevice}><Plus size={14} strokeWidth={1.75} aria-hidden />Add new device</button>
      </div>
    </div> : <p className="settings-note">{DEVICES_DESCRIPTION}</p>}
    {canPromote && <section id="devices-owner-promotion" className="settings-subsection" aria-labelledby="devices-owner-promotion-title">
      <h3 id="devices-owner-promotion-title">{peppyCopy.owner_promotion_title}</h3>
      <p>{peppyCopy.owner_promotion_intro}</p>
      <ul id="devices-owner-promotion-consequences" className="settings-note">
        <li>{peppyCopy.owner_promotion_manage}</li>
        <li>{peppyCopy.owner_promotion_phrase_consequence}</li>
        <li>{peppyCopy.owner_promotion_duration}</li>
      </ul>
      {(offline || accountReadOnly) && <p id="devices-owner-promotion-notice" className="settings-note">{offline ? peppyCopy.owner_promotion_offline : peppyCopy.owner_promotion_read_only}</p>}
      {!promotionForm && <button ref={promotionButton} id="devices-promote-owner-button" type="button" className="secondary-button" disabled={offline || accountReadOnly || promotionPending} aria-describedby={offline || accountReadOnly ? "devices-owner-promotion-notice" : undefined} onClick={() => browserHost ? setPromotionForm(true) : void promote()}>{peppyCopy.owner_promotion_submit}</button>}
      {browserHost && promotionForm && <form id="devices-promote-owner-form" onSubmit={event => { event.preventDefault(); void promote(phrase); }}>
        <p className="settings-note">{peppyCopy.owner_promotion_prompt_hint}</p>
        <div className="settings-field" data-owner-promotion-field>
          <label htmlFor="devices-promote-owner-passphrase">{peppyCopy.passphrase_field}</label>
          <input ref={promotionPassphrase} id="devices-promote-owner-passphrase" type="password" autoComplete="off" disabled={promotionPending} value={phrase} aria-invalid={promotionFailure ? true : undefined} aria-describedby={promotionFailure ? "devices-owner-promotion-error" : undefined} onChange={event => setPhrase(event.target.value)} />
        </div>
        <div className="settings-action-row-actions" data-owner-promotion-actions>
          <button id="devices-promote-owner-submit" type="submit" className="primary-button" disabled={!phrase || offline || accountReadOnly || promotionPending}>{peppyCopy.owner_promotion_submit}</button>
          <button id="devices-promote-owner-cancel" type="button" className="secondary-button" disabled={promotionPending} onClick={() => { setPhrase(""); restorePromotionFocus.current = true; setPromotionForm(false); setPromotionFailure(""); }}>{peppyCopy.cancel}</button>
        </div>
      </form>}
      {promotionFailure && <p id="devices-owner-promotion-error" role="alert" className="settings-error">{promotionFailure}</p>}
    </section>}
    <p id="devices-owner-promotion-status" role="status" className="settings-note">{promotionMessage}</p>
    {offline && <p id="devices-offline-notice" data-devices-offline-notice role="status" className="settings-note">{roster ? "Server offline. Showing the last loaded list; removing devices is unavailable." : "Server offline. The device list will load when the server is back."}</p>}
    {error && <p id="devices-error" role="alert" className="settings-error" data-devices-remove-error={error === OFFLINE_REMOVE_ERROR || undefined}>{error}</p>}
    {error && connectorManaged && <button id="devices-connector-managed-link" type="button" className="link-button" onClick={() => onOpenConnectedApps?.()}>Open Connected apps</button>}
    {accountPaused && roster && <p id="devices-read-only-caption" data-devices-read-only-caption className="settings-note">{peppyCopy.devices_read_only_caption}</p>}
    {loading && <p id="devices-loading" role="status">Loading devices…</p>}
    {!loading && (!roster || offline || loadFailed) && <button id="devices-retry" className="secondary-button" type="button" onClick={() => void load()}>Retry loading devices</button>}
    {roster && <div aria-hidden={target || renameTarget ? "true" : undefined} inert={target || renameTarget ? true : undefined}>
      {!rows(false).length && !rows(true).length && <p id="devices-empty">No devices enrolled.</p>}
      <ul id="devices-active-list" aria-label="Active devices">
        {rows(false).filter(device => device.id !== mcpDeviceId).map(row)}
        <McpDeviceSettings
          roster={roster}
          serverOffline={offline}
          accountReadOnly={accountReadOnly}
          browserHost={browserHost}
          sessionKey={sessionKey}
          unlocked={unlocked}
          refreshToken={mcpRefreshToken}
          onDeviceId={setMcpDeviceId}
          onMutation={async () => { await load(); setMcpRefreshToken(token => token + 1); }}
          onRename={openRename}
          onRemove={(device, opener) => { invoker.current = opener; setTarget(device); }}
        />
      </ul>
      {rows(true).length > 0 && <details id="devices-removed" className="settings-disclosure">
        <summary>Previously removed</summary>
        <ul id="devices-removed-list" aria-label="Previously removed devices">{rows(true).map(row)}</ul>
      </details>}
    </div>}
    {target && <Modal id="device-revoke-dialog" title={`Remove ${deviceName(target)}?`} busy={pending} onDismiss={close} opener={invoker} focusFallback={titleHeading} actions={<>
      <button type="button" className="secondary-button" disabled={pending} onClick={close}>Cancel</button>
      <button type="button" className="primary-button" disabled={pending} aria-busy={pending || undefined} onClick={() => void remove()}>Remove device</button>
    </>}>
      {mcpDeviceId === target.id ? <p>Removing Peppy MCP fences its grants and device access, stops its runtime, and starts managed cleanup. Cleanup is reported separately; external copies cannot be erased. Re-enable it to approve a new server client.</p> : <>
        <p>Server access is revoked. Local data and secrets are not erased. Reconnecting requires enrollment.</p>
        {target.role === "gateway" && <p>{peppyCopy.devices_remove_gateway_note}</p>}
      </>}
    </Modal>}
    {renameTarget && <DeviceRenameDialog device={renameTarget} displayName={renameTarget.id === mcpDeviceId ? renameTarget.name.trim() || "Peppy MCP" : deviceName(renameTarget)} offline={offline} opener={invoker} focusFallback={titleHeading} onClose={() => setRenameTarget(null)} onOffline={() => setOfflineFromFailure(true)} onFinished={async message => { setMcpRefreshToken(token => token + 1); const loaded = await load(); setError(message ?? (loaded ? "" : "The device was renamed, but the latest roster could not be loaded.")); }} />}
  </section>;
}
