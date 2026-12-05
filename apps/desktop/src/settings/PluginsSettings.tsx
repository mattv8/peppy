import { useEffect, useRef, useState, type KeyboardEvent, type RefObject } from "react";
import { ExternalLink, Info, Lock, Modal, Plus, Puzzle, TriangleAlert } from "@peppy/desktop-ui";
import { PluginSurface, stopReasonText } from "@peppy/desktop-ui/plugin-ui";
import type { InstallPreview, PluginSummary } from "@peppy/generated/plugins";
import { bridge } from "../bridge/bridge";
import type { usePlugins } from "../plugins/usePlugins";
import { GrantGroup, PluginInstallConsent } from "./PluginInstallConsent";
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

const PLUGIN_GUIDE_URL = "https://peppy.pro/docs/plugins";
const ADD_ERROR_COPY = "Couldn't add this plugin. Try again.";
const NEEDS_APPROVAL_COPY = "Peppy couldn't verify this plugin's files. Add it again to review its access.";

/** Opens a plugin link in the browser through the bridge. Hosts without the method simply do nothing. */
const openExternal = (url: string): void => {
  void bridge.open_external_url?.(url)?.catch(() => undefined);
};

const onOff = (enabled: boolean): string => (enabled ? "on" : "off");

/** A plugin that stopped, or failed to start, keeps its switch on and its row explains why. */
const isStopped = (plugin: PluginSummary): boolean => plugin.state === "stopped" || plugin.state === "error";

const stoppedReason = (plugin: PluginSummary): string => (plugin.state === "error" ? LOAD_FAILURE_COPY : stopReasonText(plugin.stopReason));

type PluginRowProps = {
  plugin: PluginSummary;
  busy: boolean;
  rowError: string;
  onToggle(plugin: PluginSummary, enabled: boolean): void;
  onReload(plugin: PluginSummary): void;
  onDetails(plugin: PluginSummary, opener: HTMLElement): void;
  onAddAgain(): void;
};

function PluginRow({ plugin, busy, rowError, onToggle, onReload, onDetails, onAddAgain }: PluginRowProps) {
  const dom = pluginDomId(plugin.id);
  const stopped = isStopped(plugin);
  const approval = plugin.state === "needs_approval";
  const on = plugin.state === "enabled" || stopped;
  const iconSrc = pluginIconSrc(plugin.iconDataUrl);
  const statusId = `plugin-status-${dom}`;
  return (
    <li id={`plugin-row-${dom}`} className="plugin-row" data-plugin-row={plugin.id} data-plugin-state={stopped ? "stopped" : approval ? "approval" : on ? "enabled" : "disabled"} aria-busy={busy || undefined}>
      {iconSrc ? (
        <img className="plugin-icon" src={iconSrc} width={28} height={28} alt="" />
      ) : (
        <span className="plugin-icon plugin-icon-fallback" style={{ width: 28, height: 28 }} aria-hidden="true"><Puzzle size={16} aria-hidden /></span>
      )}
      <div className="plugin-row-main">
        <span className="plugin-row-title">
          <span data-plugin-name>{plugin.name}</span>
          <span className="plugin-row-version" data-plugin-version>{plugin.version}</span>
          {stopped && <span data-plugin-badge="stopped">Stopped</span>}
          {approval && <span data-plugin-badge="approval">Needs approval</span>}
          {!on && !approval && <span data-plugin-badge="off">Off</span>}
        </span>
        {stopped || approval ? (
          <p id={statusId} className="plugin-row-status" data-plugin-status>
            <TriangleAlert size={12} aria-hidden />
            <span>{stopped ? `Stopped. ${stoppedReason(plugin)}` : NEEDS_APPROVAL_COPY}</span>
          </p>
        ) : (
          plugin.description && <span className="plugin-row-description" data-plugin-description title={plugin.description}>{plugin.description}</span>
        )}
        {rowError && <p className="settings-error plugin-row-error" role="alert">{rowError}</p>}
      </div>
      <div className="plugin-row-actions" data-plugin-actions={plugin.id}>
        {approval && (
          <button id={`plugin-add-again-${dom}`} type="button" className="secondary-button" onClick={onAddAgain}>Add again…</button>
        )}
        {stopped && (
          <button id={`plugin-reload-${dom}`} type="button" className="secondary-button" aria-describedby={statusId} aria-busy={busy || undefined} onClick={() => onReload(plugin)}>Reload</button>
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

type PluginDetailsModalProps = {
  plugin: PluginSummary;
  mode: "view" | "remove";
  fromFrame: boolean;
  opener: RefObject<HTMLElement | null>;
  addRef: RefObject<HTMLElement | null>;
  removing: boolean;
  removeError: string;
  reloadError: string;
  onReload(plugin: PluginSummary): void;
  onUpdate(source: PackageSource): void;
  onRemoveOpen(): void;
  onRemoveCancel(): void;
  onRemove(plugin: PluginSummary): void;
  onClose(): void;
};

/** The details modal. Remove changes this dialog in place; it never opens a second one. */
function PluginDetailsModal(props: PluginDetailsModalProps) {
  const { plugin, mode, fromFrame, opener, addRef, removing, removeError, reloadError, onReload, onUpdate, onRemoveOpen, onRemoveCancel, onRemove, onClose } = props;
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
            <p id="plugin-remove-confirm-text">{`Peppy deletes ${plugin.name} and the data it saved on this computer. Its view and buttons go away. This can't be undone.`}</p>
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
        {off && <p className="plugin-modal-note">Turned off. Its views and buttons are hidden.</p>}
        <dl id="plugin-details-facts" className="plugin-facts">
          <div><dt>Plugin ID</dt><dd data-plugin-id-value>{plugin.id}</dd></div>
          <div><dt>Version</dt><dd>{plugin.version}</dd></div>
          {plugin.author && <div><dt>Author</dt><dd>{plugin.author}</dd></div>}
        </dl>
        <GrantGroup title="It can read" headingId="plugin-details-reads-title" listId="plugin-details-reads" rows={grants.reads} empty="Nothing from your messages or contacts." />
        <GrantGroup title="It can connect to" headingId="plugin-details-origins-title" listId="plugin-details-origins" rows={grants.origins} empty="Nothing. It can't connect to the internet." />
        <GrantGroup title="It adds" headingId="plugin-details-adds-title" listId="plugin-details-adds" rows={grants.adds} />
        {reloadError && <p className="settings-error" role="alert">{reloadError}</p>}
        <div className="plugin-detail-actions">
          {!off && <button id="plugin-details-reload" type="button" className="secondary-button" onClick={() => onReload(plugin)}>Reload</button>}
          <button id="plugin-details-update-folder" type="button" className="secondary-button" onClick={() => onUpdate("folder")}>Update from folder…</button>
          <button id="plugin-details-update-zip" type="button" className="secondary-button" onClick={() => onUpdate("zip")}>Update from ZIP…</button>
        </div>
        <div id="plugin-details-remove-row" className="plugin-danger-row">
          <div>
            <strong>Remove plugin</strong>
            <small>Removes it from this computer and deletes the data it saved.</small>
          </div>
          <button id="plugin-details-remove-open" type="button" className="destructive-button" onClick={onRemoveOpen}>Remove</button>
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
  const [consent, setConsent] = useState<InstallPreview | null>(null);
  const [picking, setPicking] = useState(false);
  const [status, setStatus] = useState("");
  const [error, setError] = useState("");
  const [busyIds, setBusyIds] = useState<ReadonlySet<string>>(() => new Set());
  const [rowErrors, setRowErrors] = useState<Readonly<Record<string, string>>>({});
  const [removing, setRemoving] = useState(false);
  const [removeError, setRemoveError] = useState("");
  const [reloadError, setReloadError] = useState("");
  const [sourceMenuOpen, setSourceMenuOpen] = useState(false);
  const [pickSource, setPickSource] = useState<PackageSource>("folder");
  const sourceMenuRef = useRef<HTMLDivElement>(null);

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
    setDetails({ pluginId: pluginRequest.pluginId, mode: pluginRequest.mode === "remove" ? "remove" : "view", fromFrame: true });
    document.getElementById("settings-plugins")?.scrollIntoView?.({ block: "start" });
  }, [pluginRequest]);

  if (!plugins.supported) return null;

  const cardState = locked ? "locked" : plugins.loadFailed ? "load-error" : plugins.loading && plugins.plugins.length === 0 ? "loading" : plugins.plugins.length === 0 ? "empty" : "ready";
  const detailsPlugin = details ? plugins.plugins.find(plugin => plugin.id === details.pluginId) : undefined;

  const setBusy = (pluginId: string, busy: boolean) =>
    setBusyIds(current => {
      const next = new Set(current);
      if (busy) next.add(pluginId);
      else next.delete(pluginId);
      return next;
    });
  const setRowError = (pluginId: string, message: string) => setRowErrors(current => ({ ...current, [pluginId]: message }));

  const handlePreview = async (preview: InstallPreview) => {
    const { name, version } = preview.manifest;
    if (preview.kind === "same") {
      setStatus(`${name} ${version} is already added and unchanged.`);
    } else if (preview.requiresApproval) {
      setConsent(preview);
    } else {
      try {
        const summary = await plugins.install(preview.previewId);
        setStatus(`${summary.name} updated to ${summary.version}.`);
      } catch (failure) {
        setError(pluginErrorText(failure, `Couldn't update ${name}. Try again.`));
      }
    }
  };

  /** Opens the native picker for one source. A cancelled picker leaves everything as it was. */
  const choosePackage = async (source: PackageSource, fromDetails = false) => {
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
      setError(pluginErrorText(failure, ADD_ERROR_COPY));
    } finally {
      setPicking(false);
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
                aria-busy={picking || undefined}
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
                  <button id="plugins-add-folder" type="button" role="menuitem" data-plugin-source="folder" onClick={() => { setSourceMenuOpen(false); void choosePackage("folder"); }}>Choose folder…</button>
                  <button id="plugins-add-zip" type="button" role="menuitem" data-plugin-source="zip" onClick={() => { setSourceMenuOpen(false); void choosePackage("zip"); }}>Choose ZIP…</button>
                </div>
              )}
            </span>
          )}
        </div>
        {error && <p id="plugins-error" className="settings-error" role="alert">{error}</p>}
        {cardState === "ready" && (
          <ul id="plugin-list" aria-label="Plugins">
            {plugins.plugins.map(plugin => (
              <PluginRow
                key={plugin.id}
                plugin={plugin}
                busy={busyIds.has(plugin.id)}
                rowError={rowErrors[plugin.id] ?? ""}
                onToggle={(target, enabled) => void toggle(target, enabled)}
                onReload={target => void reload(target)}
                onAddAgain={() => setSourceMenuOpen(true)}
                onDetails={(target, opener) => {
                  detailsOpener.current = opener;
                  setRemoveError("");
                  setReloadError("");
                  setDetails({ pluginId: target.id, mode: "view", fromFrame: false });
                }}
              />
            ))}
          </ul>
        )}
        {cardState === "empty" && <p id="plugins-empty" className="settings-note">No plugins yet. Add one from a folder or ZIP file.</p>}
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

      {consent && (
        <PluginInstallConsent
          preview={consent}
          install={plugins.install}
          installedIconDataUrl={plugins.plugins.find(plugin => plugin.id === consent.manifest.id)?.iconDataUrl}
          opener={addRef}
          onInstalled={summary => {
            setStatus(consent.kind === "update" ? `${summary.name} updated to ${summary.version}.` : `${summary.name} added.`);
            setConsent(null);
          }}
          onCancel={() => {
            if (consent.kind === "update") setStatus(`${consent.manifest.name} wasn't updated.`);
            setConsent(null);
          }}
          onChooseAgain={() => {
            setConsent(null);
            void choosePackage(pickSource);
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
            <button id="plugins-guide-link" type="button" className="link-button" onClick={() => openExternal(PLUGIN_GUIDE_URL)}>
              <ExternalLink size={13} aria-hidden />
              Plugin guide<span className="visually-hidden"> (opens in your browser)</span>
            </button>
          </div>
        </Modal>
      )}

      {details && detailsPlugin && (
        <PluginDetailsModal
          plugin={detailsPlugin}
          mode={details.mode}
          fromFrame={details.fromFrame}
          opener={detailsOpener}
          addRef={addRef}
          removing={removing}
          removeError={removeError}
          reloadError={reloadError}
          onReload={target => void reload(target)}
          onUpdate={source => void choosePackage(source, true)}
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
