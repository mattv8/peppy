import { useState } from "react";
import { bridge } from "../bridge/bridge";
import { updateApi, useUpdateStatus } from "./updates";

const busyPhase = (phase: string) => ["checking", "downloading", "installing"].includes(phase);
const isLinuxPackage = (packageKind: string) => packageKind === "deb" || packageKind === "rpm";

export async function openReleaseNotes(url: string): Promise<void> {
  const parsed = new URL(url);
  if (parsed.protocol !== "https:" || parsed.hostname !== "github.com" || parsed.port || parsed.username || parsed.password || !parsed.pathname.startsWith("/mattv8/peppy/releases/")) {
    throw new Error("Release notes link was not recognized.");
  }
  if (!bridge.open_external_url) throw new Error("External links are unavailable.");
  await bridge.open_external_url(parsed.toString());
}

function statusText(status: NonNullable<ReturnType<typeof useUpdateStatus>["status"]>): string {
  if (status.phase === "disabled") return "Updates are unavailable for this build.";
  if (status.phase === "idle") return status.lastCheckedAt ? "No update is currently ready." : "No update check has run yet.";
  if (status.phase === "checking") return "Checking for updates…";
  if (status.phase === "downloading") return `Downloading ${status.availableVersion ?? "the update"}…`;
  if (status.phase === "ready") return `Version ${status.availableVersion ?? ""} is ready to install.`;
  if (status.phase === "installed") return `Version ${status.availableVersion ?? ""} is installed. Restart Peppy to use it.`;
  if (status.phase === "deferred") return `Restart into version ${status.availableVersion ?? ""} is deferred until ${status.deferredUntil ?? "later"}.`;
  if (status.phase === "authorization_required") return "An operating system authorization prompt is required before this update can install.";
  if (status.phase === "installing") return "Installing update…";
  return "";
}

export function UpdatesSettings() {
  const { status, error, busy, refresh, run } = useUpdateStatus(true);
  const [notesError, setNotesError] = useState("");
  if (status?.distribution === "app_store") return null;
  const phaseBusy = busy || Boolean(status && busyPhase(status.phase));
  const actionDisabled = phaseBusy || !status;
  const disabledBuild = status?.phase === "disabled";
  const disabledChannel = status?.channel === "disabled";
  const restartLabel = status?.phase === "authorization_required" ? "Authorize and restart" : "Restart now";

  const errorMessages = <>
    {error && <p className="settings-error" role="alert">{error}</p>}
    {notesError && <p className="settings-error" role="alert">{notesError}</p>}
  </>;

  return <section id="settings-updates" className="settings-card" data-settings-section="updates" aria-labelledby="settings-updates-title" aria-busy={phaseBusy || undefined}>
    <h2 id="settings-updates-title">Updates</h2>
    {status ? <>
      <div className="settings-action-row">
        <div className="settings-action-row-copy">
          <p className="settings-update-version"><strong>Peppy {status.currentVersion}</strong><span className="settings-badge">{status.channel}</span></p>
          <p id="update-status" role="status" aria-live="polite">{statusText(status)}</p>
          {!disabledChannel && <p className="settings-note">Last checked: {status.lastCheckedAt ?? "Never checked"}</p>}
        </div>
        {!disabledBuild && <div className="settings-action-row-actions" data-update-actions>
          {!disabledChannel && <button className="secondary-button" type="button" disabled={actionDisabled} onClick={() => void run(updateApi.check)}>{status.phase === "error" ? "Retry" : "Check now"}</button>}
          {(status.phase === "ready" || status.phase === "installed" || status.phase === "deferred" || status.phase === "authorization_required") && <button className="primary-button" type="button" disabled={actionDisabled || !status.canRestart} onClick={() => void run(updateApi.restart)}>{restartLabel}</button>}
          {(status.phase === "ready" || status.phase === "installed") && <button className="secondary-button" type="button" disabled={actionDisabled} onClick={() => void run(updateApi.defer)}>Later</button>}
          {status.releaseNotesUrl && <button className="secondary-button" type="button" disabled={phaseBusy} onClick={() => { setNotesError(""); void openReleaseNotes(status.releaseNotesUrl!).catch(() => setNotesError("Release notes could not be opened.")); }}>Release notes</button>}
        </div>}
      </div>
      {(status.progressPercent !== null || status.phase === "downloading") && <progress id="update-progress" value={status.progressPercent ?? undefined} max={100} aria-label="Update download progress">{status.progressPercent ?? "Downloading"}</progress>}
      {status.phase === "error" && <p className="settings-error" role="alert">{status.message ?? "The update could not be completed."}</p>}
      {status.message && status.phase !== "error" && status.phase !== "installed" && <p className="settings-note">{status.message}</p>}
      {status.phase === "installed" && status.message && status.message !== statusText(status) && <p className="settings-error" role="alert">{status.message}</p>}
      {(status.phase === "ready" || status.phase === "deferred" || status.phase === "installed") && !status.canRestart && !status.message && <p className="settings-note">Restart is not available yet.</p>}
      {errorMessages}
      {isLinuxPackage(status.packageKind) && !status.unattended && <p className="settings-note">Package updates require operating system authorization. An administrator can configure Peppy-only unattended updates.</p>}
      {!disabledChannel && <div className="settings-subsection">
        <div id="automatic-updates-row" className="settings-control-row"><label htmlFor="automatic-updates">Automatically download updates</label><span className="settings-switch"><input id="automatic-updates" type="checkbox" role="switch" checked={status.automatic} aria-checked={status.automatic} disabled={actionDisabled} onChange={(event) => void run(() => updateApi.setAutomatic(event.target.checked))} /><span aria-hidden /></span></div>
      </div>}
    </> : <>
      <p id="update-status" role="status" aria-live="polite">{!error ? "Loading update status…" : ""}</p>
      {errorMessages}
      {error && !status && <button className="secondary-button" type="button" disabled={busy} onClick={() => void refresh(true)}>Retry loading updates</button>}
    </>}
  </section>;
}
