import { useState, type RefObject } from "react";
import { Info, Modal, Puzzle, TriangleAlert, errorCode } from "@peppy/desktop-ui";
import type { InstallPreview, PluginSummary } from "@peppy/generated/plugins";
import { egressLevel, grantLists, pluginErrorText, pluginIconSrc, type Egress, type GrantRow } from "./pluginDisplay";

export type PluginInstallConsentProps = {
  /** The preview that needs the person's approval: a new plugin, or an update that grows what it can do. */
  preview: InstallPreview;
  install(previewId: string): Promise<PluginSummary>;
  /** The icon of the installed plugin an update replaces; used when the preview carries none. */
  installedIconDataUrl?: string;
  opener: RefObject<HTMLElement | null>;
  /** Focused when the opener has gone, such as a row's Update button after the update installed. */
  focusFallback?: RefObject<HTMLElement | null>;
  onInstalled(summary: PluginSummary): void;
  onCancel(): void;
  /** The session or lock changed before the install finished: close without an error. */
  onStale(): void;
  /** Closes the modal and picks the package again, after the preview expired. */
  onChooseAgain(): void;
};

const EGRESS_COPY: Record<Egress, { warning: boolean; title: string; text: string }> = {
  sends: {
    warning: true,
    title: "This plugin can send what it reads to the internet",
    text: "It can read the data listed below and send it to the addresses listed below. Peppy can't see or undo what it sends.",
  },
  connects: {
    warning: true,
    title: "This plugin can connect to the internet",
    text: "It can send anything you type into it to the addresses listed below. Peppy can't see or undo what it sends.",
  },
  local: { warning: false, title: "This plugin stays on this computer", text: "It can read the data listed below, but it can't connect to the internet." },
  phone: {
    warning: false,
    title: "This plugin can act on your phone",
    text: "It can change how your phone handles some texts, listed below. It can't read your messages or contacts, and it can't connect to the internet.",
  },
  none: { warning: false, title: "This plugin can't see your messages", text: "It can't read your messages or contacts, and it can't connect to the internet." },
};

export function GrantGroup({ title, headingId, listId, rows, empty }: { title: string; headingId: string; listId: string; rows: GrantRow[]; empty?: string }) {
  return (
    <div className="plugin-modal-group">
      <h3 id={headingId}>{title}</h3>
      {rows.length > 0 || empty === undefined ? (
        <ul id={listId} className="plugin-grant-list" aria-labelledby={headingId}>
          {rows.map(row => {
            const Icon = row.icon;
            return (
              <li key={row.key}>
                <Icon size={16} strokeWidth={1.75} aria-hidden />
                <span>
                  <b data-grant-new={row.isNew ? "" : undefined} data-origin={row.origin ? "" : undefined}>{row.title}</b>
                  {row.detail !== undefined && <small>{row.detail}</small>}
                </span>
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="plugin-modal-note">{empty}</p>
      )}
    </div>
  );
}

/** Install consent for a new plugin, or an update that adds access. Nothing is installed until the box is checked and confirmed. */
/** "From github.com/owner/repo, release tag": the link's host and repository, as plain text rather than a link. */
const sourceLine = (link: { url: string; tag: string }): string => `From ${link.url.replace(/^https:\/\//, "").split("#")[0]}, release ${link.tag}`;

/** "owner/repo" of a GitHub link, for copy. */
export const linkRepoName = (url: string): string => url.replace(/^https:\/\/github\.com\//, "").split("#")[0];



export function PluginInstallConsent({ preview, install, installedIconDataUrl, opener, focusFallback, onInstalled, onCancel, onStale, onChooseAgain }: PluginInstallConsentProps) {
  const { manifest } = preview;
  const update = preview.kind === "update";
  /** Only the update source changes: the installed files stay as they are (native decides; the renderer trusts it). */
  const sourceOnly = preview.sourceChangeOnly === true && preview.link !== undefined;
  /** A link update that replaces the plugin's files. */
  const replacesFiles = update && preview.link !== undefined && !sourceOnly;
  const repo = preview.link ? linkRepoName(preview.link.url) : "";
  const name = manifest.name;
  const [checked, setChecked] = useState(false);
  const [installing, setInstalling] = useState(false);
  const [error, setError] = useState("");
  const [expired, setExpired] = useState(false);
  const grants = grantLists(manifest, update ? preview.added : undefined);
  const egress = egressLevel(manifest);
  const copy = EGRESS_COPY[egress];
  const iconSrc = pluginIconSrc(preview.iconDataUrl) ?? pluginIconSrc(installedIconDataUrl);
  const versionText = update ? `Version ${preview.current?.version ?? ""} to ${manifest.version}` : `Version ${manifest.version}`;
  const identity = manifest.author ? `${versionText}, by ${manifest.author}` : versionText;
  const verb = update ? "update" : "add";

  const confirm = async () => {
    setInstalling(true);
    setError("");
    try {
      onInstalled(await install(preview.previewId));
    } catch (failure) {
      if (errorCode(failure) === "stale") {
        onStale();
        return;
      }
      if (errorCode(failure) === "plugin-approval-declined") {
        onCancel();
        return;
      }
      if (errorCode(failure) === "plugin-preview-expired") setExpired(true);
      setError(pluginErrorText(failure, `Couldn't ${verb} ${name}. Try again.`));
    } finally {
      setInstalling(false);
    }
  };

  const actions = expired ? (
    <>
      <button id="plugin-install-cancel" type="button" className="secondary-button" onClick={onCancel}>Cancel</button>
      <button id="plugin-install-confirm" type="button" className="primary-button" onClick={onChooseAgain}>Choose again</button>
    </>
  ) : (
    <>
      <button id="plugin-install-cancel" type="button" className="secondary-button" disabled={installing} onClick={onCancel}>Cancel</button>
      <button id="plugin-install-confirm" type="button" className="primary-button" disabled={!checked || installing} onClick={() => void confirm()}>
        {sourceOnly ? "Use this link" : replacesFiles ? "Update" : update ? "Update plugin" : "Add plugin"}
      </button>
    </>
  );

  return (
    <Modal
      id="plugin-install-consent"
      title={sourceOnly ? `Get ${name} updates from this link?` : replacesFiles ? `Update ${name} from this link?` : update ? `Update ${name}?` : `Add ${name}?`}
      opener={opener}
      focusFallback={focusFallback}
      busy={installing}
      onDismiss={onCancel}
      describedBy="plugin-install-warning"
      actions={actions}
    >
      <div id="plugin-install-body" className="plugin-modal-body" data-install-mode={update ? "update" : "add"} data-egress={egress}>
        {error && <p id="plugin-install-error" className="settings-error" role="alert">{error}</p>}
        {installing && <p id="plugin-install-progress" role="status">{update ? `Updating ${name}…` : `Adding ${name}…`}</p>}
        <div id="plugin-install-identity" className="plugin-identity">
          {iconSrc ? <img className="plugin-icon" src={iconSrc} width={32} height={32} alt="" /> : <span className="plugin-icon plugin-icon-fallback" style={{ width: 32, height: 32 }} aria-hidden="true"><Puzzle size={16} aria-hidden /></span>}
          <strong>{name}</strong>
          <small>{identity}</small>
        </div>
        {sourceOnly && (
          <p id="plugin-install-source-change">{`${name} ${manifest.version} is already added. Future updates come from ${repo} on GitHub.`}</p>
        )}
        {replacesFiles && (
          <p id="plugin-install-replace">{`This replaces ${name}'s files with the release from ${repo}. Future updates come from there.`}</p>
        )}
        {manifest.description && <p id="plugin-install-description">{manifest.description}</p>}
        <p id="plugin-install-review-note" className="plugin-modal-note">Peppy doesn't review plugins. The name and author come from the plugin itself. Add only plugins from people you trust.</p>
        {preview.link && <p id="plugin-install-source" className="plugin-modal-note">{sourceLine(preview.link)}</p>}
        <div id="plugin-install-warning" className="plugin-egress-notice" data-tone={copy.warning ? "warning" : undefined} role="note">
          {copy.warning ? <TriangleAlert size={16} aria-hidden /> : <Info size={16} aria-hidden />}
          <div>
            <strong>{copy.title}</strong>
            <p>{copy.text}</p>
          </div>
        </div>
        <GrantGroup title="It can read" headingId="plugin-install-reads-title" listId="plugin-install-reads" rows={grants.reads} empty="Nothing from your messages or contacts." />
        <GrantGroup title="It can connect to" headingId="plugin-install-origins-title" listId="plugin-install-origins" rows={grants.origins} empty="Nothing. It can't connect to the internet." />
        <GrantGroup title="It adds" headingId="plugin-install-adds-title" listId="plugin-install-adds" rows={grants.adds} />
        {grants.phone.length > 0 && (
          <>
            <GrantGroup title="On your phone, it can" headingId="plugin-install-phone-title" listId="plugin-install-phone" rows={grants.phone} />
            <p id="plugin-install-phone-note" className="plugin-modal-note">Your phone follows this plugin's rules without asking. You can turn them off on the phone, in Account, then Plugin rules.</p>
          </>
        )}
        <p id="plugin-install-never" className="plugin-modal-note">Plugins can't send messages, and they never see one-time codes or your phone's notifications.</p>
        <label className="settings-check">
          <input id="plugin-install-check" type="checkbox" checked={checked} disabled={installing} onChange={event => setChecked(event.target.checked)} />
          <span>{update ? "I trust this update with this access." : "I trust this plugin with this access."}</span>
        </label>
      </div>
    </Modal>
  );
}
