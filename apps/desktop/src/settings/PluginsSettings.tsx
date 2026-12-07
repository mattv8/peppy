import { useEffect, useRef, useState, type KeyboardEvent, type RefObject } from "react";
import { ExternalLink, Info, Lock, Modal, Plus, Puzzle, TriangleAlert, errorCode } from "@peppy/desktop-ui";
import { PluginSurface, stopReasonText } from "@peppy/desktop-ui/plugin-ui";
import type { InstallPreview, PluginSummary } from "@peppy/generated/plugins";
import type { PluginPhoneRules, PluginPhoneRulesEntry, PluginPhoneRulesStatus } from "@peppy/desktop-ui/bridge-contracts";
import { bridge } from "../bridge/bridge";
import type { usePlugins } from "../plugins/usePlugins";
import { GrantGroup, PluginInstallConsent, linkRepoName } from "./PluginInstallConsent";
import { PluginLinkDialog } from "./PluginLinkDialog";
import { LOAD_FAILURE_COPY, grantLists, pluginErrorText, pluginIconSrc } from "./pluginDisplay";
import { pluginDomId } from "./settingsSections";
import "./plugins.css";

export type PluginsApi = ReturnType<typeof usePlugins>;

/** A request from a plugin's frame menu: open its details, or its details in remove mode. A new object (nonce) each time. */
export type PluginSettingsRequest = { pluginId: string; mode: "details" | "remove"; nonce: number };

export type PluginsSettingsProps = {
  plugins: PluginsApi;
  /** App lock or sync is locked: the card stays and says so. */
  locked: boolean;
  pluginRequest?: PluginSettingsRequest;
};

type DetailsState = { pluginId: string; mode: "view" | "remove"; fromFrame: boolean };

/** The picker source: a package folder or a ZIP file (ux.md §2.3). */
type PackageSource = "folder" | "zip";

type LinkSource = Extract<PluginSummary["source"], { kind: "link" }>;
type Available = PluginSummary["updateAvailable"];

/** The link dialog's state; a new nonce remounts it, so each open starts clean. */
type LinkDialogRequest = { url: string; focusContinue: boolean; nonce: number };

/** A preview that needs approval, with the element consent returns focus to. */
type ConsentRequest = { preview: InstallPreview; opener: RefObject<HTMLElement | null>; fallback: RefObject<HTMLElement | null> };

const PLUGIN_GUIDE_URL = "https://peppy.pro/docs/plugins";
const ADD_ERROR_COPY = "Couldn't add this plugin. Try again.";
const CHECK_ERROR_COPY = "Couldn't check for updates. Try again.";
/** The status line after a failed manual check; the alert under it carries the reason and the retry. */
const CHECK_FAILED_STATUS = "Couldn't check for updates.";
const NEEDS_APPROVAL_COPY = "Peppy couldn't verify this plugin's files. Add it again to review its access.";

/** Opens a plugin link in the browser through the bridge. Hosts without the method simply do nothing. */
const openExternal = (url: string): void => {
  void bridge.open_external_url?.(url)?.catch(() => undefined);
};

const onOff = (enabled: boolean): string => (enabled ? "on" : "off");

const focusById = (id: string): void => document.getElementById(id)?.focus();

/** A plugin that stopped, or failed to start, keeps its switch on and its row explains why. */
const isStopped = (plugin: PluginSummary): boolean => plugin.state === "stopped" || plugin.state === "error";

const stoppedReason = (plugin: PluginSummary): string => (plugin.state === "error" ? LOAD_FAILURE_COPY : stopReasonText(plugin.stopReason));

/** The saved check time as a short date, or undefined when the stored value isn't a date. */
const formatCheckTime = (value: string): string | undefined => {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? undefined : new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" }).format(date);
};

/** The Updates status line for a link plugin. A note from this modal (just updated) shows over the saved state. */
function updateStatus(source: LinkSource, available: Available, checking: boolean, updating: boolean, note: string, checkFailed: boolean): string {
  if (checking) return "Checking for updates…";
  if (updating) return available ? `Getting version ${available.version}…` : "Getting the newest version…";
  if (checkFailed) return CHECK_FAILED_STATUS;
  if (note) return note;
  if (!source.checkUpdates) return "Update checks are off. Peppy won't tell you about new versions.";
  if (available) return `Version ${available.version} is available.`;
  if (source.lastCheckedAt) {
    const checked = formatCheckTime(source.lastCheckedAt);
    return checked ? `Up to date. Last checked ${checked}.` : "Up to date.";
  }
  return "Not checked yet.";
}

/**
 * Status after an approved install. A source-only change names where updates come from, and says it checks them only
 * when update checks are on after the change.
 */
function installedCopy(preview: InstallPreview, summary: PluginSummary): string {
  if (preview.sourceChangeOnly && summary.source.kind === "link") {
    const repo = linkRepoName(summary.source.url);
    return summary.source.checkUpdates ? `Peppy now checks ${repo} for ${summary.name} updates.` : `${summary.name} now gets updates from ${repo}.`;
  }
  return preview.kind === "update" ? `${summary.name} updated to ${summary.version}.` : `${summary.name} added.`;
}

/** Copy for a preview that is already installed with the same source. */
function sameCopy(preview: InstallPreview): string {
  const { name, version } = preview.manifest;
  return `${name} ${version} is already added and unchanged.`;
}

const omitKey = <T,>(record: Readonly<Record<string, T>>, key: string): Record<string, T> =>
  Object.fromEntries(Object.entries(record).filter(([id]) => id !== key));

/** The phones that hold this computer's rule sets for one plugin. */
const phonesOf = (rules: PluginPhoneRules[], pluginId: string): PluginPhoneRulesEntry[] => rules.find(entry => entry.pluginId === pluginId)?.phones ?? [];

type PluginRowProps = {
  plugin: PluginSummary;
  /** This computer has written phone rules for the plugin. */
  phoneRules: boolean;
  busy: boolean;
  updating: boolean;
  /** The host can check and install updates; without it the badge and Update button stay hidden. */
  canUpdate: boolean;
  rowError: string;
  /** Details for this plugin are open and announce its errors, so the row's copy stays quiet. */
  quietError: boolean;
  onToggle(plugin: PluginSummary, enabled: boolean): void;
  onReload(plugin: PluginSummary): void;
  onDetails(plugin: PluginSummary, opener: HTMLElement): void;
  onAddAgain(): void;
  onUpdate(plugin: PluginSummary): void;
  onUpdateCancel(plugin: PluginSummary): void;
};

function PluginRow({ plugin, phoneRules, busy, updating, canUpdate, rowError, quietError, onToggle, onReload, onDetails, onAddAgain, onUpdate, onUpdateCancel }: PluginRowProps) {
  const dom = pluginDomId(plugin.id);
  const stopped = isStopped(plugin);
  const approval = plugin.state === "needs_approval";
  const on = plugin.state === "enabled" || stopped;
  const iconSrc = pluginIconSrc(plugin.iconDataUrl);
  const statusId = `plugin-status-${dom}`;
  const available: Available = canUpdate && !approval ? plugin.updateAvailable : undefined;
  const updateState = updating ? "updating" : available ? "available" : undefined;
  return (
    <li id={`plugin-row-${dom}`} className="plugin-row" data-plugin-row={plugin.id} data-plugin-state={stopped ? "stopped" : approval ? "approval" : on ? "enabled" : "disabled"} data-plugin-update={updateState} aria-busy={busy || undefined}>
      {iconSrc ? (
        <img className="plugin-icon" src={iconSrc} width={28} height={28} alt="" />
      ) : (
        <span className="plugin-icon plugin-icon-fallback" style={{ width: 28, height: 28 }} aria-hidden="true"><Puzzle size={16} aria-hidden /></span>
      )}
      <div className="plugin-row-main">
        <span className="plugin-row-title">
          <span data-plugin-name>{plugin.name}</span>
          <span className="plugin-row-version" data-plugin-version>{plugin.version}</span>
          {available && <span data-plugin-badge="update">Update available</span>}
          {stopped && <span data-plugin-badge="stopped">Stopped</span>}
          {approval && <span data-plugin-badge="approval">Needs approval</span>}
          {!on && !approval && <span data-plugin-badge="off">Off</span>}
          {phoneRules && <span data-plugin-badge="phone">Rules on a phone</span>}
        </span>
        {stopped || approval ? (
          <p id={statusId} className="plugin-row-status" data-plugin-status>
            <TriangleAlert size={12} aria-hidden />
            <span>{stopped ? `Stopped. ${stoppedReason(plugin)}` : NEEDS_APPROVAL_COPY}</span>
          </p>
        ) : (
          plugin.description && <span className="plugin-row-description" data-plugin-description title={plugin.description}>{plugin.description}</span>
        )}
        {rowError && <p className="settings-error plugin-row-error" role={quietError ? undefined : "alert"}>{rowError}</p>}
      </div>
      <div className="plugin-row-actions" data-plugin-actions={plugin.id}>
        {approval && (
          <button id={`plugin-add-again-${dom}`} type="button" className="secondary-button" onClick={onAddAgain}>Add again…</button>
        )}
        {available && (
          <button
            id={`plugin-update-${dom}`}
            type="button"
            className="secondary-button"
            aria-label={`Update ${plugin.name} to ${available.version}`}
            aria-busy={updating || undefined}
            aria-disabled={busy || undefined}
            onClick={() => {
              if (!busy) onUpdate(plugin);
            }}
          >
            {updating ? "Updating…" : `Update to ${available.version}`}
          </button>
        )}
        {updating && (
          <button id={`plugin-update-cancel-${dom}`} type="button" className="secondary-button" aria-label={`Cancel updating ${plugin.name}`} onClick={() => onUpdateCancel(plugin)}>Cancel</button>
        )}
        {stopped && (
          <button
            id={`plugin-reload-${dom}`}
            type="button"
            className="secondary-button"
            aria-describedby={statusId}
            aria-busy={busy || undefined}
            aria-disabled={updating || undefined}
            onClick={() => {
              if (!updating) onReload(plugin);
            }}
          >
            Reload
          </button>
        )}
        {!approval && (
          <span className="settings-switch">
            <input
              id={`plugin-enabled-${dom}`}
              type="checkbox"
              role="switch"
              checked={on}
              aria-label={`${plugin.name} on`}
              aria-disabled={busy || undefined}
              aria-busy={busy || undefined}
              onChange={event => {
                if (!busy) onToggle(plugin, event.target.checked);
              }}
            />
            <span aria-hidden />
          </span>
        )}
        <button
          id={`plugin-details-open-${dom}`}
          type="button"
          className="secondary-button"
          aria-label={`${plugin.name} details`}
          aria-haspopup="dialog"
          onClick={event => onDetails(plugin, event.currentTarget)}
        >
          Details
        </button>
      </div>
    </li>
  );
}

/** Where a link plugin came from, as a button that opens its repository. A folder or ZIP plugin says so in text. */
function SourceFact({ source }: { source: PluginSummary["source"] }) {
  if (source.kind === "file") {
    return <div><dt>Source</dt><dd>Added from a folder or ZIP file on this computer.</dd></div>;
  }
  return (
    <div>
      <dt>Source</dt>
      <dd>
        <button id="plugin-details-source-link" type="button" className="link-button" onClick={() => openExternal(source.url.split("#")[0])}>
          <ExternalLink size={13} aria-hidden />
          {source.url.replace(/^https:\/\//, "")}
          <span className="visually-hidden"> (opens in your browser)</span>
        </button>
      </dd>
    </div>
  );
}

type PluginUpdatesProps = {
  plugin: PluginSummary;
  updating: boolean;
  checking: boolean;
  note: string;
  checkFailed: boolean;
  error: string;
  onToggleChecks(enabled: boolean): void;
  onCheckNow(): void;
  onUpdate(): void;
  onCancel(): void;
};

/** The details Updates group: a link plugin's check switch, status and actions; a folder or ZIP plugin gets one note. */
function PluginUpdates({ plugin, updating, checking, note, checkFailed, error, onToggleChecks, onCheckNow, onUpdate, onCancel }: PluginUpdatesProps) {
  const heading = <h3 id="plugin-details-updates-title">Updates</h3>;
  if (plugin.source.kind === "file") {
    return (
      <div id="plugin-details-updates" className="plugin-modal-group plugin-details-updates" role="group" aria-labelledby="plugin-details-updates-title">
        {heading}
        <p id="plugin-details-update-file-note" className="plugin-modal-note">Peppy doesn't check folder or ZIP plugins for updates. To get updates, add it again from its GitHub link.</p>
      </div>
    );
  }
  const source = plugin.source;
  const available = plugin.updateAvailable;
  const checkDisabled = checking || updating || !source.checkUpdates;
  return (
    <div id="plugin-details-updates" className="plugin-modal-group plugin-details-updates" role="group" aria-labelledby="plugin-details-updates-title">
      {heading}
      <div id="plugin-details-update-checks-row" className="settings-control-row">
        <label htmlFor="plugin-details-update-checks">Check for updates</label>
        <span className="settings-switch">
          <input
            id="plugin-details-update-checks"
            type="checkbox"
            role="switch"
            checked={source.checkUpdates}
            aria-describedby="plugin-details-update-checks-hint"
            aria-disabled={updating || undefined}
            onChange={event => {
              if (!updating) onToggleChecks(event.target.checked);
            }}
          />
          <span aria-hidden />
        </span>
      </div>
      <p id="plugin-details-update-checks-hint" className="plugin-modal-note">Peppy checks this link after you unlock and every 6 hours. It asks again before an update gets more access.</p>
      <p id="plugin-details-update-status" className="settings-note" role="status">{updateStatus(source, available, checking, updating, note, checkFailed)}</p>
      {error && <p id="plugin-details-update-error" className="settings-error" role="alert">{error}</p>}
      <div id="plugin-details-update-actions" className="plugin-detail-actions">
        {available && (
          <button
            id="plugin-details-update"
            type="button"
            className="secondary-button"
            aria-busy={updating || undefined}
            aria-disabled={updating || undefined}
            onClick={() => {
              if (!updating) onUpdate();
            }}
          >
            {updating ? "Updating…" : `Update to ${available.version}`}
          </button>
        )}
        {updating && (
          <button id="plugin-details-update-cancel" type="button" className="secondary-button" aria-label={`Cancel updating ${plugin.name}`} onClick={onCancel}>Cancel</button>
        )}
        <button
          id="plugin-details-check"
          type="button"
          className="secondary-button"
          aria-disabled={checkDisabled || undefined}
          onClick={() => {
            if (!checkDisabled) onCheckNow();
          }}
        >
          Check now
        </button>
      </div>
    </div>
  );
}

type PluginDetailsModalProps = {
  plugin: PluginSummary;
  /** The phones holding this computer's rule sets for the plugin. Empty when there are none. */
  phones: PluginPhoneRulesEntry[];
  mode: "view" | "remove";
  fromFrame: boolean;
  opener: RefObject<HTMLElement | null>;
  addRef: RefObject<HTMLElement | null>;
  removing: boolean;
  removeError: string;
  reloadError: string;
  updatesSupported: boolean;
  developerFolders: boolean;
  update: { updating: boolean; checking: boolean; note: string; checkFailed: boolean; error: string };
  onReload(plugin: PluginSummary): void;
  onUpdate(source: PackageSource): void;
  onLinkUpdate(): void;
  onUpdateCancel(): void;
  onCheckNow(): void;
  onToggleChecks(enabled: boolean): void;
  onRemoveOpen(): void;
  onRemoveCancel(): void;
  onRemove(plugin: PluginSummary): void;
  onClose(): void;
};

/** The line for one phone's rules. Every status has its own copy; a new status fails to compile here. */
const phoneRulesText = ({ label, status }: PluginPhoneRulesEntry): string => {
  switch (status) {
    case "running":
      return `Running on ${label ?? "a phone"}`;
    case "off":
      return `Not running on ${label ?? "your phone"}. Check Plugin rules on that phone.`;
    case "pending":
      return `Sent to ${label ?? "your phone"}, not confirmed yet`;
    case "invalid":
      return `${label ?? "Your phone"} couldn't use these rules. Update this plugin.`;
    default: {
      const unhandled: never = status;
      return unhandled;
    }
  }
};

/** Lines that need attention come first; within one rank the received order holds. */
const PHONE_RULES_RANK: Record<PluginPhoneRulesStatus, number> = { invalid: 0, off: 1, pending: 2, running: 3 };

/** The Phone rules fact: one line per phone, most urgent first. A phone that could not use its rules is a warning that asks for an update. */
function PhoneRulesFact({ phones }: { phones: PluginPhoneRulesEntry[] }) {
  return (
    <div id="plugin-details-phone-rules">
      <dt>Phone rules</dt>
      {[...phones].sort((a, b) => PHONE_RULES_RANK[a.status] - PHONE_RULES_RANK[b.status]).map(phone => (
        <dd key={phone.gatewayId} data-phone-id={phone.gatewayId} data-phone-status={phone.status}>
          {phone.status === "invalid" ? <span className="plugin-row-status"><TriangleAlert size={12} aria-hidden /><span>{phoneRulesText(phone)}</span></span> : phoneRulesText(phone)}
        </dd>
      ))}
    </div>
  );
}

/** The details modal. Remove changes this dialog in place; it never opens a second one. */
function PluginDetailsModal(props: PluginDetailsModalProps) {
  const { plugin, phones, mode, fromFrame, opener, addRef, removing, removeError, reloadError, updatesSupported, developerFolders, update, onReload, onUpdate, onLinkUpdate, onUpdateCancel, onCheckNow, onToggleChecks, onRemoveOpen, onRemoveCancel, onRemove, onClose } = props;
  const cancelRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (mode === "remove") cancelRef.current?.focus();
  }, [mode]);

  const iconSrc = pluginIconSrc(plugin.iconDataUrl);

  if (mode === "remove") {
    return (
      <Modal
        id="plugin-details"
        title={`Remove ${plugin.name}?`}
        opener={opener}
        focusFallback={addRef}
        busy={removing}
        dismissible={!removing}
        onDismiss={fromFrame ? onClose : onRemoveCancel}
        actions={
          <>
            <button ref={cancelRef} id="plugin-remove-cancel" type="button" className="secondary-button" disabled={removing} onClick={fromFrame ? onClose : onRemoveCancel}>Cancel</button>
            <button id="plugin-remove-confirm-button" type="button" className="destructive-button" aria-describedby="plugin-remove-confirm-text" disabled={removing} onClick={() => onRemove(plugin)}>
              {removing ? "Removing…" : "Remove plugin"}
            </button>
          </>
        }
      >
        <div id="plugin-details-body" className="plugin-modal-body" data-plugin-id={plugin.id} data-details-mode="remove">
          <div id="plugin-remove-confirm">
            <p id="plugin-remove-confirm-text">{`Peppy deletes ${plugin.name} and the data it saved on this computer. Its view and buttons go away${plugin.permissions.includes("phone:rules") ? ", and any rules it set on your phones are removed" : ""}. This can't be undone.`}</p>
          </div>
          {removeError && <p className="settings-error" role="alert">{removeError}</p>}
        </div>
      </Modal>
    );
  }

  const off = plugin.state === "disabled";
  const grants = grantLists(plugin);
  const identity = plugin.author ? `Version ${plugin.version}, by ${plugin.author}` : `Version ${plugin.version}`;
  return (
    <Modal
      id="plugin-details"
      title={plugin.name}
      opener={opener}
      focusFallback={addRef}
      actions={<button id="plugin-details-close" type="button" className="secondary-button" onClick={onClose}>Close</button>}
    >
      <div id="plugin-details-body" className="plugin-modal-body" data-plugin-id={plugin.id} data-details-mode="view">
        <div className="plugin-identity">
          {iconSrc ? <img className="plugin-icon" src={iconSrc} width={32} height={32} alt="" /> : <span className="plugin-icon plugin-icon-fallback" style={{ width: 32, height: 32 }} aria-hidden="true"><Puzzle size={16} aria-hidden /></span>}
          <strong>{plugin.name}</strong>
          <small>{identity}</small>
        </div>
        {isStopped(plugin) && <p className="plugin-row-status"><TriangleAlert size={12} aria-hidden /><span>{`Stopped. ${stoppedReason(plugin)}`}</span></p>}
        {off && <p className="plugin-modal-note">{`Turned off. Its views and buttons are hidden${plugin.permissions.includes("phone:rules") ? ", and any rules it set on your phones are removed" : ""}.`}</p>}
        <dl id="plugin-details-facts" className="plugin-facts">
          <div><dt>Plugin ID</dt><dd data-plugin-id-value>{plugin.id}</dd></div>
          <div><dt>Version</dt><dd>{plugin.version}</dd></div>
          {plugin.author && <div><dt>Author</dt><dd>{plugin.author}</dd></div>}
          <SourceFact source={plugin.source} />
          {phones.length > 0 && <PhoneRulesFact phones={phones} />}
        </dl>
        <GrantGroup title="It can read" headingId="plugin-details-reads-title" listId="plugin-details-reads" rows={grants.reads} empty="Nothing from your messages or contacts." />
        <GrantGroup title="It can connect to" headingId="plugin-details-origins-title" listId="plugin-details-origins" rows={grants.origins} empty="Nothing. It can't connect to the internet." />
        <GrantGroup title="It adds" headingId="plugin-details-adds-title" listId="plugin-details-adds" rows={grants.adds} />
        {grants.phone.length > 0 && (
          <>
            <GrantGroup title="On your phone, it can" headingId="plugin-details-phone-title" listId="plugin-details-phone" rows={grants.phone} />
            <p id="plugin-details-phone-note" className="plugin-modal-note">Your phone follows this plugin's rules without asking. You can turn them off on the phone, in Account, then Plugin rules.</p>
          </>
        )}
        {reloadError && <p className="settings-error" role="alert">{reloadError}</p>}
        <div className="plugin-detail-actions">
          {!off && (
            <button
              id="plugin-details-reload"
              type="button"
              className="secondary-button"
              aria-disabled={update.updating || undefined}
              onClick={() => {
                if (!update.updating) onReload(plugin);
              }}
            >
              Reload
            </button>
          )}
          {developerFolders && <button id="plugin-details-update-folder" type="button" className="secondary-button" aria-disabled={update.updating || undefined} onClick={() => {
            if (!update.updating) onUpdate("folder");
          }}>Update from folder…</button>}
          <button id="plugin-details-update-zip" type="button" className="secondary-button" aria-disabled={update.updating || undefined} onClick={() => {
            if (!update.updating) onUpdate("zip");
          }}>Update from ZIP…</button>
        </div>
        {updatesSupported && (
          <PluginUpdates
            plugin={plugin}
            updating={update.updating}
            checking={update.checking}
            note={update.note}
            checkFailed={update.checkFailed}
            error={update.error}
            onToggleChecks={onToggleChecks}
            onCheckNow={onCheckNow}
            onUpdate={onLinkUpdate}
            onCancel={onUpdateCancel}
          />
        )}
        <div id="plugin-details-remove-row" className="plugin-danger-row">
          <div>
            <strong>Remove plugin</strong>
            <small>Removes it from this computer and deletes the data it saved.</small>
          </div>
          <button
            id="plugin-details-remove-open"
            type="button"
            className="destructive-button"
            aria-disabled={update.updating || undefined}
            onClick={() => {
              if (!update.updating) onRemoveOpen();
            }}
          >
            Remove
          </button>
        </div>
      </div>
    </Modal>
  );
}

/** Arrow keys move through the source menu, Home and End jump, Escape closes it and returns focus to Add plugin. */
function onSourceMenuKeyDown(event: KeyboardEvent<HTMLDivElement>, close: () => void, trigger: RefObject<HTMLElement | null>) {
  const items = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>("[role='menuitem']"));
  const index = items.indexOf(document.activeElement as HTMLButtonElement);
  if (event.key === "Escape") {
    event.preventDefault();
    close();
    trigger.current?.focus();
  } else if (event.key === "ArrowDown") {
    event.preventDefault();
    items[(index + 1) % items.length]?.focus();
  } else if (event.key === "ArrowUp") {
    event.preventDefault();
    items[(index - 1 + items.length) % items.length]?.focus();
  } else if (event.key === "Home" || event.key === "End") {
    event.preventDefault();
    items[event.key === "Home" ? 0 : items.length - 1]?.focus();
  }
}

/** Settings → Plugins: the list, add and update through the consent modal, details with Remove, and help. */
export function PluginsSettings({ plugins, locked, pluginRequest }: PluginsSettingsProps) {
  const addRef = useRef<HTMLButtonElement>(null);
  const helpRef = useRef<HTMLButtonElement>(null);
  const detailsOpener = useRef<HTMLElement | null>(null);
  const [helpOpen, setHelpOpen] = useState(false);
  const [details, setDetails] = useState<DetailsState | null>(null);
  /** Previews waiting for consent. Only the first is shown; each is keyed by its preview ID. */
  const [consentQueue, setConsentQueue] = useState<readonly ConsentRequest[]>([]);

  const [picking, setPicking] = useState(false);
  const [status, setStatus] = useState("");
  const [error, setError] = useState("");
  const [busyIds, setBusyIds] = useState<ReadonlySet<string>>(() => new Set());
  const [rowErrors, setRowErrors] = useState<Readonly<Record<string, string>>>({});
  const [updates, setUpdates] = useState<Readonly<Record<string, AbortController>>>({});
  const [checkingId, setCheckingId] = useState<string | null>(null);
  const [detailsError, setDetailsError] = useState("");
  const [detailsNote, setDetailsNote] = useState("");
  const [checkFailed, setCheckFailed] = useState(false);
  /** Row errors that were already announced in details; they stay quiet on the row. */
  const [announcedRowIds, setAnnouncedRowIds] = useState<ReadonlySet<string>>(() => new Set());
  const [removing, setRemoving] = useState(false);
  const [removeError, setRemoveError] = useState("");
  const [reloadError, setReloadError] = useState("");
  const [sourceMenuOpen, setSourceMenuOpen] = useState(false);
  const [pickSource, setPickSource] = useState<PackageSource>("zip");
  const [developerFolders, setDeveloperFolders] = useState<boolean | null>(null);
  const [developerBusy, setDeveloperBusy] = useState(false);
  const [linkDialog, setLinkDialog] = useState<LinkDialogRequest | null>(null);
  const [linkBusy, setLinkBusy] = useState(false);
  /** One plugin dialog at a time: a queued approval waits while the link dialog is open, such as during Choose again. */
  const consent = locked || linkDialog ? undefined : consentQueue[0];
  const sourceMenuRef = useRef<HTMLDivElement>(null);
  const [phoneRules, setPhoneRules] = useState<PluginPhoneRules[]>([]);

  /** Which phones hold this computer's rule sets. Re-read when the plugin list changes or details opens; a locked app has none to show. */
  useEffect(() => {
    if (locked) {
      setPhoneRules([]);
      return;
    }
    let current = true;
    void bridge.plugin_phone_rules?.().then(
      rules => {
        if (current) setPhoneRules(rules);
      },
      () => {
        if (current) setPhoneRules([]);
      },
    );
    return () => {
      current = false;
    };
  }, [plugins.plugins, locked, details?.pluginId]);

  useEffect(() => {
    if (!bridge.plugins_developer_folders_status || !bridge.plugins_set_developer_folders || locked) {
      setDeveloperFolders(null);
      return;
    }
    let active = true;
    void bridge.plugins_developer_folders_status().then(value => {
      if (active) setDeveloperFolders(value);
    }).catch(() => {
      if (active) setDeveloperFolders(null);
    });
    return () => { active = false; };
  }, [locked]);

  useEffect(() => {
    if (!sourceMenuOpen) return;
    sourceMenuRef.current?.querySelector<HTMLButtonElement>("[role='menuitem']")?.focus();
    const closeOnOutside = (event: PointerEvent) => {
      const target = event.target as Node;
      if (sourceMenuRef.current?.contains(target) || addRef.current?.contains(target)) return;
      setSourceMenuOpen(false);
    };
    document.addEventListener("pointerdown", closeOnOutside);
    return () => document.removeEventListener("pointerdown", closeOnOutside);
  }, [sourceMenuOpen]);

  useEffect(() => {
    if (!pluginRequest) return;
    detailsOpener.current = null;
    setRemoveError("");
    setReloadError("");
    setDetailsError("");
    setDetailsNote("");
    setCheckFailed(false);
    setDetails({ pluginId: pluginRequest.pluginId, mode: pluginRequest.mode === "remove" ? "remove" : "view", fromFrame: true });
    document.getElementById("settings-plugins")?.scrollIntoView?.({ block: "start" });
  }, [pluginRequest]);

  /** Locking closes an open link dialog (its download is cancelled on unmount) and cancels every running update. */
  const updatesRef = useRef(updates);
  updatesRef.current = updates;
  useEffect(() => {
    if (!locked) return;
    setLinkDialog(null);
    setConsentQueue([]);
    for (const controller of Object.values(updatesRef.current)) controller.abort();
    setRowErrors({});
    setAnnouncedRowIds(new Set());
    setDetailsError("");
    setDetailsNote("");
    setCheckFailed(false);
  }, [locked]);

  if (!plugins.supported) return null;

  const cardState = locked ? "locked" : plugins.loadFailed ? "load-error" : plugins.loading && plugins.plugins.length === 0 ? "loading" : plugins.plugins.length === 0 ? "empty" : "ready";
  const detailsPlugin = details ? plugins.plugins.find(plugin => plugin.id === details.pluginId) : undefined;
  const linkSupported = plugins.resolveLink !== undefined;
  const updatesSupported = plugins.fetchUpdate !== undefined && plugins.checkUpdates !== undefined && plugins.setUpdateChecks !== undefined;

  const setBusy = (pluginId: string, busy: boolean) =>
    setBusyIds(current => {
      const next = new Set(current);
      if (busy) next.add(pluginId);
      else next.delete(pluginId);
      return next;
    });
  /** A row action starts from a clean row: its error is alerted again unless details announces it. */
  const setRowError = (pluginId: string, message: string) => {
    setRowErrors(current => ({ ...current, [pluginId]: message }));
    setAnnouncedRowIds(current => {
      const next = new Set(current);
      next.delete(pluginId);
      return next;
    });
  };

  /** Queues consent behind any open one. The opener is the element consent returns focus to; the fallback is used when it has gone. */
  const requestConsent = (preview: InstallPreview, opener: HTMLElement | null, fallback: HTMLElement | null) =>
    setConsentQueue(queue => [...queue, { preview, opener: { current: opener }, fallback: { current: fallback } }]);

  /** Removes one preview from the consent queue. Scoped to its ID, so a finished install can't close a newer consent. */
  const dropConsent = (previewId: string) => setConsentQueue(queue => queue.filter(request => request.preview.previewId !== previewId));

  const handlePreview = async (preview: InstallPreview) => {
    const { name } = preview.manifest;
    if (preview.requiresApproval) {
      requestConsent(preview, addRef.current, addRef.current);
    } else if (preview.kind === "same") {
      setStatus(sameCopy(preview));
    } else {
      try {
        const summary = await plugins.install(preview.previewId);
        setStatus(`${summary.name} updated to ${summary.version}.`);
      } catch (failure) {
        if (errorCode(failure) !== "stale") setError(pluginErrorText(failure, `Couldn't update ${name}. Try again.`));
      }
    }
  };

  /** Opens the native picker for one source. A cancelled picker leaves everything as it was. */
  const choosePackage = async (source: PackageSource, fromDetails = false) => {
    if (source === "folder" && developerFolders !== true) return;
    setError("");
    setPickSource(source);
    setPicking(true);
    try {
      const preview = await plugins.pick(source);
      if (preview) {
        if (fromDetails) setDetails(null);
        await handlePreview(preview);
      }
    } catch (failure) {
      if (errorCode(failure) !== "stale") setError(pluginErrorText(failure, ADD_ERROR_COPY));
    } finally {
      setPicking(false);
    }
  };

  const setDeveloperFolderState = async (enabled: boolean) => {
    if (!bridge.plugins_set_developer_folders || !bridge.plugins_developer_folders_status) return;
    setDeveloperBusy(true);
    setError("");
    try {
      setDeveloperFolders(await bridge.plugins_set_developer_folders(enabled));
      void plugins.refresh();
    } catch {
      setError("Couldn't change developer folders. Try again.");
      try {
        setDeveloperFolders(await bridge.plugins_developer_folders_status());
      } catch {
        setDeveloperFolders(null);
      }
    } finally {
      setDeveloperBusy(false);
    }
  };

  const openLink = (url = "", focusContinue = false) => {
    setSourceMenuOpen(false);
    setLinkDialog(current => ({ url, focusContinue, nonce: (current?.nonce ?? 0) + 1 }));
  };

  const closeLink = () => {
    setLinkDialog(null);
    setLinkBusy(false);
  };

  /**
   * Runs an update for one link plugin, from its row or from details. Messages go to the card for a row and to the
   * details modal for details; an update that needs approval closes details and opens consent.
   */
  const runUpdate = async (plugin: PluginSummary, fromDetails: boolean) => {
    const fetchUpdate = plugins.fetchUpdate;
    if (!fetchUpdate) return;
    const { name } = plugin;
    const dom = pluginDomId(plugin.id);
    const target = plugin.updateAvailable?.version;
    const controller = new AbortController();
    const announce = (text: string) => (fromDetails ? setDetailsNote(text) : setStatus(text));
    const cancelled = () => {
      announce(`${name} wasn't updated.`);
      focusById(fromDetails ? "plugin-details-update" : `plugin-update-${dom}`);
    };
    setUpdates(current => ({ ...current, [plugin.id]: controller }));
    setBusy(plugin.id, true);
    setRowError(plugin.id, "");
    setDetailsError("");
    setDetailsNote("");
    setCheckFailed(false);
    if (!fromDetails) setStatus(`Getting ${target ? `${name} ${target}` : name}…`);
    try {
      const preview = await fetchUpdate(plugin.id, controller.signal);
      if (controller.signal.aborted || !preview) {
        cancelled();
      } else if (preview.requiresApproval) {
        const detailsButton = `plugin-details-open-${dom}`;
        if (fromDetails) setDetails(null);
        else setStatus("");
        requestConsent(preview, document.getElementById(fromDetails ? detailsButton : `plugin-update-${dom}`), document.getElementById(detailsButton));
      } else if (preview.kind === "same") {
        announce(sameCopy(preview));
        void plugins.refresh();
      } else {
        const summary = await plugins.install(preview.previewId);
        announce(fromDetails ? `Updated to ${summary.version}.` : `${summary.name} updated to ${summary.version}.`);
        focusById(fromDetails ? "plugin-details-check" : `plugin-details-open-${dom}`);
      }
    } catch (failure) {
      // A result from before a lock or session change ends silently: no error, and no "Getting…" status left behind.
      if (errorCode(failure) === "stale") {
        if (!fromDetails) setStatus("");
        return;
      }
      if (controller.signal.aborted) {
        cancelled();
      } else {
        const message = pluginErrorText(failure, `Couldn't update ${name}. Try again.`, "link");
        setRowError(plugin.id, message);
        if (fromDetails) {
          setDetailsError(message);
          setAnnouncedRowIds(current => new Set(current).add(plugin.id));
        }
      }
    } finally {
      setUpdates(current => omitKey(current, plugin.id));
      setBusy(plugin.id, false);
    }
  };

  const checkNow = async (plugin: PluginSummary) => {
    const checkUpdates = plugins.checkUpdates;
    if (!checkUpdates) return;
    setCheckingId(plugin.id);
    setDetailsError("");
    setDetailsNote("");
    setCheckFailed(false);
    try {
      await checkUpdates(plugin.id);
    } catch (failure) {
      if (errorCode(failure) === "stale") return;
      setCheckFailed(true);
      setDetailsError(pluginErrorText(failure, CHECK_ERROR_COPY));
    } finally {
      setCheckingId(null);
    }
  };

  /** The switch announces itself in the details status line; the card status stays as it was. */
  const setChecks = async (plugin: PluginSummary, enabled: boolean) => {
    const setUpdateChecks = plugins.setUpdateChecks;
    if (!setUpdateChecks) return;
    setBusy(plugin.id, true);
    setDetailsError("");
    setDetailsNote("");
    setCheckFailed(false);
    try {
      await setUpdateChecks(plugin.id, enabled);
      if (enabled) setDetailsNote("Update checks are on.");
    } catch (failure) {
      if (errorCode(failure) === "stale") return;
      setDetailsError(`Couldn't turn update checks ${onOff(enabled)} for ${plugin.name}. Try again.`);
    } finally {
      setBusy(plugin.id, false);
    }
  };

  const toggle = async (plugin: PluginSummary, enabled: boolean) => {
    setRowError(plugin.id, "");
    setBusy(plugin.id, true);
    try {
      const summary = await plugins.setEnabled(plugin.id, enabled);
      setStatus(`${summary.name} turned ${onOff(enabled)}.`);
    } catch {
      setRowError(plugin.id, `Couldn't turn ${plugin.name} ${onOff(enabled)}. Try again.`);
    } finally {
      setBusy(plugin.id, false);
    }
  };

  const reload = async (plugin: PluginSummary) => {
    setBusy(plugin.id, true);
    setRowError(plugin.id, "");
    setReloadError("");
    try {
      const summary = await plugins.reload(plugin.id);
      setStatus(`${summary.name} reloaded.`);
    } catch {
      const message = `Couldn't reload ${plugin.name}. Try again.`;
      setRowError(plugin.id, message);
      setReloadError(message);
    } finally {
      setBusy(plugin.id, false);
    }
  };

  const removePlugin = async (plugin: PluginSummary) => {
    setRemoving(true);
    setRemoveError("");
    try {
      await plugins.remove(plugin.id);
      setDetails(null);
      setStatus(`${plugin.name} removed.`);
    } catch {
      setRemoveError(`Couldn't remove ${plugin.name}. Try again.`);
    } finally {
      setRemoving(false);
    }
  };

  const detailsUpdate = detailsPlugin
    ? { updating: Boolean(updates[detailsPlugin.id]), checking: checkingId === detailsPlugin.id, note: detailsNote, checkFailed, error: detailsError }
    : undefined;

  return (
    <>
      <section id="settings-plugins" className="settings-card" data-settings-section="plugins" aria-labelledby="settings-plugins-title" data-plugins-state={cardState}>
        <div className="settings-heading-row">
          <h2 id="settings-plugins-title" tabIndex={-1}>Plugins</h2>
          <button ref={helpRef} id="plugins-help-open" type="button" className="info-button" aria-label="About plugins" aria-haspopup="dialog" onClick={() => setHelpOpen(true)}>
            <Info size={14} aria-hidden />
          </button>
        </div>
        <div id="plugins-intro-row" className="settings-intro-row">
          <p id="plugins-intro">Add views and tools made by other people. Each plugin sees only what you allow.</p>
          {cardState !== "locked" && cardState !== "load-error" && (
            <span className="plugins-add-anchor">
              <button
                ref={addRef}
                id="plugins-add"
                type="button"
                className="secondary-button"
                disabled={cardState === "loading"}
                aria-busy={picking || linkBusy || undefined}
                aria-haspopup="menu"
                aria-expanded={sourceMenuOpen}
                aria-controls={sourceMenuOpen ? "plugins-add-menu" : undefined}
                onClick={() => setSourceMenuOpen(open => !open)}
              >
                <Plus size={13} aria-hidden />
                Add plugin
              </button>
              {sourceMenuOpen && (
                <div id="plugins-add-menu" ref={sourceMenuRef} role="menu" aria-label="Add plugin from" className="plugins-source-menu" onKeyDown={event => onSourceMenuKeyDown(event, () => setSourceMenuOpen(false), addRef)}>
                  <button id="plugins-add-zip" type="button" role="menuitem" data-plugin-source="zip" disabled={picking || linkBusy} onClick={() => { setSourceMenuOpen(false); void choosePackage("zip"); }}>Choose ZIP…</button>
                  {linkSupported && (
                    <button id="plugins-add-link" type="button" role="menuitem" data-plugin-source="link" disabled={picking || linkBusy} onClick={() => openLink()}>GitHub link…</button>
                  )}
                  {developerFolders && <button id="plugins-add-folder" type="button" role="menuitem" data-plugin-source="dev-folder" disabled={picking || linkBusy || developerBusy} onClick={() => { setSourceMenuOpen(false); void choosePackage("folder"); }}>Developer folder…</button>}
                </div>
              )}
            </span>
          )}
        </div>
        {developerFolders !== null && !locked && (
          <div id="settings-plugin-dev-folders" className="settings-control-row">
            <div>
              <label htmlFor="plugin-dev-folders-switch">Run unsigned plugin folders</label>
              <p id="plugin-dev-folders-hint" className="settings-note">For plugin authors, for this desktop session only. Peppy can't check who made these files.</p>
            </div>
            <span className="settings-switch">
              <input id="plugin-dev-folders-switch" type="checkbox" role="switch" aria-checked={developerFolders} aria-describedby="plugin-dev-folders-hint" checked={developerFolders} disabled={developerBusy} onChange={event => void setDeveloperFolderState(event.target.checked)} />
              <span aria-hidden />
            </span>
          </div>
        )}
        {error && <p id="plugins-error" className="settings-error" role="alert">{error}</p>}
        {cardState === "ready" && (
          <ul id="plugin-list" aria-label="Plugins">
            {plugins.plugins.map(plugin => (
              <PluginRow
                key={plugin.id}
                plugin={plugin}
                phoneRules={phonesOf(phoneRules, plugin.id).length > 0}
                busy={busyIds.has(plugin.id)}
                updating={Boolean(updates[plugin.id])}
                canUpdate={updatesSupported}
                rowError={rowErrors[plugin.id] ?? ""}
                quietError={details?.pluginId === plugin.id || announcedRowIds.has(plugin.id)}
                onToggle={(target, enabled) => void toggle(target, enabled)}
                onReload={target => void reload(target)}
                onAddAgain={() => setSourceMenuOpen(true)}
                onUpdate={target => void runUpdate(target, false)}
                onUpdateCancel={target => updates[target.id]?.abort()}
                onDetails={(target, opener) => {
                  detailsOpener.current = opener;
                  setRemoveError("");
                  setReloadError("");
                  setDetailsError("");
                  setDetailsNote("");
                  setCheckFailed(false);
                  setDetails({ pluginId: target.id, mode: "view", fromFrame: false });
                }}
              />
            ))}
          </ul>
        )}
        {cardState === "empty" && <p id="plugins-empty" className="settings-note">No plugins yet. Add one from a signed ZIP file or a GitHub link.</p>}
        {cardState === "loading" && <p id="plugins-loading" className="settings-note" role="status">Loading plugins…</p>}
        {cardState === "locked" && <p id="plugins-locked" className="settings-note"><Lock size={12} aria-hidden />Unlock Peppy to see and change plugins.</p>}
        {cardState === "load-error" && (
          <div id="plugins-load-error" className="plugins-load-error">
            <p className="settings-error" role="alert">Couldn't load plugins.</p>
            <button id="plugins-retry" type="button" className="secondary-button" onClick={() => void plugins.refresh()}>Try again</button>
          </div>
        )}
        <p id="plugins-status" className="settings-section-status" role="status">{status}</p>
      </section>

      {linkDialog && plugins.resolveLink && (
        <PluginLinkDialog
          key={linkDialog.nonce}
          initialUrl={linkDialog.url}
          focusContinue={linkDialog.focusContinue}
          opener={addRef}
          resolveLink={plugins.resolveLink}
          onBusyChange={setLinkBusy}
          onResolved={preview => {
            closeLink();
            void handlePreview(preview);
          }}
          onCancel={closeLink}
        />
      )}

      {consent && (
        <PluginInstallConsent
          key={consent.preview.previewId}
          preview={consent.preview}
          install={plugins.install}
          installedIconDataUrl={plugins.plugins.find(plugin => plugin.id === consent.preview.manifest.id)?.iconDataUrl}
          opener={consent.opener}
          focusFallback={consent.fallback}
          onInstalled={summary => {
            setStatus(installedCopy(consent.preview, summary));
            dropConsent(consent.preview.previewId);
          }}
          onCancel={() => {
            if (consent.preview.sourceChangeOnly) setStatus(`${consent.preview.manifest.name} is unchanged.`);
            else if (consent.preview.kind === "update") setStatus(`${consent.preview.manifest.name} wasn't updated.`);
            dropConsent(consent.preview.previewId);
          }}
          onStale={() => dropConsent(consent.preview.previewId)}
          onChooseAgain={() => {
            dropConsent(consent.preview.previewId);
            if (consent.preview.link) openLink(consent.preview.link.url, true);
            else void choosePackage(pickSource);
          }}
        />
      )}

      {helpOpen && (
        <Modal
          id="plugins-help"
          title="About plugins"
          opener={helpRef}
          onDismiss={() => setHelpOpen(false)}
          actions={<button id="plugins-help-close" type="button" className="secondary-button" onClick={() => setHelpOpen(false)}>Close</button>}
        >
          <div id="plugins-help-body" className="plugin-modal-body">
            <p>Plugins are small add-ons made by other people. They can add a view to the navigation, a tab to conversations, actions on messages, buttons in the message box, and a section in Settings.</p>
            <p>Each plugin runs in its own sandbox on this computer. It sees only what you allowed when you added it, and only while Peppy is unlocked.</p>
            <p>Plugins can't send messages, reactions or read receipts. A plugin button in the message box can only add text or a photo to your message. You still press Send.</p>
            <p>Plugins never see one-time codes, your phone's notifications, your vault key phrase or your devices.</p>
            <p>Plugins are added to this computer only. They don't sync to your other devices.</p>
            <p>Plugins added from a GitHub link get update checks, and Peppy asks again before an update gets more access. Plugins added from a folder or ZIP file never update.</p>
            <button id="plugins-guide-link" type="button" className="link-button" onClick={() => openExternal(PLUGIN_GUIDE_URL)}>
              <ExternalLink size={13} aria-hidden />
              Plugin guide<span className="visually-hidden"> (opens in your browser)</span>
            </button>
          </div>
        </Modal>
      )}

      {details && detailsPlugin && detailsUpdate && (
        <PluginDetailsModal
          plugin={detailsPlugin}
          phones={phonesOf(phoneRules, detailsPlugin.id)}
          mode={details.mode}
          fromFrame={details.fromFrame}
          opener={detailsOpener}
          addRef={addRef}
          removing={removing}
          removeError={removeError}
          reloadError={reloadError}
          updatesSupported={updatesSupported}
          developerFolders={developerFolders === true && !developerBusy}
          update={detailsUpdate}
          onReload={target => void reload(target)}
          onUpdate={source => void choosePackage(source, true)}
          onLinkUpdate={() => void runUpdate(detailsPlugin, true)}
          onUpdateCancel={() => updates[detailsPlugin.id]?.abort()}
          onCheckNow={() => void checkNow(detailsPlugin)}
          onToggleChecks={enabled => void setChecks(detailsPlugin, enabled)}
          onRemoveOpen={() => setDetails({ ...details, mode: "remove" })}
          onRemoveCancel={() => setDetails({ ...details, mode: "view" })}
          onRemove={target => void removePlugin(target)}
          onClose={() => setDetails(null)}
        />
      )}
    </>
  );
}

/** One plugin's settings section: the plugin's own surface inside a settings card. */
export function PluginSettingsSection({ plugin, plugins, onRemove }: { plugin: PluginSummary; plugins: PluginsApi; onRemove(pluginId: string): void }) {
  const dom = pluginDomId(plugin.id);
  const title = plugin.contributes.settings?.title ?? plugin.name;
  return (
    <section
      id={`settings-plugin-${dom}`}
      className="settings-card"
      data-settings-section={`plugin-${dom}`}
      data-plugin-frame={plugin.id}
      data-plugin-surface="settings"
      data-plugin-state={plugin.state === "stopped" ? "stopped" : plugin.state === "error" ? "error" : "ready"}
      aria-labelledby={`settings-plugin-${dom}-title`}
    >
      <PluginSurface
        plugin={{ id: plugin.id, name: plugin.name, author: plugin.author, iconDataUrl: plugin.iconDataUrl }}
        surface="settings"
        surfaceId="settings"
        variant="settings"
        title={title}
        request={plugins.render}
        act={plugins.action}
        reload={plugins.reload}
        openExternal={openExternal}
        onOpenSettings={() => document.getElementById(`settings-plugin-${dom}`)?.scrollIntoView?.({ block: "start" })}
        onRemove={() => onRemove(plugin.id)}
      />
    </section>
  );
}
