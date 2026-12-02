import { useEffect, useRef, useState, type FormEvent, type RefObject } from "react";
import { Modal } from "@peppy/desktop-ui";
import type { BrowserRememberAvailability, BrowserUnlockResult, DesktopBridge } from "@peppy/desktop-ui/bridge-contracts";
import "./browser-unlock-modal.css";

type Props = {
  bridge: DesktopBridge;
  mcpPending: boolean;
  focusFallback: RefObject<HTMLElement | null>;
  onNotNow(): void;
  onResult(result: BrowserUnlockResult): void;
};

const UNLOCK_WAIT_MS = 10_000;

export function BrowserUnlockModal({ bridge, mcpPending, focusFallback, onNotNow, onResult }: Props) {
  const input = useRef<HTMLInputElement>(null);
  const [availability, setAvailability] = useState<BrowserRememberAvailability | "loading">(bridge.remember_availability && bridge.unlock_with_passphrase ? "loading" : "unsupported");
  const [remember, setRemember] = useState(false);
  const [busy, setBusy] = useState(false);
  const [waiting, setWaiting] = useState(false);
  const [anotherUnlock, setAnotherUnlock] = useState(false);
  const [signingIn, setSigningIn] = useState(false);
  const signingInRef = useRef(false);
  const [error, setError] = useState("");
  const [fieldError, setFieldError] = useState(false);

  useEffect(() => {
    let active = true;
    if (bridge.unlock_with_passphrase) void bridge.remember_availability?.().then(value => { if (active) setAvailability(value); }).catch(() => { if (active) setAvailability("unsupported"); });
    return () => { active = false; };
  }, [bridge]);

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

  const signIn = async () => {
    if (signingInRef.current || !bridge.hosted_app_sign_in) return;
    signingInRef.current = true;
    setSigningIn(true);
    setError("");
    setFieldError(false);
    try { await bridge.hosted_app_sign_in(); }
    catch { setError("Peppy couldn't open sign-in. Try again."); }
    finally { signingInRef.current = false; setSigningIn(false); }
  };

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
      const result = await bridge.unlock_with_passphrase(phrase, remember);
      onResult(result);
      setWaiting(true);
    } catch (reason) {
      const code = typeof reason === "object" && reason !== null && "code" in reason ? reason.code : undefined;
      if (code === "busy") { setAnotherUnlock(true); setWaiting(true); return; }
      setError(code === "unlock-failed" ? "That Vault key phrase didn't work. Check it and try again." : "Peppy couldn't unlock. Try again.");
      setFieldError(code === "unlock-failed");
      setBusy(false);
    }
  };

  return <Modal id="browser-unlock-modal" title="Unlock Peppy" dismissible={false} busy={busy} initialFocus={input} focusFallback={focusFallback}
    describedBy={`browser-unlock-modal-description${mcpPending ? " browser-unlock-modal-mcp-context" : ""}`}
    className="browser-unlock-panel"
    actions={<><button id="browser-unlock-modal-not-now" type="button" className="secondary-button" disabled={busy && !waiting} onClick={onNotNow}>Not now</button><button id="browser-unlock-modal-submit" type="submit" form="browser-unlock-modal-form" className="primary-button" disabled={busy} aria-busy={busy || undefined}>{busy ? "Unlocking…" : "Unlock"}</button></>}>
    <p id="browser-unlock-modal-description" className="settings-note">{bridge.unlock_with_passphrase ? "Enter your Vault key phrase to read and send messages. This is not your Peppy account password." : "Unlock Peppy to read and send messages."}</p>
    {mcpPending && <p id="browser-unlock-modal-mcp-context" className="browser-unlock-mcp-context" data-tone="warning">An AI client is waiting for your approval. You'll review what it can access after you unlock.</p>}
    <form id="browser-unlock-modal-form" onSubmit={event => void submit(event)} noValidate>
      {bridge.unlock_with_passphrase && <><label htmlFor="browser-unlock-modal-passphrase">Vault key phrase</label>
      <input ref={input} id="browser-unlock-modal-passphrase" type="password" name="passphrase" autoComplete="current-password" autoCapitalize="off" spellCheck={false} disabled={busy} aria-invalid={fieldError || undefined} aria-describedby={error ? "browser-unlock-modal-error" : undefined} onInput={() => { setError(""); setFieldError(false); }} /></>}
      <p id="browser-unlock-modal-error" className="settings-error">{error}</p>
      {anotherUnlock && <p role="status">Another unlock is in progress…</p>}
      {availability === "loading" && <div id="browser-unlock-modal-remember-loading" aria-hidden="true" />}
      {availability !== "unsupported" && availability !== "loading" && <div id="browser-unlock-modal-remember-group">
        <label htmlFor="browser-unlock-modal-remember"><input id="browser-unlock-modal-remember" type="checkbox" checked={remember} onChange={event => setRemember(event.target.checked)} disabled={busy || availability !== "available"} aria-describedby={`browser-unlock-modal-remember-warning${availability === "no-account-session" ? " browser-unlock-modal-remember-reason" : ""}`} /> Remember on this browser</label>
        <p id="browser-unlock-modal-remember-warning" className="settings-note">Anyone who uses this browser profile can open your vault without the key phrase.</p>
        {availability === "no-account-session" && <><p id="browser-unlock-modal-remember-reason" className="settings-note">To remember your key phrase on this browser, sign in to Peppy first.</p>{bridge.hosted_app_sign_in && <button id="browser-unlock-modal-sign-in" type="button" className="link-button" disabled={busy || signingIn} onClick={() => void signIn()}>Sign in to Peppy</button>}</>}
      </div>}
    </form>
  </Modal>;
}
