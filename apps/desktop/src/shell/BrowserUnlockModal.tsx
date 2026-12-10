import { useEffect, useRef, useState, type FormEvent, type RefObject } from "react";
import { Modal } from "@peppy/desktop-ui";
import type { BrowserUnlockResult, DesktopBridge } from "@peppy/desktop-ui/bridge-contracts";
import "./browser-unlock-modal.css";

type Props = {
  bridge: DesktopBridge;
  mcpPending: boolean;
  focusFallback: RefObject<HTMLElement | null>;
} & (
  | { variant: "locked"; onNotNow(): void; onResult(result: BrowserUnlockResult): void }
  | { variant: "key-changed"; opener?: RefObject<HTMLElement | null>; onCancel(): void }
);

const UNLOCK_WAIT_MS = 10_000;

export function BrowserUnlockModal(props: Props) {
  const { bridge, mcpPending, focusFallback, variant } = props;
  const input = useRef<HTMLInputElement>(null);
  const [remember, setRemember] = useState(false);
  const [busy, setBusy] = useState(false);
  const [waiting, setWaiting] = useState(false);
  const [anotherUnlock, setAnotherUnlock] = useState(false);
  const [error, setError] = useState("");
  const [fieldError, setFieldError] = useState(false);

  useEffect(() => {
    if (error && !busy) input.current?.focus();
  }, [error, busy]);

  useEffect(() => {
    if (!waiting) return;
    const timer = window.setTimeout(() => {
      setWaiting(false);
      setAnotherUnlock(false);
      setBusy(false);
      setError("Peppy couldn't unlock. Try again.");
    }, UNLOCK_WAIT_MS);
    return () => window.clearTimeout(timer);
  }, [waiting]);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (busy) return;
    if (!bridge.unlock_with_passphrase) {
      setError("");
      setBusy(true);
      try { await bridge.unlock_sync(); }
      catch { setError("Peppy couldn't unlock. Try again."); }
      finally { setBusy(false); }
      return;
    }
    const phrase = input.current?.value ?? "";
    if (input.current) input.current.value = "";
    if (!phrase.trim()) {
      setError("Enter your Vault key phrase.");
      setFieldError(true);
      input.current?.focus();
      return;
    }
    setError("");
    setFieldError(false);
    setBusy(true);
    try {
      const result = await bridge.unlock_with_passphrase(phrase, variant === "locked" && remember);
      if (props.variant === "locked") props.onResult(result);
      setWaiting(true);
    } catch (reason) {
      const code = typeof reason === "object" && reason !== null && "code" in reason ? reason.code : undefined;
      if (code === "busy") { setAnotherUnlock(true); setWaiting(true); return; }
      setError(code === "unlock-failed" ? variant === "key-changed" ? "That Vault key phrase didn't work. Use your current key phrase and try again." : "That Vault key phrase didn't work. Check it and try again." : "Peppy couldn't unlock. Try again.");
      setFieldError(code === "unlock-failed");
      setBusy(false);
    }
  };

  return <Modal id="browser-unlock-modal" title={variant === "locked" ? "Unlock Peppy" : "Unlock new messages"} dismissible={variant === "key-changed"} onDismiss={props.variant === "key-changed" ? props.onCancel : undefined} busy={variant === "locked" ? busy : busy && !waiting} initialFocus={input} opener={props.variant === "key-changed" ? props.opener : undefined} focusFallback={focusFallback}
    describedBy={`browser-unlock-modal-description${mcpPending ? " browser-unlock-modal-mcp-context" : ""}`}
    className="browser-unlock-panel"
    actions={<><button id={variant === "locked" ? "browser-unlock-modal-not-now" : "browser-unlock-modal-cancel"} type="button" className="secondary-button" disabled={busy && !waiting} onClick={props.variant === "locked" ? props.onNotNow : props.onCancel}>{variant === "locked" ? "Not now" : "Cancel"}</button><button id="browser-unlock-modal-submit" type="submit" form="browser-unlock-modal-form" className="primary-button" disabled={busy} aria-busy={busy || undefined}>{busy ? "Unlocking…" : "Unlock"}</button></>}>
    <p id="browser-unlock-modal-description" className="settings-note">{variant === "key-changed" ? "Your vault's key was changed on another device. Enter your current Vault key phrase to read new messages here. Older messages stay readable. This is not your Peppy account password." : bridge.unlock_with_passphrase ? "Enter your Vault key phrase to read and send messages. This is not your Peppy account password." : "Unlock Peppy to read and send messages."}</p>
    {mcpPending && <p id="browser-unlock-modal-mcp-context" className="browser-unlock-mcp-context" data-tone="warning">An AI client is waiting for your approval. You'll review what it can access after you unlock.</p>}
    <form id="browser-unlock-modal-form" data-unlock-variant={variant} onSubmit={event => void submit(event)} noValidate>
      {bridge.unlock_with_passphrase && <><label htmlFor="browser-unlock-modal-passphrase">Vault key phrase</label>
      <input ref={input} id="browser-unlock-modal-passphrase" type="password" name="passphrase" autoComplete="current-password" autoCapitalize="off" spellCheck={false} disabled={busy} aria-invalid={fieldError || undefined} aria-describedby={error ? "browser-unlock-modal-error" : undefined} onInput={() => { setError(""); setFieldError(false); }} /></>}
      <p id="browser-unlock-modal-error" className="settings-error">{error}</p>
      {anotherUnlock && <p id="browser-unlock-modal-busy-status" role="status">Another unlock is in progress…</p>}
      {variant === "locked" && bridge.unlock_with_passphrase && <div id="browser-unlock-modal-remember-group">
        <input id="browser-unlock-modal-remember" type="checkbox" checked={remember} onChange={event => setRemember(event.target.checked)} disabled={busy} aria-describedby="browser-unlock-modal-remember-warning" />
        <label id="browser-unlock-modal-remember-label" htmlFor="browser-unlock-modal-remember">Remember on this browser</label>
        <p id="browser-unlock-modal-remember-warning" className="settings-note">Anyone who uses this browser profile can open your vault without the key phrase.</p>
      </div>}
    </form>
  </Modal>;
}
