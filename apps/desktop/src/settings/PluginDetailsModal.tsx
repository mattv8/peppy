import { useEffect, useRef, type RefObject } from "react";
import { Modal, Puzzle, TriangleAlert } from "@peppy/desktop-ui";
import type { PluginSummary } from "@peppy/generated/plugins";
import type { PluginPhoneRulesEntry, PluginPhoneRulesStatus } from "@peppy/desktop-ui/bridge-contracts";
import { GrantGroup } from "./PluginInstallConsent";
import { grantLists, pluginIconSrc } from "./pluginDisplay";
import { PluginUpdates } from "./PluginUpdates";
import { SourceFact } from "./PluginRow";
import { type PackageSource, isStopped, stoppedReason } from "./pluginSettingsHelpers";

export type PluginDetailsModalProps = {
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
export function PluginDetailsModal(props: PluginDetailsModalProps) {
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
        <div id="plugin-details-modal-actions" className="plugin-detail-actions">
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
