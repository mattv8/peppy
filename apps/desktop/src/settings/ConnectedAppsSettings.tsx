import { useCallback, useEffect, useRef, useState } from "react";
import { ExternalLink, Info, Lock, Modal, NetworkGlyph, Plus, RefreshCw, Smartphone, TriangleAlert } from "@peppy/desktop-ui";
import type { ConnectorAccount, ConnectorsStatusView } from "@peppy/desktop-ui/bridge-contracts";
import { bridge, type DeviceRosterView } from "../bridge/bridge";
import { deviceKind } from "./DevicesSettings";
import { errorText } from "../bridge/bridgeErrors";
import { ConnectorCustodyConsent } from "../connectors/ConnectorCustodyConsent";
import { ConnectorSignin, type SigninNetwork } from "../connectors/ConnectorSignin";
import { accountActions, accountBadge, accountDetail, accountKey, connectorBadge, connectorCardState, initials, networkNamesText } from "../connectors/connectorDisplay";
import "../connectors/connectors.css";

const CONNECTED_APPS_GUIDE_URL = "https://peppy.pro/docs/connected-apps";
const POLL_INTERVAL_MS = 5_000;
/** The MCP budget: 24 polls at 5 s, then the card asks for Refresh. */
const MAX_STATUS_POLLS = 24;

/** A request from the composer's "Sign in again": open this account's sign-in here (UX §9). */
export type ConnectorSigninRequest = { network: string; accountId: string; nonce: number };

type ConnectedAppsSettingsProps = {
  configuredOrigin?: string;
  hosted?: boolean;
  sessionScopeId?: string;
  /** Unlock is required before connected apps can be managed. */
  locked: boolean;
  serverOffline: boolean;
  accountReadOnly: boolean;
  onOpenDevices(): void;
  /** Opens this account's sign-in when the person can manage it; otherwise the section shows with no modal. */
  signinRequest?: ConnectorSigninRequest;
  onSigninRequestHandled?(nonce: number): void;
  onStatus?(status: ConnectorsStatusView, transition?: "revoked"): void;
};

type SigninTarget = { network: SigninNetwork; reauthAccount?: ConnectorAccount };

const serverHost = (origin: string | undefined): string => {
  if (!origin) return "your server";
  try { return new URL(origin).host; } catch { return origin; }
};

export function ConnectedAppsSettings(props: ConnectedAppsSettingsProps) {
  const scope = JSON.stringify([props.sessionScopeId, props.locked]);
  const currentScope = useRef(scope);
  const blockedRequest = useRef<number | undefined>(undefined);
  if (currentScope.current !== scope) blockedRequest.current = props.signinRequest?.nonce;
  currentScope.current = scope;
  useEffect(() => {
    currentScope.current = scope;
    return () => { currentScope.current = ""; };
  }, [scope]);
  const isCurrent = useCallback(() => currentScope.current === scope, [scope]);
  const signinRequest = props.signinRequest?.nonce === blockedRequest.current ? undefined : props.signinRequest;
  return <ConnectedAppsSession key={scope} {...props} signinRequest={signinRequest} isCurrent={isCurrent} />;
}

function ConnectedAppsSession({ configuredOrigin, hosted = false, locked, serverOffline, accountReadOnly, onOpenDevices, signinRequest, onSigninRequestHandled, onStatus, isCurrent }: ConnectedAppsSettingsProps & { isCurrent(): boolean }) {
  const [status, setStatus] = useState<ConnectorsStatusView>();
  const [accounts, setAccounts] = useState<ConnectorAccount[]>([]);
  const [accountsLoaded, setAccountsLoaded] = useState(false);
  const handledSigninNonce = useRef(0);
  const [owner, setOwner] = useState(false);
  const [loadError, setLoadError] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [enablePending, setEnablePending] = useState(false);
  const [notice, setNotice] = useState("");
  const [consentOpen, setConsentOpen] = useState(false);
  const [helpOpen, setHelpOpen] = useState(false);
  const [signin, setSignin] = useState<SigninTarget | null>(null);
  const [signOutTarget, setSignOutTarget] = useState<{ network: string; accountId: string } | null>(null);
  const signOutCancel = useRef<HTMLButtonElement>(null);
  /** The device roster already loaded for the owner check; waiting rows read their platform from it. */
  const [roster, setRoster] = useState<DeviceRosterView>();
  /** Focus goes to Cancel once, when the confirm opens; later renders leave wherever the person moved it. */
  useEffect(() => {
    if (signOutTarget) signOutCancel.current?.focus();
  }, [signOutTarget]);
  const [signOutPending, setSignOutPending] = useState(false);
  const [rowError, setRowError] = useState<{ network: string; accountId: string; message: string } | null>(null);
  const [pollsExhausted, setPollsExhausted] = useState(false);
  const [disableOpen, setDisableOpen] = useState(false);
  const [disablePending, setDisablePending] = useState(false);
  const [disableError, setDisableError] = useState(false);
  const disableButton = useRef<HTMLButtonElement>(null);
  const pollCount = useRef(0);
  const helpOpener = useRef<HTMLButtonElement>(null);
  const refreshButton = useRef<HTMLButtonElement>(null);
  const setupButton = useRef<HTMLButtonElement>(null);
  const signinOpener = useRef<HTMLButtonElement | null>(null);
  const mounted = useRef(false);
  const statusGeneration = useRef(0);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  const loadAccounts = useCallback(async () => {
    if (!mounted.current || !isCurrent()) return;
    const list = await bridge.connector_accounts!();
    if (!mounted.current || !isCurrent()) return;
    setAccounts(list.accounts);
    setAccountsLoaded(true);
  }, [isCurrent]);

  /** Reloads the status, and the accounts when the connector is on and the person owns the server. */
  const loadStatus = useCallback(async (isOwner: boolean) => {
    if (!mounted.current || !isCurrent()) return;
    const generation = ++statusGeneration.current;
    setRefreshing(true);
    try {
      const next = await bridge.connectors_status!();
      if (!mounted.current || !isCurrent() || generation !== statusGeneration.current) return;
      setStatus(next);
      onStatus?.(next);
      setLoadError(false);
      if (isOwner && next.enabled) await loadAccounts();
    } catch {
      if (mounted.current && isCurrent() && generation === statusGeneration.current) setLoadError(true);
    } finally {
      if (mounted.current && isCurrent() && generation === statusGeneration.current) setRefreshing(false);
    }
  }, [loadAccounts, isCurrent, onStatus]);

  useEffect(() => {
    if (locked) return;
    let active = true;
    void (async () => {
      let isOwner = false;
      let loaded: DeviceRosterView | undefined;
      try {
        const next: DeviceRosterView = await bridge.list_devices();
        loaded = next;
        const current = next.devices.find(device => device.id === next.currentDeviceId);
        isOwner = current?.role === "owner" && !current.revoked;
      } catch {
        isOwner = false;
      }
      if (!active) return;
      setRoster(loaded);
      setOwner(isOwner);
      await loadStatus(isOwner).catch(() => undefined);
    })();
    return () => { active = false; };
  }, [locked, loadStatus]);

  const networks = status?.networks ?? [];
  const cardState = connectorCardState({ status, loadError, locked, owner, starting: enablePending });
  const reconnecting = hosted && status?.enabled && (status.status === "unavailable" || !status.workerReachable);
  const hostedPending = hosted && status?.enabled && (cardState === "not-configured" || (reconnecting && (cardState === "waiting" || cardState === "ready")));
  const waiting = cardState === "waiting" || cardState === "starting" || Boolean(reconnecting) || (status?.enabled && accounts.some(account => account.state === "connecting"));

  /** While the connector sets up or waits for devices, the status refreshes every 5 s, up to the poll budget. */
  useEffect(() => {
    if (!waiting) {
      pollCount.current = 0;
      setPollsExhausted(false);
      return;
    }
    const timer = window.setInterval(() => {
      pollCount.current += 1;
      if (pollCount.current > MAX_STATUS_POLLS) {
        window.clearInterval(timer);
        setPollsExhausted(true);
        return;
      }
      void loadStatus(owner).catch(() => undefined);
    }, POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [waiting, owner, loadStatus]);

  const reportRefreshError = (reason: unknown) => setNotice(errorText(reason));

  const enabledAccounts = (network: string) => accounts.filter(account => account.network === network);
  const readOnly = accountReadOnly || cardState === "readonly";
  /** Whatever the server reports (no worker config, unreachable worker, waiting, read-only), an enabled connector can be turned off by its owner while the app is unlocked. */
  const canTurnOff = owner && !locked && Boolean(status?.enabled);
  const offlineOrReadOnlyReason = serverOffline
    ? "Connected apps can't be changed while the server is offline."
    : accountReadOnly ? "Connected apps can't be turned on while this account is read-only." : undefined;

  const signOut = async (account: ConnectorAccount) => {
    setSignOutPending(true);
    setRowError(null);
    try {
      await bridge.connector_logout!({ network: account.network, accountId: account.accountId });
      if (!mounted.current || !isCurrent()) return;
      setSignOutTarget(null);
      setNotice(`Signed out ${account.displayName} from ${networkName(account.network)}.`);
      await loadAccounts();
    } catch {
      setRowError({ network: account.network, accountId: account.accountId, message: "Couldn't sign out. Try again." });
    } finally {
      setSignOutPending(false);
    }
  };

  /** Turning off goes through `connector_disable` only: the native revoke refuses the connector device. */
  const turnOff = async () => {
    statusGeneration.current += 1;
    setRefreshing(false);
    setDisablePending(true);
    setDisableError(false);
    try {
      const next = await bridge.connector_disable!();
      if (!mounted.current || !isCurrent()) return;
      statusGeneration.current += 1;
      setRefreshing(false);
      setStatus(next);
      onStatus?.(next, "revoked");
      setDisableOpen(false);
      setNotice(hosted ? "Connector revoked. Provider cleanup may still be pending. If WhatsApp still lists Peppy under Linked devices, remove it there." : "Turned off connected apps.");
      void loadAccounts().catch(() => undefined);
    } catch {
      setDisableError(true);
    } finally {
      setDisablePending(false);
    }
  };

  const networkName = (id: string) => networks.find(network => network.id === id)?.name ?? id;

  const openSignin = (network: SigninNetwork, reauthAccount?: ConnectorAccount, opener?: HTMLButtonElement | null) => {
    signinOpener.current = opener ?? null;
    setSignin({ network, reauthAccount });
  };

  const onSignedIn = (displayName: string) => {
    if (!mounted.current || !isCurrent()) return;
    setNotice(`Added ${displayName}.`);
    void loadAccounts().catch(reportRefreshError);
  };

  const serverOriginText = configuredOrigin ?? "";
  const connectorLabel = hosted ? "Connector by Peppy" : `Connector on ${serverHost(serverOriginText)}`;
  const introNames = networks.map(network => network.name);
  const intro = introNames.length > 0
    ? `Bring ${networkNamesText(introNames)} conversations into Peppy, next to your texts. They sync to all your devices.`
    : "Bring conversations from other chat apps into Peppy, next to your texts. They sync to all your devices.";
  const badge = status ? connectorBadge(status) : undefined;
  /** The platform text Devices shows for a device; undefined when the roster does not list it (the row keeps its name). */
  const platformOf = (deviceId: string) => {
    const found = roster?.devices.find(item => item.id === deviceId);
    return found ? deviceKind(found.kind) : undefined;
  };

  /** Opens the requested account's sign-in once status and accounts are known. A request the person cannot manage is dropped: the section shows, with no modal. */
  useEffect(() => {
    if (!signinRequest || signinRequest.nonce === handledSigninNonce.current || !status) return;
    if (owner && status.enabled && !accountsLoaded) return;
    handledSigninNonce.current = signinRequest.nonce;
    onSigninRequestHandled?.(signinRequest.nonce);
    const account = accounts.find(item => item.network === signinRequest.network && item.accountId === signinRequest.accountId);
    const manageable = owner && !readOnly && !serverOffline && cardState === "ready" && account !== undefined && accountActions(account.state).signInAgain;
    if (!account || !manageable) return;
    const network = status.networks.find(item => item.id === account.network);
    openSignin({ id: account.network, name: network?.name ?? account.network, loginFlows: network?.loginFlows }, account);
  }, [signinRequest, status, accounts, accountsLoaded, owner, readOnly, serverOffline, cardState, onSigninRequestHandled]);

  return (
    <section id="settings-connected-apps" className="settings-card" data-settings-section="connected-apps" data-connector-state={hostedPending && reconnecting ? "reconnecting" : cardState} aria-labelledby="settings-connected-apps-title">
      <div className="settings-heading-row">
        <h2 id="settings-connected-apps-title" tabIndex={-1}>Connected apps</h2>
        <button id="connected-apps-help-open" ref={helpOpener} type="button" className="info-button" aria-label="About connected apps" aria-haspopup="dialog" onClick={() => setHelpOpen(true)}>
          <Info size={14} aria-hidden />
        </button>
        <span className="settings-heading-end" />
        <button id="connected-apps-refresh" ref={refreshButton} type="button" className="info-button" aria-label="Refresh connected apps" aria-disabled={refreshing || undefined} onClick={() => { if (!refreshing) { setPollsExhausted(false); void loadStatus(owner).catch(reportRefreshError); } }}>
          <RefreshCw size={14} aria-hidden className={refreshing ? "connected-apps-spinning" : undefined} data-motion={refreshing ? "live" : undefined} />
        </button>
      </div>
      <p id="connected-apps-intro">{intro}</p>

      {cardState === "locked" && <p id="connected-apps-locked" className="settings-note"><Lock size={12} aria-hidden /> Unlock Peppy to manage connected apps.</p>}
      {cardState === "loading" && <p id="connected-apps-loading" className="settings-note" role="status">Checking connected apps…</p>}
      {cardState === "load-error" && <div id="connected-apps-retry-panel" className="connected-apps-inline">
        <p className="settings-error" role="alert">Couldn't check connected apps.</p>
        <button id="connected-apps-retry" type="button" className="secondary-button" onClick={() => { setLoadError(false); void loadStatus(owner).catch(() => setLoadError(true)); }}>Try again</button>
      </div>}
      {hostedPending && <div id="connected-apps-hosted-pending" className="connected-apps-callout" data-tone="warning" role="status">
        {status?.status === "paused" ? "Connected apps are paused. Your conversations stay in Peppy." : "Connected apps are reconnecting. You don't need to sign in again."}
      </div>}
      {cardState === "not-configured" && !hostedPending && <div id="connected-apps-not-configured" className="connected-apps-callout">
        <Info size={16} aria-hidden />
        <div>
          <strong>Your server isn't set up for connected apps yet</strong>
          <p>The person who runs your Peppy server can add the connector. Then you can sign in here.</p>
          <button id="connected-apps-guide-link" type="button" className="link-button" onClick={() => void bridge.open_external_url?.(CONNECTED_APPS_GUIDE_URL).catch(() => undefined)}>
            <ExternalLink size={14} aria-hidden /> Connected apps guide<span className="visually-hidden"> (opens in your browser)</span>
          </button>
        </div>
      </div>}
      {cardState === "not-owner" && status && <div id="connected-apps-setup-row">
        <div><strong>{connectorLabel}</strong><small id="connected-apps-unavailable">Only an owner can turn on or manage connected apps.</small></div>
      </div>}
      {cardState === "off" && status && <div id="connected-apps-setup-row">
        <div>
          <strong>{connectorLabel}</strong>
          <small>{offlineOrReadOnlyReason ?? `Available: ${networkNamesText(introNames)}`}</small>
        </div>
        <button id="connected-apps-setup" ref={setupButton} type="button" className="secondary-button" aria-haspopup="dialog" disabled={Boolean(offlineOrReadOnlyReason)} onClick={() => setConsentOpen(true)}>Turn on</button>
      </div>}
      {cardState === "waiting" && !hostedPending && status && <div id="connected-apps-waiting" className="connected-apps-callout" data-tone="warning">
        <TriangleAlert size={16} aria-hidden />
        <div>
          <strong>{status.waitingDevices.length ? "Waiting for your devices to update" : "Finish connected apps setup"}</strong>
          <p>{status.waitingDevices.length ? "Connected apps start once every device on this vault can show them. Update Peppy on these devices, or remove the ones you no longer use:" : "Once your devices are ready, finish setup to connect these apps."}</p>
          <ul id="connected-apps-waiting-list" aria-label="Devices that need an update">
            {status.waitingDevices.map(device => (
              <li key={device.id} data-waiting-device={device.id}>
                <Smartphone size={14} aria-hidden /><b>{device.name}</b>{platformOf(device.id) && <span data-device-badge="platform">{platformOf(device.id)}</span>}<span data-connector-badge data-tone="warning">Needs update</span>
              </li>
            ))}
          </ul>
          <p className="settings-note">This list updates by itself. <button id="connected-apps-waiting-devices" type="button" className="link-button" onClick={onOpenDevices}>Open Devices</button></p>
          {!status.registered && <button id="connected-apps-finish-setup" ref={setupButton} type="button" className="secondary-button" aria-haspopup="dialog" disabled={Boolean(offlineOrReadOnlyReason)} onClick={() => setConsentOpen(true)}>Finish setup</button>}
        </div>
      </div>}
      {cardState === "starting" && <p id="connected-apps-starting" role="status">Setting up connected apps… This can take a minute or two.</p>}
      {(cardState === "ready" || cardState === "readonly") && status && <>
        {cardState === "readonly" && <div id="connected-apps-readonly" className="connected-apps-callout" data-tone="warning">
          <TriangleAlert size={16} aria-hidden />
          <div>
            <strong>Connected apps are paused</strong>
            <p>This account is read-only, so new messages from connected apps can't sync. They catch up when it's writable again.</p>
          </div>
        </div>}
        <p id="connected-apps-status"><b>Connector</b>{badge && <span data-connector-badge data-tone={badge.tone}>{badge.label}</span>}</p>
        <ul id="connected-apps-networks" aria-label="Connected apps">
          {networks.map(network => {
            const list = enabledAccounts(network.id);
            return <li key={network.id} id={`connected-network-${network.id}`} className="connected-network" data-network={network.id}>
              <div className="connected-network-header">
                <span className="connected-network-glyph" aria-hidden><NetworkGlyph network={network.id} /></span>
                <div>
                  <strong>{network.name}</strong>
                  <small>{list.length === 0 ? "No accounts yet" : `${list.length} account${list.length === 1 ? "" : "s"}`}</small>
                </div>
                {owner && !reconnecting && <button id={`connected-network-add-${network.id}`} type="button" className="secondary-button" aria-haspopup="dialog" disabled={readOnly} onClick={event => openSignin(network, undefined, event.currentTarget)}>
                  <Plus size={14} aria-hidden /> Add account
                </button>}
              </div>
              <ul className="connected-accounts" data-network-accounts={network.id} aria-label={`${network.name} accounts`}>
                {list.map(account => {
                  const key = accountKey(account.accountId);
                  const networkKey = accountKey(network.id).replace(/-/g, "_002d");
                  const rowId = `connected-account-${networkKey}-${key}`;
                  const descriptionId = `connected-signout-description-${networkKey}-${key}`;
                  const errorId = `connected-signout-error-${networkKey}-${key}`;
                  const isTarget = signOutTarget?.network === account.network && signOutTarget.accountId === account.accountId;
                  const hasError = rowError?.network === account.network && rowError.accountId === account.accountId;
                  if (isTarget) return <li key={account.accountId} id={rowId} className="connected-account" data-account={key} data-account-confirm>
                    <p id={descriptionId}>Sign out <b>{account.displayName}</b> from {network.name}? Its conversations stay in Peppy but stop updating.</p>
                    <button ref={signOutCancel} type="button" className="secondary-button" data-account-signout-cancel onClick={() => { setSignOutTarget(null); setRowError(null); }}>Cancel</button>
                    <button type="button" className="destructive-button" data-account-signout-confirm aria-describedby={descriptionId} disabled={signOutPending} onClick={() => void signOut(account)}>Sign out</button>
                    {hasError && <p id={errorId} className="settings-error" role="alert">{rowError.message}</p>}
                  </li>;
                  const displayState = reconnecting && account.state === "connected" ? "connecting" : account.state;
                  const badgeInfo = accountBadge(displayState);
                  const detail = accountDetail(displayState, network.name);
                  const actions = accountActions(displayState);
                  return <li key={account.accountId} id={rowId} className="connected-account" data-account={key} data-account-state={displayState}>
                    <span className="connected-account-avatar" aria-hidden>{initials(account.displayName)}</span>
                    <div className="connected-account-main">
                      <b>{account.displayName}</b>
                      <span data-account-badge={displayState} data-tone={badgeInfo.tone}>{badgeInfo.label}</span>
                      {detail && <small>{detail}</small>}
                      {hasError && <p className="settings-error" role="alert">{rowError.message}</p>}
                    </div>
                    <div className="connected-account-actions">
                      {owner && actions.signInAgain && <button type="button" className="secondary-button" data-account-signin-again aria-label={`Sign in to ${account.displayName} again`} aria-haspopup="dialog" disabled={readOnly} onClick={event => openSignin(network, account, event.currentTarget)}>Sign in again</button>}
                      {owner && actions.signOut && <button type="button" className="secondary-button" data-account-signout aria-label={`Sign out ${account.displayName} from ${network.name}`} disabled={readOnly} onClick={() => { setRowError(null); setSignOutTarget({ network: account.network, accountId: account.accountId }); }}>Sign out</button>}
                    </div>
                  </li>;
                })}
              </ul>
            </li>;
          })}
        </ul>
      </>}
      {canTurnOff && <div id="connected-apps-turn-off" className="connected-apps-turn-off settings-action-row">
        <div className="settings-action-row-copy">
          <p className="settings-note">{hosted ? "Turning off revokes the connector's access to this vault. Provider cleanup may still be pending." : "Turning off removes the connector from this vault and signs out its accounts."}</p>
        </div>
        <div className="settings-action-row-actions">
          <button id="connected-apps-disable" ref={disableButton} type="button" className="secondary-button" aria-haspopup="dialog" disabled={serverOffline} onClick={() => setDisableOpen(true)}>Turn off connected apps</button>
        </div>
      </div>}
      {pollsExhausted && <p id="connected-apps-polls-exhausted" className="settings-note">Still waiting. Select Refresh to check again.</p>}
      <p id="connected-apps-notice" className="settings-section-status" role="status">{notice}</p>

      {consentOpen && <ConnectorCustodyConsent
        serverOrigin={serverOriginText}
        hosted={hosted}
        opener={setupButton}
        onPendingChange={pending => { if (mounted.current && isCurrent()) { if (pending) { statusGeneration.current += 1; setRefreshing(false); } setEnablePending(pending); } }}
        onEnabled={next => { if (mounted.current && isCurrent()) { statusGeneration.current += 1; setStatus(next); onStatus?.(next); setNotice(""); if (next.enabled && owner) void loadAccounts().catch(() => undefined); } }}
        onClose={() => { if (mounted.current && isCurrent()) setConsentOpen(false); }}
      />}
      {signin && <ConnectorSignin
        isCurrent={isCurrent}
        network={signin.network}
        reauthAccount={signin.reauthAccount}
        opener={signinOpener}
        onSignedIn={onSignedIn}
        onClose={() => { if (mounted.current && isCurrent()) { setSignin(null); void loadAccounts().catch(() => undefined); } }}
      />}
      {disableOpen && <Modal
        id="connected-apps-disable-confirm"
        title="Turn off connected apps?"
        opener={disableButton}
        focusFallback={refreshButton}
        busy={disablePending}
        dismissible={!disablePending}
        onDismiss={() => setDisableOpen(false)}
        actions={<>
          <button id="connected-apps-disable-cancel" type="button" className="secondary-button" disabled={disablePending} onClick={() => setDisableOpen(false)}>Cancel</button>
          <button id="connected-apps-disable-confirm-button" type="button" className="destructive-button" aria-busy={disablePending || undefined} disabled={disablePending} onClick={() => void turnOff()}>Turn off</button>
        </>}
      >
        <div className="plugin-modal-body">
          <p id="connected-apps-disable-text">{hosted ? "Turning off revokes the connector's access to this vault. Provider cleanup may still be pending. If WhatsApp still lists Peppy under Linked devices, remove it there. Your conversations stay in Peppy but stop updating." : accounts.length > 0
            ? `Turning off removes the connector from this vault and signs out ${accounts.length} ${accounts.length === 1 ? "account" : "accounts"}: ${accounts.map(account => account.displayName).join(", ")}. Their conversations stay in Peppy but stop updating.`
            : "Turning off removes the connector from this vault. Its conversations stay in Peppy but stop updating."}</p>
          {disableError && <p id="connected-apps-disable-error" className="settings-error" role="alert">Couldn't turn off connected apps. Try again.</p>}
        </div>
      </Modal>}
      {helpOpen && <Modal id="connected-apps-help" title="About connected apps" opener={helpOpener} focusFallback={refreshButton} onDismiss={() => setHelpOpen(false)} actions={<button id="connected-apps-help-close" type="button" className="secondary-button" onClick={() => setHelpOpen(false)}>Close</button>}>
        <div className="plugin-modal-body">
          <p>Connected apps bring conversations from chat apps like WhatsApp into Peppy, next to your texts. They sync to all your devices through your encrypted vault.</p>
          <p>{hosted ? "Peppy's connector runs on Peppy's servers. To sync your connected apps, it can decrypt your whole vault: your texts, contacts and everything else in it, not only WhatsApp." : "A connector runs on your server beside Peppy. To sync, it can decrypt your vault, the same way Peppy MCP does."} Your phone still sends and receives your texts.</p>
          <p>You can read and reply to these conversations in Peppy. Reactions, typing and sending photos aren't available yet.</p>
          <p>To turn connected apps off, use Turn off connected apps on this page. Devices can't remove the connector.</p>
        </div>
      </Modal>}
    </section>
  );
}
