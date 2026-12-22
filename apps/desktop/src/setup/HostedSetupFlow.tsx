import { useEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { Info, Modal } from "@peppy/desktop-ui";
import type { BillingSummaryView, HostedAccountView, PurchaseOptions, StoreProduct } from "../bridge/bridge";
import { canManageWebsiteBilling, copy, Heading, PaywallControls, type Route, type SignInProvider } from "./setupHelpers";

export type HostedSessionRecoveryPanelProps = {
  providers: NonNullable<HostedAccountView["providers"]>;
  busy: boolean;
  recoveryPending: boolean;
  recoveryProvider: SignInProvider | null;
  signInError: boolean;
  canClose: boolean;
  onRecover(provider: SignInProvider): void;
  onClose(): void;
};

/** Shown when the hosted session has lapsed and the user must sign in again. */
export function HostedSessionRecoveryPanel({ providers, busy, recoveryPending, recoveryProvider, signInError, canClose, onRecover, onClose }: HostedSessionRecoveryPanelProps) {
  return (
    <section id="hosted-session-recovery-panel">
      <Heading>Sign in again to continue</Heading>
      <p id="hosted_session_recovery_body">{copy("hosted_session_recovery_body")}</p>
      <div id="hosted-session-recovery-options" role="group" aria-label={copy("hosted_sign_in_group_label")}>
        {providers.map(provider => <button key={provider} id={`hosted-session-recovery-${provider}-button`} className="secondary-button provider-button" data-provider={provider} disabled={busy || recoveryPending} aria-busy={recoveryProvider === provider || undefined} onClick={() => void onRecover(provider)}>{provider === "apple" ? copy("hosted_sign_in_apple") : copy("hosted_sign_in_google")}</button>)}
      </div>
      <div id="hosted-session-recovery-actions" className="enrollment-actions">
        {canClose && <button id="hosted-session-recovery-close-button" className="secondary-button" onClick={() => onClose()}>Close</button>}
      </div>
      {signInError && <p id="hosted-session-recovery-error" role="alert">{copy("production_signin_failed")}</p>}
      <p id="hosted-session-recovery-code" className="setup-hint" data-error-code="hosted-session-required">Error code: hosted-session-required</p>
    </section>
  );
}

export type HostedSetupFlowProps = {
  route: Route;
  account: HostedAccountView | null;
  accountError: boolean;
  busy: boolean;
  signingOut: boolean;
  signOutError: boolean;
  signInProvider: SignInProvider | null;
  signInError: boolean;
  purchaseOptions: PurchaseOptions | null;
  billingSummary: BillingSummaryView;
  storeProducts: StoreProduct[];
  storeState: "loading" | "ready" | "unavailable";
  provisionError: string | null;
  passphraseCancelled: boolean;
  choice: RefObject<HTMLButtonElement | null>;
  enrollmentContent: ReactNode;
  onRefreshAccount(): Promise<unknown>;
  onChooseExisting(): void;
  onChooseNew(): void;
  onSignIn(provider: SignInProvider): void;
  onRetrySignIn(): void;
  onBack(): void;
  onSignOut(): void;
  onStartProvisioning(): void;
  onOpenBilling(): void;
};

/** The hosted route panels: account check, chooser, sign-in, enrollment, lapsed, billing, and provisioning. */
export function HostedSetupFlow({ route, account, accountError, busy, signingOut, signOutError, signInProvider, signInError, purchaseOptions, billingSummary, storeProducts, storeState, provisionError, passphraseCancelled, choice, enrollmentContent, onRefreshAccount, onChooseExisting, onChooseNew, onSignIn, onRetrySignIn, onBack, onSignOut, onStartProvisioning, onOpenBilling }: HostedSetupFlowProps) {
  const [phraseInfoOpen, setPhraseInfoOpen] = useState(false);
  const phraseInfoButton = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (route !== "passphrase") setPhraseInfoOpen(false);
  }, [route]);
  const purchaseMode = purchaseOptions?.appStore ? purchaseOptions.website ? "both" : "iap" : undefined;
  return (
    <>
      {route === "checking" && <section id="hosted-account-checking" aria-busy="true"><h2 tabIndex={-1}>{copy("hosted_account_checking")}</h2></section>}
      {route === "chooser" && <div id="hosted-path-chooser">{accountError && <p id="hosted-account-check-error" role="alert">{copy("hosted_account_check_failed")} <button className="secondary-button" onClick={() => void onRefreshAccount()}>{copy("try_again")}</button></p>}<div className="chooser-buttons"><button ref={choice} id="hosted-choice-existing" className="chooser-button" onClick={onChooseExisting}><span className="chooser-button-label">{copy("setup_choice_existing")}</span><span className="chooser-button-hint">{copy("setup_choice_existing_hint")}</span></button><button id="hosted-choice-new" className="chooser-button" onClick={onChooseNew}><span className="chooser-button-label">{copy("setup_choice_new")}</span><span className="chooser-button-hint">{copy("setup_choice_new_hint")}</span></button></div></div>}
      {route === "new" && <section id="hosted-signin-panel" data-section="signin"><h2 tabIndex={-1}>Sign in to your Peppy account</h2><p>{copy("hosted_sign_in_body")} Signing in does not unlock your vault.</p>{account?.available && (account.providers ?? []).length ? <div id="hosted-signin-options" role="group" aria-label={copy("hosted_sign_in_group_label")}>{(account.providers ?? []).map(provider => <button key={provider} id={`hosted-signin-${provider}-button`} className="secondary-button provider-button" data-provider={provider} disabled={busy} aria-busy={signInProvider === provider || undefined} onClick={() => void onSignIn(provider)}>{provider === "apple" ? copy("hosted_sign_in_apple") : copy("hosted_sign_in_google")}</button>)}<p id="hosted-signin-status" role="status">{signInProvider ? copy("hosted_sign_in_waiting") : ""}</p></div> : <p id="hosted-signin-unavailable" role="alert">Sign-in is not available.</p>}{accountError && <p id="hosted-account-check-error" role="alert">{copy("hosted_account_check_failed")} <button className="secondary-button" onClick={() => void onRefreshAccount()}>{copy("try_again")}</button></p>}{signInError && <p id="hosted-signin-error" role="alert">{copy("production_signin_failed")} <button className="secondary-button" onClick={() => onRetrySignIn()}>{copy("try_again")}</button></p>}<button id="setup-back-button" className="secondary-button" onClick={onBack}>{copy("back")}</button></section>}
      {route === "enrollment" && <div id="enrollment-panel">{enrollmentContent}</div>}
      {route === "lapsed" && <section id="hosted-lapsed-card" data-purchase-mode={purchaseMode}><h2 tabIndex={-1}>{copy("hosted_lapsed_headline")}</h2><p>{copy("hosted_lapsed_body")}</p>{purchaseOptions && <PaywallControls options={purchaseOptions} summary={billingSummary} products={storeProducts} state={storeState} subscribeLabel={copy("hosted_lapsed_resubscribe")} onRefresh={onRefreshAccount} />}{canManageWebsiteBilling(purchaseOptions, billingSummary) && <button id="hosted-website-button" className="secondary-button" onClick={() => void onOpenBilling()}>{copy("production_billing_open")}</button>}<button id="hosted-billing-check" className="secondary-button" onClick={() => void onRefreshAccount()}>{copy("production_billing_check")}</button><button id="hosted-lapsed-signout-button" type="button" className="secondary-button" disabled={signingOut} onClick={() => void onSignOut()}>{copy("settings_server_sign_out")}</button>{signOutError && <p id="hosted-signout-error" role="alert">{copy("hosted_account_check_failed")}</p>}</section>}
      {route === "billing" && <section id="hosted-billing-card" data-purchase-mode={purchaseMode}><h2 tabIndex={-1}>{copy("hosted_subscribe_headline")}</h2>{canManageWebsiteBilling(purchaseOptions, billingSummary) && <p>{copy("production_billing_body")}</p>}{purchaseOptions && <PaywallControls options={purchaseOptions} summary={billingSummary} products={storeProducts} state={storeState} onRefresh={onRefreshAccount} />}<div className="enrollment-actions">{canManageWebsiteBilling(purchaseOptions, billingSummary) && <button id="hosted-website-button" className="secondary-button" onClick={() => void onOpenBilling()}>{copy("production_billing_open")}</button>}<button id="hosted-billing-check" className="secondary-button" onClick={() => void onRefreshAccount()}>{copy("production_billing_check")}</button></div></section>}
      {route === "provisioning" && <section id="hosted-provisioning-card"><h2 tabIndex={-1}>{copy("provisioning_headline")}</h2><div role="progressbar" aria-label={copy("provisioning_headline")} /><p>{copy("setup_provisioning_body")}</p>{provisionError !== null && <p id="hosted-provision-error" role="alert">{copy("production_provision_retry")}</p>}{provisionError !== null && <p id="hosted-provision-error-code" className="setup-hint" data-error-code={provisionError}>Error code: {provisionError}</p>}{provisionError !== null && <button id="hosted-provision-retry-button" className="secondary-button" disabled={busy} onClick={() => onStartProvisioning()}>{copy("production_provision_resume")}</button>}</section>}
      {route === "passphrase" && <section id="hosted-passphrase-card">
        <h2 id="hosted-passphrase-heading" tabIndex={-1} aria-label={copy("hosted_create_vault_headline")}>{copy("hosted_create_vault_headline")} <button ref={phraseInfoButton} id="hosted-passphrase-info" type="button" className="info-button" aria-haspopup="dialog" aria-label={copy("hosted_phrase_info_label")} onClick={() => setPhraseInfoOpen(true)}><Info size={16} aria-hidden /></button></h2>
        <p id="hosted-passphrase-body">{copy("hosted_phrase_body")}</p>
        <p id="hosted-passphrase-warning" className="setup-hint">{copy("hosted_phrase_warning")}</p>
        <button id="passphrase-native-cta-button" className="primary-button" disabled={busy} onClick={() => onStartProvisioning()}>{copy(provisionError !== null ? "try_again" : passphraseCancelled ? "hosted_phrase_show_again" : "hosted_phrase_show")}</button>
        <p id="hosted-passphrase-status" role="status">{passphraseCancelled ? copy("hosted_phrase_cancelled") : ""}</p>
        {provisionError !== null && <p id="hosted-passphrase-error" role="alert">{copy(provisionError === "secure-store-unavailable" ? "hosted_phrase_storage_error" : provisionError === "native-dialog" || provisionError === "platform-gate" ? "hosted_phrase_dialog_error" : "hosted_create_vault_error")}</p>}
        {provisionError !== null && <p id="hosted-passphrase-error-code" className="setup-hint" data-error-code={provisionError}>Error code: {provisionError}</p>}
        {phraseInfoOpen && <Modal id="hosted-passphrase-info-modal" title={copy("owner_computer_phrase_title")} opener={phraseInfoButton} onDismiss={() => setPhraseInfoOpen(false)} actions={<button id="hosted-passphrase-info-close" className="secondary-button" onClick={() => setPhraseInfoOpen(false)}>{copy("message_send_history_close")}</button>}><p id="hosted-passphrase-info-body">{copy("hosted_phrase_info_body")}</p></Modal>}
      </section>}
    </>
  );
}
