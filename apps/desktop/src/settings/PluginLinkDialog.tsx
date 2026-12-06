import { useEffect, useRef, useState, type FormEvent, type RefObject } from "react";
import { Modal, errorCode } from "@peppy/desktop-ui";
import type { InstallPreview } from "@peppy/generated/plugins";
import { pluginErrorText } from "./pluginDisplay";

export type PluginLinkDialogProps = {
  /** The link to start with: empty for a new add, or the last link when Choose again reopens the dialog. */
  initialUrl: string;
  /** Focus Continue instead of the field (Choose again). */
  focusContinue: boolean;
  opener: RefObject<HTMLElement | null>;
  resolveLink(url: string, signal: AbortSignal): Promise<InstallPreview | null>;
  onBusyChange(busy: boolean): void;
  /** A release was downloaded and previewed. The caller closes this dialog and continues with the preview. */
  onResolved(preview: InstallPreview): void;
  onCancel(): void;
};

type LinkError = { message: string; field: boolean };

const GITHUB_PREFIX = "https://github.com/";
const NAME_PATTERN = /^[A-Za-z0-9._-]{1,100}$/;
const PACKAGE_PATTERN = /^[a-z][a-z0-9-]{0,63}$/;
/** Native codes that point at the link itself; every other failure is an alert under the form. */
const FIELD_ERROR_CODES: ReadonlySet<string> = new Set(["plugin-link-invalid", "plugin-repo-not-found", "plugin-release-not-found"]);
const ADD_ERROR_COPY = "Couldn't add this plugin. Try again.";
const RESOLVING_COPY = "Getting the newest release from GitHub…";

const EMPTY_COPY = "Paste the plugin's GitHub link.";
const NOT_GITHUB_COPY = "Use a link that starts with https://github.com/.";
const MISSING_REPO_COPY = "This link is missing the owner or the repository. Use https://github.com/owner/repo#plugin.";
const TRAILING_SLASH_COPY = "Remove the / before #.";
const EXTRA_PATH_COPY = "Use the repository's own link, without /tree, /releases or anything else after its name.";
const INVALID_NAME_COPY = "This link's owner or repository name isn't valid.";
const NO_PACKAGE_COPY = "Add # and the plugin's name to the end, for example #whatsapp.";
const PACKAGE_COPY = "The name after # can use only lowercase letters, numbers and hyphens, and starts with a letter.";

/** The first rule (ux §1.3) the trimmed link breaks, as the copy to show. Undefined when the link is well formed. */
function linkProblem(link: string): string | undefined {
  if (link === "") return EMPTY_COPY;
  if (!link.startsWith(GITHUB_PREFIX)) return NOT_GITHUB_COPY;
  const rest = link.slice(GITHUB_PREFIX.length);
  const hash = rest.indexOf("#");
  const path = hash === -1 ? rest : rest.slice(0, hash);
  if (path.endsWith("/")) return TRAILING_SLASH_COPY;
  const parts = path.split("/");
  if (parts.length < 2) return MISSING_REPO_COPY;
  if (parts.length > 2 || path.includes("?")) return EXTRA_PATH_COPY;
  const [owner = "", repo = ""] = parts;
  if (!NAME_PATTERN.test(owner) || !NAME_PATTERN.test(repo)) return INVALID_NAME_COPY;
  if (hash === -1 || hash === rest.length - 1) return NO_PACKAGE_COPY;
  if (!PACKAGE_PATTERN.test(rest.slice(hash + 1))) return PACKAGE_COPY;
  return undefined;
}

/** Add plugin from a GitHub link: validates on submit, downloads through the bridge, and hands the preview over. */
export function PluginLinkDialog({ initialUrl, focusContinue, opener, resolveLink, onBusyChange, onResolved, onCancel }: PluginLinkDialogProps) {
  const [url, setUrl] = useState(initialUrl);
  const [error, setError] = useState<LinkError | null>(null);
  const [resolving, setResolving] = useState(false);
  const fieldRef = useRef<HTMLInputElement>(null);
  const continueRef = useRef<HTMLButtonElement>(null);
  const requestRef = useRef<AbortController | null>(null);

  /** Leaving the dialog, by Cancel, Escape, or a lock, cancels a download that is still running. */
  useEffect(() => () => requestRef.current?.abort(), []);

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (requestRef.current) return;
    const link = url.trim();
    const problem = linkProblem(link);
    if (problem !== undefined) {
      setError({ message: problem, field: true });
      fieldRef.current?.focus();
      return;
    }
    const controller = new AbortController();
    requestRef.current = controller;
    setError(null);
    setResolving(true);
    onBusyChange(true);
    try {
      const preview = await resolveLink(link, controller.signal);
      if (controller.signal.aborted) return;
      if (preview) onResolved(preview);
      else onCancel();
    } catch (failure) {
      if (controller.signal.aborted) return;
      // The session or lock changed while downloading: close without an error.
      if (errorCode(failure) === "stale") {
        onCancel();
        return;
      }
      const code = errorCode(failure);
      const field = code !== undefined && FIELD_ERROR_CODES.has(code);
      setError({ message: pluginErrorText(failure, ADD_ERROR_COPY, "link"), field });
      (field ? fieldRef : continueRef).current?.focus();
    } finally {
      requestRef.current = null;
      setResolving(false);
      onBusyChange(false);
    }
  };

  const describedBy = error ? "plugins-link-error plugins-link-hint" : "plugins-link-hint";

  return (
    <Modal
      id="plugins-link"
      title="Add plugin from GitHub"
      opener={opener}
      initialFocus={focusContinue ? continueRef : fieldRef}
      onDismiss={onCancel}
      actions={
        <>
          <button id="plugins-link-cancel" type="button" className="secondary-button" onClick={onCancel}>Cancel</button>
          <button
            ref={continueRef}
            id="plugins-link-continue"
            type="submit"
            form="plugins-link-form"
            className="primary-button"
            aria-disabled={resolving || undefined}
          >
            {resolving ? "Getting plugin…" : "Continue"}
          </button>
        </>
      }
    >
      <form id="plugins-link-form" className="plugin-modal-body plugins-link-form" noValidate onSubmit={event => void submit(event)}>
        <div className="plugins-link-field">
          <label id="plugins-link-label" htmlFor="plugins-link-url">GitHub link</label>
          <input
            id="plugins-link-url"
            ref={fieldRef}
            className="plugins-link-input"
            type="url"
            inputMode="url"
            autoComplete="off"
            spellCheck={false}
            placeholder="https://github.com/owner/repo#plugin"
            value={url}
            readOnly={resolving}
            aria-invalid={error?.field || undefined}
            aria-describedby={describedBy}
            onChange={event => {
              setUrl(event.target.value);
              setError(null);
            }}
          />
        </div>
        <p id="plugins-link-hint" className="plugins-link-hint">The plugin's page gives this link. It ends with # and the plugin's name. Plugins added from a link get update checks.</p>
        {error && <p id="plugins-link-error" className="settings-error" role="alert">{error.message}</p>}
        <p id="plugins-link-progress" className="plugins-link-hint" role="status">{resolving ? RESOLVING_COPY : ""}</p>
      </form>
    </Modal>
  );
}
