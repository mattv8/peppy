import type { PluginSummary } from "@peppy/generated/plugins";
import { updateStatus } from "./pluginSettingsHelpers";

export type PluginUpdatesProps = {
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
export function PluginUpdates({ plugin, updating, checking, note, checkFailed, error, onToggleChecks, onCheckNow, onUpdate, onCancel }: PluginUpdatesProps) {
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
