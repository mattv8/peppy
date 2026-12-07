import { useState, type RefObject } from "react";
import { Modal, errorCode } from "@peppy/desktop-ui";
import type { ConnectorsStatusView } from "@peppy/desktop-ui/bridge-contracts";
import { bridge } from "../bridge/bridge";

export const CONNECTOR_DEVICES_NOT_READY = "connector_devices_not_ready";
/** Decided copy for a connector another vault already uses (decisions.md, W4 and W5 dispatch). */
const CONNECTOR_IN_USE_TEXT = "This server's connector is already used by another vault. Ask your server operator to set up a separate connector for this vault.";

export function consentErrorText(code: string | undefined): string {
  if (code === CONNECTOR_DEVICES_NOT_READY) return "Waiting for your devices to update. Check Connected apps for the list.";
  if (code === "connector_in_use") return CONNECTOR_IN_USE_TEXT;
  if (code === "connector_at_capacity") return "Connected apps are full right now. Nothing was turned on. Try again later.";
  return "Couldn't turn on connected apps. Try again.";
}

export type ConnectorCustodyConsentProps = {
  /** The server origin the connector runs beside; the consent names it. */
  serverOrigin: string;
  hosted?: boolean;
  opener: RefObject<HTMLElement | null>;
  /** Called with the new status once the connector is enabled. */
  onEnabled(status: ConnectorsStatusView): void;
  onPendingChange(pending: boolean): void;
  onClose(): void;
};

/** Custody consent before connected apps start (ux.md §7.5). Nothing is enabled until the box is checked. */
export function ConnectorCustodyConsent({ serverOrigin, hosted = false, opener, onEnabled, onPendingChange, onClose }: ConnectorCustodyConsentProps) {
  const [consented, setConsented] = useState(false);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");

  const enable = async () => {
    if (!consented || pending) return;
    setPending(true);
    setError("");
    onPendingChange(true);
    try {
      const status = await bridge.connector_enable!();
      onEnabled(status);
      onClose();
    } catch (reason) {
      setError(consentErrorText(errorCode(reason)));
    } finally {
      setPending(false);
      onPendingChange(false);
    }
  };

  return (
    <Modal
      id="connector-custody-consent"
      title="Turn on connected apps"
      opener={opener}
      focusFallback={opener}
      busy={pending}
      dismissible={!pending}
      onDismiss={onClose}
      actions={<>
        <button id="connector-custody-consent-cancel" type="button" className="secondary-button" disabled={pending} onClick={onClose}>Cancel</button>
        <button id="connector-custody-consent-enable" type="button" className="primary-button" aria-busy={pending || undefined} disabled={!consented || pending} onClick={() => void enable()}>Turn on connected apps</button>
      </>}
    >
      <div className="plugin-modal-body" data-custody={hosted ? "hosted" : "self-hosted"}>
        {error && <p id="connector-custody-consent-error" className="settings-error" role="alert">{error}</p>}
        {pending && <p id="connector-custody-consent-progress" role="status">Setting up connected apps… <small>This can take a minute or two.</small></p>}
        {hosted ? <>
          <p>Peppy's connector runs on Peppy's servers. To sync your connected apps, it will be able to decrypt your whole vault: your texts, contacts and everything else in it, not only WhatsApp. It sends your replies when you press Send.</p>
          <button id="connector-custody-privacy" type="button" className="link-button" onClick={() => void bridge.open_external_url?.("https://peppy.pro/privacy").catch(() => undefined)}>Privacy policy<span className="visually-hidden"> (opens in your browser)</span></button>
        </> : <p>This server at {serverOrigin} will be able to decrypt this vault to sync your connected apps. It sends your replies to those apps when you press Send.</p>}
        <p className="plugin-modal-note">Your phone still sends and receives your texts. You can turn this off later in Connected apps.</p>
        <label className="settings-check">
          <input id="connector-custody-consent-check" type="checkbox" checked={consented} disabled={pending} onChange={event => setConsented(event.target.checked)} />
          {hosted ? "Peppy's connector can decrypt my whole vault." : "This server can decrypt this vault for connected apps."}
        </label>
      </div>
    </Modal>
  );
}
