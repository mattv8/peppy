import { useEffect, useRef, useState, type ReactNode } from "react";
import { BillingElsewhereNotice, StorePlanOptions } from "@peppy/desktop-ui";
import { bridge, type BillingSummaryView, type ComputerClaimantView, type EnrollmentView, type PurchaseOptions, type StoreProduct } from "../bridge/bridge";
import { peppyCopy, type PeppyCopyKey } from "../generated/peppyCopy";
import { errorCode } from "../bridge/bridgeErrors";
import { PRIVACY_POLICY_URL } from "../settings/PrivacySettings";

export type Mode = "hosted" | "self-hosted";
export type HostedPath = "chooser" | "existing" | "new";
export type Route = "checking" | "chooser" | "new" | "enrollment" | "lapsed" | "billing" | "provisioning" | "passphrase";
export type Method = "transfer" | "shared_secret";
export type Stage = EnrollmentView["stage"] | ComputerClaimantView["stage"] | "computer_claim_error";
export type InvitationAttempt = "idle" | "starting" | "active" | "stopped";
export type PendingOperation = { id: number; label: PeppyCopyKey };
export type SignInProvider = "apple" | "google";
export type EnrollmentOperation = { action: (isCurrent: () => boolean) => Promise<EnrollmentView>; retry: () => void; label: PeppyCopyKey; startOver?: boolean; reconcileCreateOwner?: boolean };

export const copy = (key: PeppyCopyKey) => peppyCopy[key];
const TERMS_OF_USE_URL = "https://peppy.pro/terms";
export const COMPUTER_TRANSIENT_ERRORS = ["offline", "network", "server-rejected", "server-response", "computer_transient"];
const openExternal = async (url: string) => {
  if (!bridge.open_external_url) throw new Error("External links are unavailable.");
  await bridge.open_external_url(url);
};
export const pollingStages = new Set<Stage>(["waiting_phone", "verify_phone", "phone_approved"]);
export const reconciliationStages = new Set<Stage>(["server", "setup", "signin"]);
export const pollIntervalMs = 4_000;
export const ownerReconcileRetryMs = 1_000;
export const maxOwnerStatusRetries = 15;
export const invitePollBackoffMs = [1_000, 2_000, 5_000, 10_000];
export const qrOptions = { errorCorrectionLevel: "M" as const, margin: 4, width: 512 };
export const methodHints: Record<Method, string> = {
  transfer: "Approve only after the codes match. Your phone then receives this device's vault keys directly.",
  shared_secret: "After scanning, your phone asks for the vault key phrase. Enter it there, then compare the codes.",
};

export const nativeSetupPromptHint = (mode: "open" | "protected") => {
  const native = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
  if (native) {
    return copy(mode === "open" ? "setup_self_hosted_prompts_hint_open" : "setup_self_hosted_prompts_hint_protected");
  }
  return mode === "open"
    ? "Your admin password and vault key phrase will be requested separately."
    : "Your setup code, admin password, and vault key phrase will be requested separately.";
};

// Native transport/host codes and the enrollment domain codes that have their own message.
// Anything outside this list is reported as "unavailable" so arbitrary text never reaches the UI.
const diagnosticErrorCodes = new Set<string>([
  "offline", "network", "local-tls-config", "secure-store-unavailable", "native-dialog", "platform-gate", "enrollment", "server-rejected",
  "response-too-large", "host-state", "invalid-origin", "https-required",
  "server-required",
  "hosted-session-required", "credentials-required", "database-key-missing", "database-key-mismatch", "credential-mismatch", "origin-binding",
  "host-config", "server-response", "revoked", "wrong-passphrase", "vault-secret-mismatch", "credential-changed", "enrollment-state", "database-key-conflict",
  "invalid_setup_token", "instance_already_claimed", "setup_window_closed", "invite_invalid", "vault_owner_required",
  "username_taken", "invalid_username", "vault_request_completed", "request_completed_without_material", "vault-secret-unavailable", "hosted-checkpoint-invalid",
  "vault_not_found", "request_not_found", "request_not_approved", "operation_conflict", "admin-password-length",
  "owner-status-pending", "identity-preserved", "computer-discard-ownership-unproven", "session-draining", "filesystem", "computer_transient",
]);
export const diagnosticErrorCode = (code: unknown): string => typeof code === "string" && diagnosticErrorCodes.has(code) ? code : "unavailable";
export const thrownErrorCode = (error: unknown): string => diagnosticErrorCode(errorCode(error));
export const computerFailureMessage = (errorCode: string, finishing: boolean) => {
  if (COMPUTER_TRANSIENT_ERRORS.includes(errorCode)) return copy(finishing ? "computer_finishing_retry_body" : "computer_approved_transient_body");
  if (errorCode === "identity-preserved") return copy("computer_error_identity_preserved");
  if (errorCode === "secure-store-unavailable") return copy("computer_error_secure_store");
  if (errorCode === "hosted-session-required") return copy("computer_error_hosted_session_required");
  return enrollmentErrorMessage(errorCode);
};
export const computerDiscardFailureMessage = (errorCode: string) => copy(errorCode === "computer-discard-ownership-unproven" ? "computer_discard_error_ownership"
  : errorCode === "session-draining" ? "computer_discard_error_draining"
    : errorCode === "secure-store-unavailable" ? "computer_discard_error_secure_store"
      : ["host-state", "host-config", "filesystem"].includes(errorCode) ? "computer_discard_error_filesystem" : "computer_discard_error_generic");

export const enrollmentErrorMessage = (errorCode: EnrollmentView["errorCode"]) => {
  if (errorCode === "offline") return "Peppy could not connect to the server. Check the server address, that the server is running, and its HTTPS certificate, then try again.";
  if (errorCode === "network") return "Peppy could not start a network connection to your server. Try again.";
  if (errorCode === "local-tls-config") return "This Peppy build's local HTTPS certificate authority is invalid, so it cannot secure the connection. Rebuild the development app; the server does not need to change.";
  if (errorCode === "secure-store-unavailable") return "Secure storage could not be used: a protected record is invalid or the operating system denied access. Setup stopped to protect your keys.";
  if (errorCode === "server-rejected") return "The server refused this request. Check the server address, then try again.";
  if (errorCode === "response-too-large") return "The server sent a response that is too large for Peppy to accept.";
  if (errorCode === "host-state") return "Peppy's local state is unavailable. Restart Peppy, then try again.";
  if (errorCode === "invalid-origin") return "That server address is not allowed. Check it, then try again.";
  if (errorCode === "server-required") return "This device has no server selected. Choose Peppy Hosted or enter your server address, then try again.";
  if (errorCode === "host-config") return "Peppy's native host configuration could not be read or saved. Try again.";
  if (errorCode === "server-response") return "The server's response could not be read or verified by this device. Check the server and this Peppy build, then try again.";
  if (errorCode === "revoked") return "The server no longer accepts this device's saved credential. It was revoked or is invalid.";
  if (errorCode === "wrong-passphrase") return "That vault key phrase does not match the pending vault. Check it and try again.";
  if (errorCode === "vault-secret-mismatch") return "The vault key phrase saved on this device does not match this vault, so the phone was not approved. The saved phrase was not changed.";
  if (errorCode === "credential-changed") return "The saved credential changed while setup was running. Try again.";
  if (errorCode === "enrollment-state") return "The phone has not finished its connection request yet. Wait for it to finish, then try again.";
  if (errorCode === "database-key-conflict") return "A protected database key already exists on this device and was not replaced. Try again.";
  if (errorCode === "credential-mismatch") return "The saved credential, the server, or this device's local database do not match each other. Check that this device is linked to the right server, then try again.";
  if (errorCode === "credentials-required") return "No saved device credential was found for this server, so this device cannot open its saved data. No local data was changed.";
  if (errorCode === "database-key-missing") return "The protected key for this device's local database is missing. Peppy did not create a new key or change the database.";
  if (errorCode === "database-key-mismatch") return "The protected key does not open this device's local database. No local data was changed.";
  if (errorCode === "origin-binding") return "The saved credential is bound to a different server address than this one. No local data was changed.";
  if (errorCode === "enrollment") return "Enrollment could not be matched to this device's local state or to the server's response. Check this device and the server, then try again.";
  if (errorCode === "invalid_setup_token") return copy("enrollment_error_invalid_setup_token");
  if (errorCode === "instance_already_claimed") return copy("enrollment_error_already_claimed");
  if (errorCode === "setup_window_closed") return "Setup window closed. Restart the server to continue setup.";
  if (errorCode === "https-required") return "Use HTTPS to set up Peppy in a browser.";
  if (errorCode === "invite_invalid") return copy("enrollment_error_invite_invalid");
  if (errorCode === "vault_owner_required") return copy("enrollment_error_vault_owner_required");
  if (errorCode === "username_taken") return "That username is already in use. Choose another.";
  if (errorCode === "invalid_username") return "Choose a valid username.";
  if (errorCode === "vault_request_completed") return "This vault request was already completed. Contact an owner if you need access.";
  if (errorCode === "request_completed_without_material") return "This vault request was already completed. Start a new request to try again.";
  if (errorCode === "admin-password-length") return copy("admin_password_length");
  if (errorCode === "vault-secret-unavailable") return "This device's vault key phrase is not stored. Open Settings, choose Unlock sync natively in Sync encryption, then retry phone approval.";
  if (errorCode === "owner-status-pending") return "This device is set up, but its status is still being confirmed. Try again.";
  return "Peppy could not complete this step. Your server address was kept.";
};

export type SelfHostedUrlError = "setup_self_hosted_url_invalid" | "setup_self_hosted_url_credentials" | "setup_self_hosted_url_path" | "setup_self_hosted_url_https_required";
export type SelfHostedUrlCheck = { origin: string | null; error: SelfHostedUrlError | null };

const loopbackIpv4Host = /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/;
const isLoopbackHost = (host: string) => host === "localhost" || host === "[::1]" || loopbackIpv4Host.test(host);
const rejectSelfHostedUrl = (error: SelfHostedUrlError): SelfHostedUrlCheck => ({ origin: null, error });

// Mirrors the native origin policy: HTTPS anywhere, plain HTTP only for explicit loopback hosts,
// and origin-only values (no credentials, path, query, or fragment) for every scheme.
export function checkSelfHostedUrl(value: string): SelfHostedUrlCheck {
  if (!value.trim()) return { origin: null, error: null };
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return rejectSelfHostedUrl("setup_self_hosted_url_invalid");
  }
  if (url.protocol !== "https:" && url.protocol !== "http:") return rejectSelfHostedUrl("setup_self_hosted_url_invalid");
  if (url.username || url.password) return rejectSelfHostedUrl("setup_self_hosted_url_credentials");
  if (url.pathname !== "/" || url.search || url.hash || /[?#]/.test(value.trim())) return rejectSelfHostedUrl("setup_self_hosted_url_path");
  if (url.protocol === "http:" && !isLoopbackHost(url.hostname)) return rejectSelfHostedUrl("setup_self_hosted_url_https_required");
  return { origin: url.origin, error: null };
}

export const savedSetupMode = (): Mode => window.localStorage.getItem("peppy.setup.mode") === "self-hosted" ? "self-hosted" : "hosted";

export function Heading({ children }: { children: ReactNode }) {
  return <h2 tabIndex={-1}>{children}</h2>;
}

export function Stage({ stage, setupMode, children }: { stage: Stage; setupMode?: "open" | "protected"; children: ReactNode }) {
  return <div id={`enrollment-${stage}`} className="enrollment-stage" data-stage={stage} data-setup-mode={setupMode}>{children}</div>;
}

/** Whether the website billing controls apply: a store that owns the subscription hides them. */
export const canManageWebsiteBilling = (options: PurchaseOptions | null | undefined, summary: BillingSummaryView): boolean =>
  !!options?.website && summary.provider !== "apple" && summary.provider !== "google_play" && (!options.appStore || summary.provider !== "stripe");

export function PaywallControls({ options, summary, products, state, subscribeLabel, onRefresh }: { options: PurchaseOptions; summary: BillingSummaryView; products: StoreProduct[]; state: "loading" | "ready" | "unavailable"; subscribeLabel?: string; onRefresh(): Promise<unknown> }) {
  const [legalError, setLegalError] = useState("");
  const openLegal = async (url: string, error: string) => {
    setLegalError("");
    try {
      await openExternal(url);
    } catch {
      setLegalError(error);
    }
  };
  if (summary.provider === "stripe" && options.appStore) return <BillingElsewhereNotice variant={options.website ? "website" : "other"} provider="stripe" copy={peppyCopy} onManageWebsite={options.website ? bridge.hosted_open_billing : undefined} />;
  if (summary.provider === "google_play") return <BillingElsewhereNotice variant="google_play" provider="google_play" copy={peppyCopy} onManageGooglePlay={bridge.open_play_subscriptions} />;
  if (summary.provider === "apple" && !options.appStore) return <BillingElsewhereNotice variant="apple" provider="apple" copy={peppyCopy} onManageAppStore={bridge.open_store_subscriptions} />;
  if (!options.appStore) return null;
  return <>
    <StorePlanOptions
      purchaseOptions={options}
      billingProvider={summary.provider}
      products={products}
      state={state}
      copy={peppyCopy}
      subscribeLabel={subscribeLabel}
      onPurchase={bridge.store_purchase}
      onPurchased={onRefresh}
      onRestore={async () => { await bridge.store_restore(); await onRefresh(); }}
      onRetry={() => void onRefresh()}
      onOpenTerms={() => void openLegal(TERMS_OF_USE_URL, peppyCopy.store_terms_open_failed)}
      onOpenPrivacy={() => void openLegal(PRIVACY_POLICY_URL, peppyCopy.store_privacy_open_failed)}
    />
    {legalError && <p id="hosted-paywall-legal-error" role="alert">{legalError}</p>}
  </>;
}

export function DiscardComputerClaimant({ confirming, busy, onConfirming, onDiscard }: { confirming: boolean; busy: boolean; onConfirming(value: boolean): void; onDiscard(): Promise<void> }) {
  const safeButton = useRef<HTMLButtonElement>(null);
  useEffect(() => { if (confirming) safeButton.current?.focus(); }, [confirming]);
  const cancel = () => { if (busy) return; onConfirming(false); requestAnimationFrame(() => document.getElementById("computer-discard-button")?.focus()); };
  if (confirming) return <div id="computer-discard-confirm" role="group" aria-label={copy("computer_discard_confirm_label")} onKeyDown={event => { if (event.key === "Escape") cancel(); }}><p id="computer-discard-confirm-body">{copy("computer_discard_confirm_body")}</p><button id="computer-discard-confirm-button" className="destructive-button" aria-describedby="computer-discard-confirm-body" disabled={busy} onClick={() => void onDiscard()}>{copy("computer_discard_confirm_yes")}</button><button ref={safeButton} id="computer-discard-cancel-button" className="secondary-button" aria-describedby="computer-discard-confirm-body" disabled={busy} onClick={cancel}>{copy("computer_discard_confirm_no")}</button></div>;
  return <button id="computer-discard-button" className="secondary-button" disabled={busy} onClick={() => onConfirming(true)}>{copy("computer_discard_cta")}</button>;
}


export type QrState = "idle" | "generating" | "error";
