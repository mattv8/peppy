import { useEffect, useRef, useState, type ReactNode } from "react";
import QRCode from "qrcode";
import { BusyIndicator } from "@peppy/desktop-ui";
import { bridge, discardComputerClaimant as discardNativeComputerClaimant, type BillingSummaryView, type ComputerClaimantView, type EnrollmentView, type HostedAccountView, type PurchaseOptions, type StoreProduct } from "../bridge/bridge";
import type { PeppyCopyKey } from "../generated/peppyCopy";
import { errorCode } from "../bridge/bridgeErrors";
import { checkSelfHostedUrl, COMPUTER_TRANSIENT_ERRORS, computerDiscardFailureMessage, computerFailureMessage, copy, diagnosticErrorCode, enrollmentErrorMessage, invitePollBackoffMs, maxOwnerStatusRetries, ownerReconcileRetryMs, pollIntervalMs, pollingStages, qrOptions, reconciliationStages, thrownErrorCode, type EnrollmentOperation, type HostedPath, type InvitationAttempt, type Method, type Mode, type PendingOperation, type Route, type SignInProvider, type Stage } from "./setupHelpers";
import { ConnectComputerFlow } from "./ConnectComputerFlow";
import { ConnectPhoneFlow, isPhoneStage } from "./ConnectPhoneFlow";
import { CommunitySetupShell, EnrollmentStageFlow } from "./CommunitySetupFlow";
import { HostedSessionRecoveryPanel, HostedSetupFlow } from "./HostedSetupFlow";
import "./setup-landing.css";

export { savedSetupMode } from "./setupHelpers";

export function SetupLanding({ mode, onMode, enrolledWithoutPhone, enrollmentEstablished = false, addingPhone = false, connectionPending = false, onExit, onDeferPhone, onJoined, onInitialEnrollmentStart, fixedOrigin, accountUrl, newIdentity = false, hostKind = "native", reenrol = false }: {
  mode: Mode;
  onMode(mode: Mode): void;
  enrolledWithoutPhone: boolean;
  addingPhone?: boolean;
  connectionPending?: boolean;
  onExit?(): void;
  enrollmentEstablished?: boolean;
  onDeferPhone?(): void | Promise<void>;
  onJoined(): void | Promise<void>;
  onInitialEnrollmentStart?(): void;
  fixedOrigin?: string;
  accountUrl?: string;
  /** Host-provided local identity state; a locked saved identity must not start a claimant flow. */
  newIdentity?: boolean;
  hostKind?: "native" | "browser";
  reenrol?: boolean;
}) {
  const [account, setAccount] = useState<HostedAccountView | null>(null);
  const [accountLoading, setAccountLoading] = useState(!fixedOrigin && mode === "hosted" && !enrolledWithoutPhone);
  const [accountError, setAccountError] = useState(false);
  const [signOutError, setSignOutError] = useState(false);
  const [signingOut, setSigningOut] = useState(false);
  const [signInError, setSignInError] = useState(false);
  const [signInProvider, setSignInProvider] = useState<SignInProvider | null>(null);
  const [purchaseOptions, setPurchaseOptions] = useState<PurchaseOptions | null>(null);
  const [billingSummary, setBillingSummary] = useState<BillingSummaryView>({ provider: "none", manageableIn: "none", planActive: false, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false });
  const [storeProducts, setStoreProducts] = useState<StoreProduct[]>([]);
  const [storeState, setStoreState] = useState<"loading" | "ready" | "unavailable">("loading");
  const [recoveryPending, setRecoveryPending] = useState(false);
  const [recoveryProvider, setRecoveryProvider] = useState<SignInProvider | null>(null);
  const [hostedPath, setHostedPath] = useState<HostedPath>("chooser");
  const [view, setView] = useState<EnrollmentView | null>(null);
  const [computerClaimant, setComputerClaimant] = useState<ComputerClaimantView | null>(null);
  const [computerClaimantError, setComputerClaimantError] = useState<string | null>(null);
  const [computerClaimantErrorCode, setComputerClaimantErrorCode] = useState<string | null>(null);
  const [computerPollError, setComputerPollError] = useState(false);
  const [finishAttempted, setFinishAttempted] = useState(false);
  const [computerDiscardConfirming, setComputerDiscardConfirming] = useState(false);
  const [computerClaimantCanDiscard, setComputerClaimantCanDiscard] = useState(false);
  const [continueInBrowser, setContinueInBrowser] = useState(false);
  const [narrowBrowser, setNarrowBrowser] = useState(() => typeof window !== "undefined" && window.matchMedia?.("(max-width: 640px)")?.matches === true);
  const [qr, setQr] = useState("");
  const [method, setMethod] = useState<Method>("transfer");
  const [qrRetry, setQrRetry] = useState(0);
  const [verified, setVerified] = useState(false);
  const [busy, setBusy] = useState(false);
  const [pendingOperation, setPendingOperation] = useState<PendingOperation | null>(null);
  const [invitationAttempt, setInvitationAttempt] = useState<InvitationAttempt>("idle");
  const [qrState, setQrState] = useState<"idle" | "generating" | "error">("idle");
  const [sharedSecretError, setSharedSecretError] = useState<string | null>(null);
  const [startOverConfirming, setStartOverConfirming] = useState(false);
  const [startOverAttempted, setStartOverAttempted] = useState(false);
  const [provisionError, setProvisionError] = useState<string | null>(null);
  const [passphraseCancelled, setPassphraseCancelled] = useState(false);
  const [hostedOperation, setHostedOperation] = useState<PeppyCopyKey | null>(null);
  const [ownerStatusChecking, setOwnerStatusChecking] = useState(false);
  const [selfHostedUrl, setSelfHostedUrl] = useState(fixedOrigin ?? "");
  const [connectedOrigin, setConnectedOrigin] = useState<string | null>(fixedOrigin ?? null);
  const [selfHostedUrlBlurred, setSelfHostedUrlBlurred] = useState(false);
  const [signinPath, setSigninPath] = useState<"chooser" | "password" | "invite">("chooser");
  const [username, setUsername] = useState("admin");
  const [vaultOwner, setVaultOwner] = useState("");
  const [inviteLink, setInviteLink] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [vaultUsername, setVaultUsername] = useState("");
  const [inviteError, setInviteError] = useState<string | null>(null);
  const [pageVisible, setPageVisible] = useState(() => document.visibilityState === "visible");
  const bodyRef = useRef<HTMLDivElement>(null);
  const choice = useRef<HTMLButtonElement>(null);
  const modeSelect = useRef<HTMLSelectElement>(null);
  const verifyCheckbox = useRef<HTMLInputElement>(null);
  const createOwnerButton = useRef<HTMLButtonElement>(null);
  const startOverButton = useRef<HTMLButtonElement>(null);
  const startOverConfirmButton = useRef<HTMLButtonElement>(null);
  const inviteLinkInput = useRef<HTMLInputElement>(null);
  const joined = useRef(false);
  const computerJoined = useRef(false);
  const computerEpoch = useRef(0);
  const computerMutationInFlight = useRef(false);
  const computerFailureFocus = useRef<string | null>(null);
  const computerFinishFailures = useRef(0);
  const provisioning = useRef(false);
  const discoverStarted = useRef(false);
  const fixedStarted = useRef(false);
  const enrollEpoch = useRef(0);
  const statusRequestEpoch = useRef(0);
  const foregroundStatusRequest = useRef<number | null>(null);
  const ownerStatusRetryTimer = useRef<number | null>(null);
  const ownerStatusRetryAttempts = useRef(0);
  const mutationInFlight = useRef(false);
  const rotatedInvitation = useRef<string | null>(null);
  const lastRotationOutcome = useRef<Stage | null>(null);
  const invitePollEpoch = useRef(0);
  const accountFetchEpoch = useRef(0);
  const signInEpoch = useRef(0);
  const recoveryEpoch = useRef(0);
  const recoveryInFlight = useRef(false);
  const provisionEpoch = useRef(0);
  const enrollmentActive = useRef(false);
  const mounted = useRef(true);
  const operationId = useRef(0);
  const invitationAttemptRef = useRef<InvitationAttempt>("idle");
  const qrRequestId = useRef(0);
  const stageRef = useRef<Stage | null>(null);
  const retryRef = useRef<() => void>(() => undefined);
  const previousMode = useRef(mode);
  const previousRoute = useRef<Route | null>(null);
  const latestRoutingState = useRef({ enrolledWithoutPhone, addingPhone });
  latestRoutingState.current = { enrolledWithoutPhone, addingPhone };
  const connectHeading = copy(hostKind === "browser" ? "computer_connect_heading_browser" : "computer_connect_heading_computer");

  useEffect(() => {
    const query = hostKind === "browser" ? window.matchMedia?.("(max-width: 640px)") : undefined;
    if (!query) return;
    const update = () => setNarrowBrowser(query.matches);
    query.addEventListener("change", update);
    return () => query.removeEventListener("change", update);
  }, [hostKind]);

  const community = Boolean(fixedOrigin) || mode === "self-hosted" || enrolledWithoutPhone || addingPhone;
  const hostedBrowser = Boolean(fixedOrigin && accountUrl);

  const setInvitationState = (next: InvitationAttempt) => {
    invitationAttemptRef.current = next;
    setInvitationAttempt(next);
  };
  const beginPending = (label: PeppyCopyKey) => {
    const id = ++operationId.current;
    setPendingOperation({ id, label });
    setBusy(true);
    return id;
  };
  const endPending = (id: number) => {
    if (!mounted.current || operationId.current !== id) return;
    setPendingOperation(null);
    setBusy(false);
  };

  const apply = (next: EnrollmentView) => {
    if (!mounted.current) return;
    if (stageRef.current === "phone_approved" && (next.stage === "waiting_phone" || next.stage === "verify_phone" || next.stage === "expired")) return;
    enrollmentActive.current = next.stage === "waiting_phone";
    if (next.stage !== stageRef.current) setVerified(false);
    stageRef.current = next.stage;
    setView(next);
  };
  const clearOwnerStatusRetry = () => {
    if (ownerStatusRetryTimer.current !== null) window.clearTimeout(ownerStatusRetryTimer.current);
    ownerStatusRetryTimer.current = null;
    ownerStatusRetryAttempts.current = 0;
  };
  const failedView = (): EnrollmentView => ({ mode: mode === "hosted" ? "hosted" : "community", stage: "error", origin: connectedOrigin ?? undefined, errorCode: "unavailable" });
  const runEnrollment = async ({ action, retry, label, startOver = false, reconcileCreateOwner = false }: EnrollmentOperation): Promise<EnrollmentView | null> => {
    const epoch = ++enrollEpoch.current;
    let result: EnrollmentView | null = null;
    retryRef.current = retry;
    setStartOverAttempted(startOver);
    const pendingId = beginPending(label);
    mutationInFlight.current = true;
    try {
      const next = await action(() => mounted.current && epoch === enrollEpoch.current);
      if (epoch !== enrollEpoch.current) return null;
      result = next;
      apply(next);
      return next;
    } catch (error) {
      if (epoch === enrollEpoch.current) apply({ ...failedView(), errorCode: thrownErrorCode(error) });
      return null;
    } finally {
      if (epoch === enrollEpoch.current) {
        mutationInFlight.current = false;
        if (pendingId !== null) endPending(pendingId);
        const routing = latestRoutingState.current;
        if ((reconcileCreateOwner || routing.enrolledWithoutPhone || routing.addingPhone) && result && reconciliationStages.has(result.stage)) void refreshStatus(true);
      }
    }
  };
  const cancelActive = () => {
    if (!enrollmentActive.current) return;
    enrollmentActive.current = false;
    void bridge.enrollment_cancel().catch(() => undefined);
  };
  const resetEnrollment = () => {
    enrollEpoch.current += 1;
    foregroundStatusRequest.current = null;
    mutationInFlight.current = false;
    clearOwnerStatusRetry();
    invitePollEpoch.current += 1;
    operationId.current += 1;
    cancelActive();
    enrollmentActive.current = false;
    stageRef.current = null;
    setView(null);
    setQr("");
    setVerified(false);
    setBusy(false);
    setPendingOperation(null);
    setInvitationState("idle");
    computerEpoch.current += 1;
    computerMutationInFlight.current = false;
    setComputerClaimant(null);
    setComputerClaimantError(null);
    setComputerClaimantErrorCode(null);
    setComputerPollError(false);
    setFinishAttempted(false);
    setComputerDiscardConfirming(false);
    setComputerClaimantCanDiscard(false);
    computerFinishFailures.current = 0;
    void bridge.enrollment_cancel_computer().catch(() => undefined);
  };
  const refreshAccount = async (initial = account === null) => {
    const epoch = ++accountFetchEpoch.current;
    setAccountError(false);
    if (initial) { setAccountLoading(true); setHostedOperation("production_pairing_checking"); }
    try {
      const next = await bridge.hosted_account();
      if (epoch === accountFetchEpoch.current) {
        setAccount(next);
        const options = await bridge.purchase_options();
        if (epoch !== accountFetchEpoch.current) return next;
        setPurchaseOptions(options);
        try { setBillingSummary(await bridge.billing_summary()); } catch { setBillingSummary({ provider: "none", manageableIn: "none", planActive: false, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false }); }
        if (options.appStore) {
          try { const products = await bridge.store_products(); setStoreProducts(products); setStoreState(products.length ? "ready" : "unavailable"); }
          catch { setStoreState("unavailable"); }
        } else setStoreState("ready");
      }
      return next;
    } catch {
      if (epoch === accountFetchEpoch.current) {
        if (initial) setAccount(null);
        setAccountError(true);
      }
      return null;
    } finally {
      if (epoch === accountFetchEpoch.current) {
        if (initial) { setAccountLoading(false); setHostedOperation(null); }
      }
    }
  };
  const signOut = async () => {
    setSignOutError(false);
    setSigningOut(true);
    try {
      await bridge.hosted_sign_out();
      await refreshAccount();
    } catch {
      setSignOutError(true);
    } finally {
      setSigningOut(false);
    }
  };

  const restoreComputerClaimant = (next: EnrollmentView) => {
    if (hostKind === "native" && next.computerClaimant) {
      computerEpoch.current += 1;
      setComputerClaimant(next.computerClaimant);
      const retained = ["computer_approved", "computer_finishing"].includes(next.computerClaimant.stage);
      setFinishAttempted(retained);
      setComputerClaimantCanDiscard(retained);
      if (next.computerClaimant.errorCode && next.computerClaimant.errorCode !== "computer_transient") {
        const errorCode = diagnosticErrorCode(next.computerClaimant.errorCode);
        setComputerClaimantErrorCode(errorCode);
        setComputerClaimantError(computerFailureMessage(errorCode, next.computerClaimant.stage === "computer_finishing"));
      }
    }
    return next;
  };
  const discover = (origin?: string) => runEnrollment({ action: async isCurrent => {
    const next = await bridge.enrollment_discover(origin);
    return isCurrent() ? restoreComputerClaimant(next) : next;
  }, retry: () => discover(origin), label: "production_pairing_connecting" });
  const discoverHosted = () => runEnrollment({
    action: async isCurrent => {
      const origin = await bridge.hosted_origin_url();
      if (!isCurrent()) return failedView();
      const next = await bridge.enrollment_discover(origin);
      return isCurrent() ? restoreComputerClaimant(next) : next;
    },
    retry: discoverHosted,
    label: "production_pairing_connecting",
  });
  const createOwner = () => {
    onInitialEnrollmentStart?.();
    return runEnrollment({ action: () => bridge.enrollment_create_owner({ username }), retry: createOwner, label: "production_pairing_connecting", reconcileCreateOwner: true });
  };
  const startOver = () => runEnrollment({
    action: async () => {
      const next = await bridge.enrollment_start_over();
      setStartOverConfirming(false);
      return next;
    }, retry: () => discover(view?.origin ?? connectedOrigin ?? undefined), label: "production_pairing_connecting", startOver: true,
  });
  const signInEnrollment = () => {
    onInitialEnrollmentStart?.();
    return runEnrollment({ action: () => bridge.enrollment_sign_in({ username }), retry: signInEnrollment, label: "production_pairing_connecting" });
  };
  const connectSharedSecret = () => {
    onInitialEnrollmentStart?.();
    return runEnrollment({ action: () => bridge.enrollment_connect_shared_secret(vaultOwner ? { vaultOwner } : undefined), retry: connectSharedSecret, label: "production_pairing_connecting" });
  };
  const applyComputerClaimant = (next: ComputerClaimantView, epoch = computerEpoch.current, fromPoll = false) => {
    if (!mounted.current || epoch !== computerEpoch.current) return;
    setComputerPollError(false);
    setComputerClaimant(current => {
      if (epoch !== computerEpoch.current || current?.stage === "computer_connected") return current;
      if (current === null) return next;
      return fromPoll && (current.stage === "computer_approved" || current.stage === "computer_finishing") && ["computer_waiting", "computer_expired"].includes(next.stage) ? current : next;
    });
  };
  const beginComputerClaimant = async () => {
    const epoch = ++computerEpoch.current;
    setComputerClaimantError(null);
    setComputerClaimantErrorCode(null);
    setFinishAttempted(false);
    setComputerDiscardConfirming(false);
    setComputerClaimantCanDiscard(false);
    computerFinishFailures.current = 0;
    const pendingId = beginPending("production_pairing_preparing");
    try {
      const next = await bridge.enrollment_connect_computer();
      applyComputerClaimant(next, epoch);
    } catch (error) {
      if (!mounted.current || epoch !== computerEpoch.current) return;
      const errorCode = thrownErrorCode(error);
      setComputerClaimantErrorCode(errorCode);
      setComputerClaimantError(errorCode === "identity-preserved" ? copy("computer_error_identity_preserved") : enrollmentErrorMessage(errorCode));
    } finally {
      endPending(pendingId);
    }
  };
  const finishComputerClaimant = async () => {
    if (computerMutationInFlight.current) return;
    computerMutationInFlight.current = true;
    const epoch = ++computerEpoch.current;
    setComputerDiscardConfirming(false);
    setFinishAttempted(true);
    setComputerClaimantError(null);
    setComputerClaimantErrorCode(null);
    const showFailure = (errorCode: string, failureStage = computerClaimant?.stage) => {
      computerFinishFailures.current += 1;
      setComputerClaimantErrorCode(errorCode);
      setComputerClaimantError(computerFailureMessage(errorCode, failureStage === "computer_finishing"));
      setComputerClaimantCanDiscard(computerFinishFailures.current >= 2 || !COMPUTER_TRANSIENT_ERRORS.includes(errorCode));
      computerFailureFocus.current = failureStage === "computer_finishing" ? "computer-finishing-retry-button" : "computer-finish-button";
    };
    const pendingId = beginPending("production_pairing_finishing");
    try {
      const next = await bridge.enrollment_confirm_computer();
      applyComputerClaimant(next, epoch);
      if (mounted.current && epoch === computerEpoch.current && next.errorCode && ["computer_approved", "computer_finishing"].includes(next.stage)) showFailure(diagnosticErrorCode(next.errorCode), next.stage);
    } catch (error) {
      if (mounted.current && epoch === computerEpoch.current) showFailure(thrownErrorCode(error));
    } finally {
      if (epoch === computerEpoch.current) computerMutationInFlight.current = false;
      endPending(pendingId);
    }
  };
  const reopenComputerClaimant = () => window.location.reload();
  const retryConnectedComputer = () => {
    setComputerClaimantError(null);
    void Promise.resolve(onJoined()).catch(() => setComputerClaimantError(copy("computer_connected_open_error")));
  };
  const cancelComputerClaimant = async () => {
    if (computerClaimant?.stage !== "computer_waiting") return;
    const epoch = ++computerEpoch.current;
    const pendingId = beginPending("production_pairing_cancelling");
    try {
      await bridge.enrollment_cancel_computer();
      if (epoch === computerEpoch.current) setComputerClaimant(null);
      return true;
    } catch (error) {
      setComputerClaimantError(enrollmentErrorMessage(thrownErrorCode(error)));
    } finally {
      endPending(pendingId);
    }
    return false;
  };
  const useComputerPhraseInstead = async () => {
    computerEpoch.current += 1;
    setComputerClaimant(null);
    setComputerClaimantError(null);
    setFinishAttempted(false);
    try {
      await bridge.enrollment_cancel_computer();
    } catch (error) {
      const errorCode = thrownErrorCode(error);
      setComputerClaimantErrorCode(errorCode);
      setComputerClaimantError(enrollmentErrorMessage(errorCode));
      return;
    }
    void connectSharedSecret();
  };
  const discardComputerClaimant = async () => {
    if (computerMutationInFlight.current) return;
    computerMutationInFlight.current = true;
    const epoch = ++computerEpoch.current;
    const pendingId = beginPending("computer_discard_pending");
    try {
      await discardNativeComputerClaimant();
      if (!mounted.current || epoch !== computerEpoch.current) return;
      setComputerClaimant(null);
      setComputerClaimantError(null);
      setComputerClaimantErrorCode(null);
      setFinishAttempted(false);
      setComputerDiscardConfirming(false);
      setComputerClaimantCanDiscard(false);
      computerFinishFailures.current = 0;
    } catch (error) {
      if (!mounted.current || epoch !== computerEpoch.current) return;
      const errorCode = thrownErrorCode(error);
      setComputerClaimantErrorCode(errorCode);
      setComputerClaimantError(computerDiscardFailureMessage(errorCode));
      setComputerDiscardConfirming(false);
      computerFailureFocus.current = "computer-discard-button";
    } finally {
      if (epoch === computerEpoch.current) computerMutationInFlight.current = false;
      endPending(pendingId);
    }
  };
  const retryComputerStatus = async () => {
    const epoch = computerEpoch.current;
    setComputerPollError(false);
    try {
      applyComputerClaimant(await bridge.enrollment_computer_status(), epoch, true);
    } catch {
      if (mounted.current && epoch === computerEpoch.current) setComputerPollError(true);
    }
  };
  const beginVaultRequest = () => {
    onInitialEnrollmentStart?.();
    return runEnrollment({ action: async () => {
      setInviteError(null);
      try { return await bridge.enrollment_begin_vault_request({ inviteLink, displayName }); }
      catch (error) {
        if (errorCode(error) === "invite_invalid") {
          setInviteError(copy("enrollment_error_invite_invalid"));
          return { mode: "community", stage: "invite_request" };
        }
        throw error;
      }
    }, retry: beginVaultRequest, label: "production_pairing_connecting" });
  };
  const createVault = () => {
    onInitialEnrollmentStart?.();
    return runEnrollment({ action: () => bridge.enrollment_create_vault({ username: vaultUsername }), retry: createVault, label: "production_pairing_connecting" });
  };
  const addPhone = (next: Method, automatic = false) => {
    if (invitationAttemptRef.current === "stopped" && automatic) return;
    setMethod(next);
    setInvitationState("starting");
    void runEnrollment({ action: () => bridge.enrollment_add_phone(next), retry: () => addPhone(next), label: "production_pairing_preparing" }).then(result => {
      if (!result || invitationAttemptRef.current === "stopped") return;
      setInvitationState(result.stage === "waiting_phone" ? "active" : "stopped");
    });
  };
  const rotatePhone = (next: Method, automatic = false) => {
    setMethod(next);
    return runEnrollment({ action: async () => {
      const outcome = await bridge.enrollment_rotate_phone(next);
      if (automatic) lastRotationOutcome.current = outcome.stage;
      return outcome;
    }, retry: () => { void rotatePhone(next, automatic); }, label: "production_pairing_refreshing" });
  };
  const deferPhone = () => {
    setInvitationState("stopped");
    void runEnrollment({
      action: async isCurrent => {
        const next = await bridge.enrollment_cancel_phone();
        // A phone that already claimed the code keeps the verification step open.
        if (!isCurrent() || next.stage === "verify_phone" || next.stage === "phone_approved") return next;
        await onDeferPhone?.();
        return next;
      },
      retry: deferPhone,
      label: "production_pairing_cancelling",
    });
  };
  const useSharedSecretPhone = () => {
    setSharedSecretError(null);
    setMethod("shared_secret");
    void runEnrollment({
      action: async isCurrent => {
        if (!isCurrent()) return view ?? failedView();
        const next = await bridge.enrollment_rotate_phone("shared_secret");
        if (!isCurrent() || next.stage !== "waiting_phone" || typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) return next;
        try {
          await bridge.reveal_vault_secret();
        } catch (error) {
          if (isCurrent()) setSharedSecretError(enrollmentErrorMessage(thrownErrorCode(error)));
        }
        return next;
      },
      retry: useSharedSecretPhone,
      label: "production_pairing_revealing",
    });
  };
  const approve = () => {
    if (!verified) return;
    void runEnrollment({ action: () => bridge.enrollment_approve(), retry: approve, label: "production_pairing_approving" });
  };
  const retryStatus = () => {
    clearOwnerStatusRetry();
    void refreshStatus(true);
  };
  const refreshStatus = async (foreground = false) => {
    if (foregroundStatusRequest.current !== null) return;
    if (mutationInFlight.current) return;
    const statusRequest = ++statusRequestEpoch.current;
    const epoch = enrollEpoch.current;
    const pendingId = foreground ? beginPending("production_pairing_checking") : null;
    if (foreground) {
      foregroundStatusRequest.current = statusRequest;
    }
    try {
      const next = await bridge.enrollment_status();
      if (statusRequest !== statusRequestEpoch.current || epoch !== enrollEpoch.current || mutationInFlight.current) return;
      const routing = latestRoutingState.current;
      if (routing.enrolledWithoutPhone && !routing.addingPhone && (next.stage === "setup" || next.stage === "signin")) {
        if (stageRef.current === "setup" || stageRef.current === "signin") {
          stageRef.current = null;
          setView(null);
        }
        setOwnerStatusChecking(true);
        ownerStatusRetryAttempts.current += 1;
        if (ownerStatusRetryAttempts.current >= maxOwnerStatusRetries) {
          setOwnerStatusChecking(false);
          retryRef.current = retryStatus;
          apply({ ...failedView(), errorCode: "owner-status-pending" });
          return;
        }
        if (ownerStatusRetryTimer.current !== null) window.clearTimeout(ownerStatusRetryTimer.current);
        ownerStatusRetryTimer.current = window.setTimeout(() => {
          ownerStatusRetryTimer.current = null;
          void refreshStatus();
        }, ownerReconcileRetryMs);
        return;
      }
      clearOwnerStatusRetry();
      setOwnerStatusChecking(false);
      if ((recoveryActive || routing.enrolledWithoutPhone || routing.addingPhone) && next.stage === "server") {
        void (recoveryActive ? discoverHosted() : discover());
        return;
      }
      if (next.stage === "error") retryRef.current = retryStatus;
      apply(next);
    } catch (error) {
      if (statusRequest !== statusRequestEpoch.current || epoch !== enrollEpoch.current || mutationInFlight.current) return;
      ownerStatusRetryAttempts.current = 0;
      setOwnerStatusChecking(false);
      retryRef.current = retryStatus;
      apply({ ...failedView(), errorCode: thrownErrorCode(error) });
    } finally {
      if (foreground && foregroundStatusRequest.current === statusRequest) {
        foregroundStatusRequest.current = null;
        if (pendingId !== null && statusRequest === statusRequestEpoch.current && epoch === enrollEpoch.current) endPending(pendingId);
      }
    }
  };
  const cancelPairing = () => {
    invitePollEpoch.current += 1;
    setInvitationState("stopped");
    if (addingPhone) {
      const cancelEpoch = ++enrollEpoch.current;
      foregroundStatusRequest.current = null;
      mutationInFlight.current = false;
      enrollmentActive.current = false;
      const pendingId = beginPending("production_pairing_cancelling");
      void bridge.enrollment_cancel().catch(() => undefined).finally(() => {
        endPending(pendingId);
        if (mounted.current && enrollEpoch.current === cancelEpoch) onExit?.();
      });
      return;
    }
    void runEnrollment({ action: async () => {
      await bridge.enrollment_cancel();
      enrollmentActive.current = false;
      return bridge.enrollment_status();
    }, retry: cancelPairing, label: "production_pairing_cancelling" });
  };
  const changeServer = () => {
    enrollEpoch.current += 1;
    operationId.current += 1;
    foregroundStatusRequest.current = null;
    mutationInFlight.current = false;
    clearOwnerStatusRetry();
    cancelActive();
    setBusy(false);
    setPendingOperation(null);
    apply({ mode: "community", stage: "server", origin: connectedOrigin ?? undefined });
  };
  const backToChooser = () => {
    signInEpoch.current += 1;
    setSignInError(false);
    resetEnrollment();
    setHostedPath("chooser");
  };

  const signIn = async (provider: SignInProvider): Promise<HostedAccountView | null> => {
    recordModeChoice("hosted");
    const epoch = ++signInEpoch.current;
    setSignInError(false);
    setSignInProvider(provider);
    setHostedOperation("production_pairing_connecting");
    setBusy(true);
    try {
      const next = await bridge.hosted_sign_in(provider);
      if (epoch === signInEpoch.current) {
        if (next.signedIn) {
          accountFetchEpoch.current += 1;
          setAccount(next);
          return next;
        }
        setSignInError(true);
      }
    } catch (error) {
      if (epoch === signInEpoch.current && errorCode(error) !== "cancelled") setSignInError(true);
    } finally {
      if (epoch === signInEpoch.current) {
        setBusy(false);
        setSignInProvider(null);
        setHostedOperation(null);
      }
    }
    return null;
  };

  const invalidateAccountFlows = () => {
    accountFetchEpoch.current += 1;
    signInEpoch.current += 1;
    recoveryEpoch.current += 1;
    recoveryInFlight.current = false;
    provisionEpoch.current += 1;
    provisioning.current = false;
  };

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    invalidateAccountFlows();
    enrollEpoch.current += 1;
    foregroundStatusRequest.current = null;
    mutationInFlight.current = false;
    clearOwnerStatusRetry();
    cancelActive();
    };
  }, []);
  useEffect(() => {
    if (fixedOrigin || previousMode.current === mode) return;
    previousMode.current = mode;
    invalidateAccountFlows();
    resetEnrollment();
    setHostedPath("chooser");
    setAccount(null);
    setAccountError(false);
    setSignInError(false);
    setAccountLoading(mode === "hosted");
    setConnectedOrigin(null);
    setSelfHostedUrlBlurred(false);
  }, [fixedOrigin, mode]);
  useEffect(() => {
    if (fixedOrigin || mode !== "hosted" || enrolledWithoutPhone) return;
    void refreshAccount();
    return () => {
      accountFetchEpoch.current += 1;
    };
  }, [fixedOrigin, mode, enrolledWithoutPhone]);
  useEffect(() => {
    if (!reenrol || computerClaimant || computerClaimantError) return;
    void beginComputerClaimant();
  }, [reenrol]);
  useEffect(() => {
    if (!fixedOrigin || fixedStarted.current) return;
    fixedStarted.current = true;
    void discover(fixedOrigin);
  }, [fixedOrigin]);
  useEffect(() => {
    if (!enrolledWithoutPhone && !addingPhone) return;
    setOwnerStatusChecking(true);
    void refreshStatus(true);
  }, [addingPhone, enrolledWithoutPhone, enrollmentEstablished]);

  const route: Route = addingPhone ? "enrollment" : accountLoading && account === null ? "checking"
    : account?.signedIn
      ? account.hasVault && account.resumable ? "provisioning"
        : account.classification === "lapsed" ? "lapsed"
          : account.hasVault ? "enrollment"
            : account.access !== "read_write" ? "billing"
              : account.resumable || account.classification === "provisioning" ? "provisioning"
                : "passphrase"
      : hostedPath === "existing" ? "enrollment" : hostedPath === "new" ? "new" : "chooser";
  const recoveryActive = !fixedOrigin && mode === "hosted"
    && (view?.errorCode === "hosted-session-required" || provisionError === "hosted-session-required");

  useEffect(() => {
    if (recoveryActive && account === null) void refreshAccount(false);
  }, [account, recoveryActive]);

  useEffect(() => {
    if (addingPhone || community || route !== "enrollment" || discoverStarted.current) return;
    discoverStarted.current = true;
    void discoverHosted();
  }, [addingPhone, community, route]);
  useEffect(() => {
    if (route !== "enrollment") discoverStarted.current = false;
  }, [route]);
  useEffect(() => {
    if (route !== "passphrase") setPassphraseCancelled(false);
  }, [route]);
  useEffect(() => {
    const leftEnrollment = previousRoute.current === "enrollment" && route !== "enrollment";
    previousRoute.current = route;
    if (leftEnrollment) resetEnrollment();
  }, [route]);
  useEffect(() => {
    if (recoveryActive || route !== "provisioning" || provisioning.current) return;
    provision();
  }, [recoveryActive, route]);
  useEffect(() => {
    if (route !== "billing" && route !== "lapsed") return;
    const onFocus = () => void refreshAccount();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [route]);

  const stage = view?.stage ?? null;
  const invitationCanStart = invitationAttempt === "idle" || invitationAttempt === "stopped";
  const automaticPhoneInvitationPending = stage === "ready" && Boolean(view?.owner)
    && (addingPhone || view?.hasGateway === false)
    && invitationAttempt === "idle";
  useEffect(() => {
    if (stage !== "ready" || !view?.owner || (!addingPhone && view.hasGateway !== false) || invitationAttemptRef.current !== "idle" || mutationInFlight.current) return;
    addPhone("transfer", true);
  }, [stage, view?.owner, view?.hasGateway]);
  useEffect(() => {
    if (stage !== "ready" || !view?.owner || addingPhone || view.hasGateway !== undefined) return;
    let active = true;
    let timer: number | undefined;
    const pollGatewayStatus = async () => {
      await refreshStatus();
      if (active) timer = window.setTimeout(() => void pollGatewayStatus(), pollIntervalMs);
    };
    timer = window.setTimeout(() => void pollGatewayStatus(), pollIntervalMs);
    return () => {
      active = false;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [addingPhone, stage, view?.hasGateway, view?.owner]);
  useEffect(() => {
    if (stage !== "locked") setVaultOwner("");
    if (stage !== "signin") setSigninPath("chooser");
  }, [stage]);
  useEffect(() => {
    if (!startOverConfirming) return;
    startOverConfirmButton.current?.focus();
  }, [startOverConfirming]);
  useEffect(() => {
    if (stage !== "setup" || !view?.ownerResumePending) setStartOverConfirming(false);
    if (stage === "setup" && !view?.ownerResumePending && startOverAttempted) {
      requestAnimationFrame(() => createOwnerButton.current?.focus());
      setStartOverAttempted(false);
    }
  }, [stage, startOverAttempted, view?.ownerResumePending]);
  const cancelStartOver = () => {
    setStartOverConfirming(false);
    requestAnimationFrame(() => startOverButton.current?.focus());
  };
  useEffect(() => {
    if (stage !== "signin" || signinPath !== "chooser" || !bridge.enrollment_pending_invite) return;
    let live = true;
    void bridge.enrollment_pending_invite().then(link => {
      if (live && link) {
        setInviteLink(link);
        setSigninPath("invite");
        requestAnimationFrame(() => inviteLinkInput.current?.focus());
      }
    }).catch(() => undefined);
    return () => { live = false; };
  }, [stage, signinPath]);
  useEffect(() => {
    const updateVisibility = () => setPageVisible(document.visibilityState === "visible");
    document.addEventListener("visibilitychange", updateVisibility);
    return () => document.removeEventListener("visibilitychange", updateVisibility);
  }, []);
  useEffect(() => {
    if (stage !== "invite_waiting" || !pageVisible) return;
    const epoch = ++invitePollEpoch.current;
    let timer: number | undefined;
    let attempt = 0;
    const poll = async () => {
      if (epoch !== invitePollEpoch.current || document.visibilityState !== "visible") return;
      try {
        const next = await bridge.enrollment_vault_request_status();
        if (epoch !== invitePollEpoch.current) return;
        attempt = 0;
        apply(next);
        if (next.stage === "invite_waiting") timer = window.setTimeout(poll, 0);
      } catch {
        if (epoch !== invitePollEpoch.current) return;
        timer = window.setTimeout(poll, invitePollBackoffMs[Math.min(attempt++, invitePollBackoffMs.length - 1)]);
      }
    };
    void poll();
    return () => { invitePollEpoch.current += 1; if (timer !== undefined) window.clearTimeout(timer); };
  }, [pageVisible, stage]);
  const payload = computerClaimant?.stage === "computer_waiting" ? computerClaimant.qrPayload : stage === "waiting_phone" ? view?.qrPayload : undefined;
  useEffect(() => {
    if (payload && payload !== rotatedInvitation.current) {
      rotatedInvitation.current = null;
      lastRotationOutcome.current = null;
    }
  }, [payload]);
  useEffect(() => {
    qrRequestId.current += 1;
    const requestId = qrRequestId.current;
    if (!payload) {
      setQr("");
      setQrState("idle");
      return;
    }
    setQr("");
    let live = true;
    setQrState("generating");
    void QRCode.toDataURL(payload, qrOptions).then(url => {
      if (live && requestId === qrRequestId.current) {
        setQr(url);
        setQrState("idle");
      }
    }).catch(() => {
      if (live && requestId === qrRequestId.current) {
        setQr("");
        setQrState("error");
      }
    });
    return () => {
      live = false;
    };
  }, [payload, qrRetry]);
  useEffect(() => {
    if (!stage || !pollingStages.has(stage)) return;
    const timer = window.setInterval(() => {
      void refreshStatus();
    }, pollIntervalMs);
    return () => window.clearInterval(timer);
  }, [stage]);
  useEffect(() => {
    if (!computerClaimant || finishAttempted || !["computer_waiting", "computer_approved"].includes(computerClaimant.stage)) return;
    const epoch = computerEpoch.current;
    const timer = window.setInterval(() => {
      void bridge.enrollment_computer_status().then(next => applyComputerClaimant(next, epoch, true)).catch(() => {
        if (epoch === computerEpoch.current && computerClaimant.stage === "computer_waiting") setComputerPollError(true);
      });
    }, pollIntervalMs);
    return () => window.clearInterval(timer);
  }, [computerClaimant?.stage, finishAttempted]);
  useEffect(() => {
    const invitation = stage === "waiting_phone" ? view?.qrPayload : stage === "expired" ? `expired:${view?.qrPayload ?? ""}` : null;
    const nearExpiry = stage === "waiting_phone" && (view?.expiresInSeconds ?? Infinity) <= 15;
    if (!invitation || invitationAttemptRef.current === "stopped" || (!nearExpiry && stage !== "expired") || mutationInFlight.current || rotatedInvitation.current === invitation) return;
    if (stage === "expired" && lastRotationOutcome.current === "expired") return;
    rotatedInvitation.current = invitation;
    void rotatePhone(method, true);
  }, [stage, view?.expiresInSeconds, view?.qrPayload, method]);
  const joinedNow = stage === "phone_connected" || (!addingPhone && stage === "ready" && Boolean(view?.hasGateway));
  useEffect(() => {
    if (!joinedNow || joined.current) return;
    joined.current = true;
    const pendingId = beginPending("production_pairing_finishing");
    void (async () => {
      try {
        await onJoined();
      } catch (error) {
        joined.current = false;
        retryRef.current = () => apply({ mode: view?.mode ?? (mode === "hosted" ? "hosted" : "community"), stage: "phone_connected" });
        apply({ ...failedView(), errorCode: thrownErrorCode(error) });
      } finally {
        endPending(pendingId);
      }
    })();
  }, [joinedNow, onJoined]);
  useEffect(() => {
    if (computerClaimant?.stage !== "computer_connected" || computerJoined.current) return;
    computerJoined.current = true;
    void Promise.resolve(onJoined()).catch(() => {
      computerJoined.current = false;
      setComputerClaimantError(copy("computer_connected_open_error"));
    });
  }, [computerClaimant?.stage, onJoined]);
  useEffect(() => {
    if (route === "checking") return;
    if (recoveryActive) {
      requestAnimationFrame(() => bodyRef.current?.querySelector<HTMLElement>("h2")?.focus());
      return;
    }
    if (!community && mode === "hosted" && route === "chooser") {
      choice.current?.focus();
      return;
    }
    requestAnimationFrame(() => {
      if (stage === "verify_phone") verifyCheckbox.current?.focus();
      else if (!fixedOrigin && mode === "self-hosted" && !connectedOrigin) modeSelect.current?.focus();
      else bodyRef.current?.querySelector<HTMLElement>("h2")?.focus();
    });
  }, [fixedOrigin, mode, route, stage, computerClaimant?.stage, connectedOrigin, community, recoveryActive]);
  useEffect(() => {
    if (busy || !computerFailureFocus.current) return;
    const target = computerFailureFocus.current;
    computerFailureFocus.current = null;
    requestAnimationFrame(() => document.getElementById(target)?.focus());
  }, [busy, computerClaimantError]);
  useEffect(() => {
    if (!busy && !computerClaimant && computerClaimantError) requestAnimationFrame(() => bodyRef.current?.querySelector<HTMLElement>("#enrollment-computer_claim_error h2")?.focus());
  }, [busy, computerClaimant, computerClaimantError]);

  const recordModeChoice = (next: Mode) => {
    if (!fixedOrigin) window.localStorage.setItem("peppy.setup.mode", next);
  };
  const selectMode = (next: Mode) => {
    recordModeChoice(next);
    if (next !== mode) {
      resetEnrollment();
      setHostedPath("chooser");
      setConnectedOrigin(null);
    }
    onMode(next);
  };
  const chooseExisting = () => {
    recordModeChoice("hosted");
    setHostedPath("existing");
  };
  const chooseNew = () => {
    recordModeChoice("hosted");
    setHostedPath("new");
  };
  const startProvisioning = () => {
    recordModeChoice("hosted");
    provision();
  };
  const provision = () => {
    if (provisioning.current) return;
    provisioning.current = true;
    const epoch = ++provisionEpoch.current;
    let provisionCode: string | null = null;
    setProvisionError(null);
    setPassphraseCancelled(false);
    setHostedOperation("hosted_create_vault_progress");
    setBusy(true);
    void bridge.hosted_provision().catch(error => {
      provisionCode = errorCode(error) === "cancelled" ? "cancelled" : thrownErrorCode(error);
      if (mounted.current && epoch === provisionEpoch.current) {
        if (provisionCode === "cancelled" && route === "passphrase") setPassphraseCancelled(true);
        else setProvisionError(provisionCode);
      }
    }).finally(() => {
      if (mounted.current && epoch === provisionEpoch.current) {
        provisioning.current = false;
        setBusy(false);
        setHostedOperation(null);
        if (provisionCode !== "hosted-session-required" && provisionCode !== "cancelled") void refreshAccount();
      }
    });
  };
  const recoverHostedSession = async (provider: SignInProvider) => {
    if (recoveryInFlight.current) return;
    recoveryInFlight.current = true;
    const epoch = ++recoveryEpoch.current;
    setRecoveryPending(true);
    setRecoveryProvider(provider);
    const next = await signIn(provider);
    if (!next || !mounted.current || epoch !== recoveryEpoch.current) return;
    if (provisionError === "hosted-session-required") {
      setProvisionError(null);
      return;
    }
    if (invitationAttemptRef.current === "starting") setInvitationState("stopped");
    void refreshStatus(true);
  };
  useEffect(() => {
    if (!recoveryPending) return;
    if (!recoveryActive || !busy) {
      recoveryInFlight.current = false;
      setRecoveryPending(false);
      setRecoveryProvider(null);
    }
  }, [busy, recoveryActive, recoveryPending]);
  const exitRecovery = () => {
    invalidateAccountFlows();
    onExit?.();
  };
  const connectSelfHosted = () => {
    recordModeChoice("self-hosted");
    setConnectedOrigin(validOrigin);
    void discover(validOrigin ?? undefined);
  };

  const selfHostedCheck = checkSelfHostedUrl(selfHostedUrl);
  const validOrigin = fixedOrigin ?? selfHostedCheck.origin;
  const selfHostedUrlError = selfHostedUrlBlurred ? selfHostedCheck.error : null;
  const showUrlForm = !fixedOrigin && !enrolledWithoutPhone && mode === "self-hosted" && (view === null || view.stage === "server" || view.stage === "error");

  const renderEnrollment = (): ReactNode => {
    const back = mode === "hosted" && !account?.signedIn && !community
      ? <div className="enrollment-actions"><button id="setup-back-button" className="secondary-button" disabled={busy && view?.stage === "verify_phone"} onClick={backToChooser}>{copy("back")}</button></div>
      : null;
    return (
      <>
        {computerClaimant || computerClaimantError ? (
          <ConnectComputerFlow
            claimant={computerClaimant}
            connectHeading={connectHeading}
            qrState={qrState}
            qr={qr}
            computerPollError={computerPollError}
            hostKind={hostKind}
            busy={busy}
            computerClaimantError={computerClaimantError}
            computerClaimantErrorCode={computerClaimantErrorCode}
            computerClaimantCanDiscard={computerClaimantCanDiscard}
            computerDiscardConfirming={computerDiscardConfirming}
            pendingOperationLabel={pendingOperation?.label}
            onRetryQr={() => setQrRetry(current => current + 1)}
            onRetryStatus={() => void retryComputerStatus()}
            onCancel={() => void cancelComputerClaimant()}
            onUsePhrase={() => void useComputerPhraseInstead()}
            onFinish={() => void finishComputerClaimant()}
            onSetDiscardConfirming={setComputerDiscardConfirming}
            onDiscard={discardComputerClaimant}
            onRetryConnected={retryConnectedComputer}
            onReopen={reopenComputerClaimant}
            onBegin={() => void beginComputerClaimant()}
          />
        ) : view ? renderStage(view) : <p id="enrollment-checking" role="status">Checking this server…</p>}
        {computerClaimantErrorCode && <p id="computer-error-code" className="setup-hint" data-error-code={computerClaimantErrorCode}>Error code: {computerClaimantErrorCode}</p>}
        {back}
      </>
    );
  };

  const renderStage = (view: EnrollmentView): ReactNode => {
    if (isPhoneStage(view.stage)) {
      return (
        <ConnectPhoneFlow
          view={view}
          addingPhone={addingPhone}
          connectionPending={connectionPending}
          automaticPhoneInvitationPending={automaticPhoneInvitationPending}
          invitationCanStart={invitationCanStart}
          invitationAttempt={invitationAttempt}
          mutationInFlight={mutationInFlight.current}
          busy={busy}
          method={method}
          qrState={qrState}
          qr={qr}
          sharedSecretError={sharedSecretError}
          verified={verified}
          verifyCheckbox={verifyCheckbox}
          deferPhoneAvailable={Boolean(onDeferPhone)}
          onAddPhone={next => addPhone(next)}
          onDeferPhone={deferPhone}
          onRetryQr={() => setQrRetry(current => current + 1)}
          onCancelPairing={cancelPairing}
          onUseSharedSecretPhone={useSharedSecretPhone}
          onSetVerified={setVerified}
          onApprove={approve}
          onExit={onExit}
        />
      );
    }
    return (
      <EnrollmentStageFlow
        view={view}
        busy={busy}
        username={username}
        setUsername={setUsername}
        startOverConfirming={startOverConfirming}
        setStartOverConfirming={setStartOverConfirming}
        startOverAttempted={startOverAttempted}
        startOverButton={startOverButton}
        startOverConfirmButton={startOverConfirmButton}
        createOwnerButton={createOwnerButton}
        onStartOver={startOver}
        onCancelStartOver={cancelStartOver}
        onCreateOwner={createOwner}
        onChangeServer={changeServer}
        onDiscoverHosted={discoverHosted}
        signinPath={signinPath}
        setSigninPath={setSigninPath}
        onSignInEnrollment={signInEnrollment}
        onConnectSharedSecret={connectSharedSecret}
        onBeginVaultRequest={beginVaultRequest}
        inviteLinkInput={inviteLinkInput}
        inviteLink={inviteLink}
        setInviteLink={setInviteLink}
        displayName={displayName}
        setDisplayName={setDisplayName}
        inviteError={inviteError}
        onCancelPairing={cancelPairing}
        onCreateVault={createVault}
        vaultUsername={vaultUsername}
        setVaultUsername={setVaultUsername}
        vaultOwner={vaultOwner}
        setVaultOwner={setVaultOwner}
        newIdentity={newIdentity}
        hostKind={hostKind}
        narrowBrowser={narrowBrowser}
        continueInBrowser={continueInBrowser}
        onContinueInBrowser={() => setContinueInBrowser(true)}
        accountUrl={accountUrl}
        connectHeading={connectHeading}
        onBeginComputer={beginComputerClaimant}
        onRetry={() => retryRef.current()}
      />
    );
  };


  const statusMessage = pendingOperation || hostedOperation || ownerStatusChecking ? "" : recoveryActive ? "Sign in again to continue."
    : stage === "setup" && view?.ownerResumePending ? copy("setup_owner_resume_status")
    : stage === "waiting_phone" ? "Scan this code with your phone."
    : stage === "verify_phone" ? "Compare the verification code before approving."
      : stage === "phone_connected" ? "Phone connected. Finish setup on your phone."
        : stage === "expired" ? "This code expired."
          : stage === "invite_waiting" ? copy("enrollment_invite_waiting_live_status")
          : stage === "invite_approved" ? copy("enrollment_invite_approved_live_status")
          : stage === "invite_denied" ? copy("enrollment_invite_denied_live_status")
          : stage === "invite_expired" ? copy("enrollment_invite_expired_live_status")
          : stage === "error" ? "Something went wrong."
            : "";

  let content: ReactNode;
  if (reenrol) {
    content = <section id="reenrol-setup"><div id="enrollment-panel">{renderEnrollment()}</div></section>;
  } else if (recoveryActive) {
    content = (
      <HostedSessionRecoveryPanel
        providers={account?.providers ?? []}
        busy={busy}
        recoveryPending={recoveryPending}
        recoveryProvider={recoveryProvider}
        signInError={signInError}
        canClose={Boolean(onExit)}
        onRecover={provider => void recoverHostedSession(provider)}
        onClose={exitRecovery}
      />
    );
  } else if (community) {
    const headline = hostedBrowser ? "Connect this device" : copy("self_hosted_headline");
    const body = fixedOrigin ? copy("setup_choice_existing_hint") : copy("setup_self_hosted_join_body");
    content = (
      <CommunitySetupShell
        headline={headline}
        body={body}
        fixedOrigin={fixedOrigin}
        hostedBrowser={hostedBrowser}
        accountUrl={accountUrl}
        enrolledWithoutPhone={enrolledWithoutPhone}
        enrollmentEstablished={enrollmentEstablished}
        showUrlForm={showUrlForm}
        showEnrollmentPanel={view !== null || Boolean(fixedOrigin) || enrolledWithoutPhone || enrollmentEstablished}
        selfHostedUrl={selfHostedUrl}
        selfHostedUrlError={selfHostedUrlError}
        validOrigin={validOrigin}
        busy={busy}
        onSelfHostedUrlChange={setSelfHostedUrl}
        onSelfHostedUrlBlur={() => setSelfHostedUrlBlurred(true)}
        onConnect={connectSelfHosted}
        enrollmentContent={renderEnrollment()}
      />
    );
  } else {
    content = (
      <HostedSetupFlow
        route={route}
        account={account}
        accountError={accountError}
        busy={busy}
        signingOut={signingOut}
        signOutError={signOutError}
        signInProvider={signInProvider}
        signInError={signInError}
        purchaseOptions={purchaseOptions}
        billingSummary={billingSummary}
        storeProducts={storeProducts}
        storeState={storeState}
        provisionError={provisionError}
        passphraseCancelled={passphraseCancelled}
        choice={choice}
        enrollmentContent={renderEnrollment()}
        onRefreshAccount={refreshAccount}
        onChooseExisting={chooseExisting}
        onChooseNew={chooseNew}
        onSignIn={provider => void signIn(provider)}
        onRetrySignIn={() => {
          const provider = signInProvider ?? account?.providers?.[0];
          if (provider) void signIn(provider);
        }}
        onBack={backToChooser}
        onSignOut={() => void signOut()}
        onStartProvisioning={startProvisioning}
        onOpenBilling={() => void bridge.hosted_open_billing()}
      />
    );
  }

  return (
    <section id="setup-landing" aria-label="Set up Peppy">
      <div id="setup-landing-inner">
        <header id="setup-landing-header">
          <h1>Set up Peppy</h1>
          {!enrolledWithoutPhone && !fixedOrigin && <select ref={modeSelect} id="setup-mode-select" aria-label="Server mode" disabled={busy && stage === "verify_phone"} value={mode} onChange={event => selectMode(event.target.value as Mode)}><option value="hosted">{copy("setup_mode_hosted")}</option><option value="self-hosted">{copy("setup_mode_self_hosted")}</option></select>}
        </header>
        <div id="setup-landing-body" role="region" ref={bodyRef}>
          {pendingOperation && <BusyIndicator id="setup-pending-operation" label={copy(pendingOperation.label)} />}
          {!pendingOperation && hostedOperation && <BusyIndicator id="setup-hosted-operation" label={copy(hostedOperation)} />}
          {!pendingOperation && !hostedOperation && ownerStatusChecking && <BusyIndicator id="setup-owner-status-checking" label={copy("production_pairing_checking")} />}
          {!pendingOperation && !hostedOperation && !ownerStatusChecking && connectionPending && <BusyIndicator id="setup-connection-checking" label={copy("production_pairing_checking")} />}
          {content}
        </div>
      </div>
      <div id="setup-status-region" className="visually-hidden" role="status" aria-live="polite" aria-atomic="true">{statusMessage}</div>
    </section>
  );
}
