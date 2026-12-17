import { useEffect, useRef, useState } from "react";
import { ExternalLink, Info, Lock, Modal, Plus, errorCode } from "@peppy/desktop-ui";
import { PluginSurface } from "@peppy/desktop-ui/plugin-ui";
import type { InstallPreview, PluginSummary } from "@peppy/generated/plugins";
import type { PluginPhoneRules } from "@peppy/desktop-ui/bridge-contracts";
import { bridge } from "../bridge/bridge";
import type { usePlugins } from "../plugins/usePlugins";
import { PluginInstallConsent } from "./PluginInstallConsent";
import { PluginLinkDialog } from "./PluginLinkDialog";
import { pluginErrorText } from "./pluginDisplay";
import { scrollSettingsSection } from "./scrollToSection";
import { pluginDomId } from "./settingsSections";
import { PluginRow } from "./PluginRow";
import { PluginDetailsModal } from "./PluginDetailsModal";
import {
  ADD_ERROR_COPY,
  CHECK_ERROR_COPY,
  PLUGIN_GUIDE_URL,
  focusById,
  installedCopy,
  omitKey,
  onOff,
  onSourceMenuKeyDown,
  openExternal,
  phonesOf,
  sameCopy,
  type ConsentRequest,
  type DetailsState,
  type LinkDialogRequest,
  type PackageSource,
} from "./pluginSettingsHelpers";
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
    scrollSettingsSection("settings-plugins");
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
          <div id="settings-plugin-dev-folders" className="settings-setting-group">
            <div className="settings-control-row">
              <label htmlFor="plugin-dev-folders-switch">Run unsigned plugin folders</label>
              <span className="settings-switch">
                <input id="plugin-dev-folders-switch" type="checkbox" role="switch" aria-checked={developerFolders} aria-describedby="plugin-dev-folders-hint" checked={developerFolders} disabled={developerBusy} onChange={event => void setDeveloperFolderState(event.target.checked)} />
                <span aria-hidden />
              </span>
            </div>
            <p id="plugin-dev-folders-hint" className="settings-note">For plugin authors, for this desktop session only. Peppy can't check who made these files.</p>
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
        onOpenSettings={() => scrollSettingsSection(`settings-plugin-${dom}`)}
        onRemove={() => onRemove(plugin.id)}
      />
    </section>
  );
}
