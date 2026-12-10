import { StrictMode, useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { App } from "../../desktop/src/App";
import { installBrowserBridge } from "./ui-bridge";
import "../../desktop/src/app.css";
import { BrowserBridge } from "./browser-bridge";
import { exchangeHostedCallback, fetchHostedWebConfig, retryHostedAuthorizationAfterSignIn } from "./newhosted-app-auth";
import { InstanceManagement } from "./InstanceManagement";
import "./web.css";
import { startBrowserApplication } from "./browser-startup";
import type { HostedWebConfig } from "./newhosted-app-auth";
import { createSingleFlightTrailingScheduler } from "./single-flight-scheduler";
import { appSessionRenewal, armHostedSessionRenewal, restoreAfterPersistedPageShow } from "./app-session-renewal";
import { UNSUPPORTED_DOWNLOADS_ID, renderAccountDownloadLink, renderUnsupportedPage } from "./browser-unsupported";
import { renderBrowserStopped, startupStopUsesStoppedScreen } from "./browser-stopped";
import { validateAccountUrl } from "./account-navigation";

function unsupported(reasons: string[]): void {
  renderUnsupportedPage(document.getElementById("root")!, reasons);
  document.getElementById("unsupported-heading")?.focus();
  void fetchHostedWebConfig().then((config) => {
    const container = document.getElementById(UNSUPPORTED_DOWNLOADS_ID);
    if (container) renderAccountDownloadLink(container, config?.accountUrl);
  });
}

function missingCapabilities(): string[] {
  const checks: Array<[boolean, string]> = [
    [typeof SharedWorker !== "undefined", "SharedWorker is not available"],
    [typeof indexedDB !== "undefined", "IndexedDB is not available"],
    [typeof WebAssembly !== "undefined", "WebAssembly is not available"],
    [typeof navigator.locks !== "undefined", "Web Locks are not available"],
  ];
  return checks.filter(([available]) => !available).map(([, reason]) => reason);
}

function showBooting(): void {
  const page = document.createElement("main");
  page.id = "browser-booting";
  page.dataset.browserScreen = "browser-booting";
  const status = document.createElement("span");
  status.setAttribute("role", "status");
  status.setAttribute("aria-live", "polite");
  status.setAttribute("aria-label", "Starting Peppy");
  const spinner = document.createElement("span");
  spinner.className = "browser-boot-spinner";
  spinner.dataset.motion = "live";
  spinner.setAttribute("aria-hidden", "true");
  status.append(spinner);
  page.append(status);
  document.getElementById("root")!.replaceChildren(page);
}

function showStartupFailure(reason: string): void {
  const memoryFailure = reason === "wasm-memory";
  const heading = memoryFailure ? "Not enough memory" : "Peppy could not start";
  const message = memoryFailure ? "Peppy could not allocate enough memory to start. Close other tabs and try again." : "Peppy could not start its secure browser worker. Check that this browser supports the required features, then reload.";
  const page = document.createElement("main");
  page.id = "browser-startup-failure";
  page.dataset.browserScreen = memoryFailure ? "browser-wasm-memory" : "browser-startup-failure";
  page.dataset.stopReason = reason;
  page.setAttribute("role", "main");
  page.setAttribute("aria-labelledby", "browser-startup-failure-heading");
  const section = document.createElement("section");
  section.id = "browser-startup-failure-content";
  const title = document.createElement("h1");
  title.id = "browser-startup-failure-heading";
  title.tabIndex = -1;
  title.textContent = heading;
  const detail = document.createElement("p");
  detail.textContent = message;
  const retry = document.createElement("button");
  retry.id = "browser-startup-retry";
  retry.className = "primary-button";
  retry.type = "button";
  retry.textContent = "Try again";
  retry.addEventListener("click", () => location.reload());
  section.append(title, detail, retry);
  page.append(section);
  document.getElementById("root")!.replaceChildren(page);
  title.focus();
}

function BrowserApp({ bridge, config }: { bridge: BrowserBridge; config: HostedWebConfig | undefined }) {
  const accountUrl = validateAccountUrl(config?.accountUrl);
  const apiOrigin = config?.apiOrigin ?? location.origin;
  const [enrollment, setEnrollment] = useState<{ mode: "community" | "hosted"; owner?: boolean }>();

  useEffect(() => { bridge.setAccountUrl(accountUrl); }, [accountUrl, bridge]);
  useEffect(
    () => armHostedSessionRenewal(Boolean(config), appSessionRenewal, () => {
      void bridge.enrollment_status().then(({ mode, owner }) => setEnrollment({ mode, owner })).catch(() => undefined);
    }),
    [bridge, config],
  );

  useEffect(() => {
    const scheduler = createSingleFlightTrailingScheduler(() =>
      bridge.enrollment_status()
        .then(({ mode, owner }) => setEnrollment({ mode, owner }))
        .catch(() => undefined),
    );
    scheduler.request();
    const unsubscribe = bridge.subscribe(scheduler.request);
    return () => {
      scheduler.dispose();
      unsubscribe();
    };
  }, [bridge]);

  if (location.pathname === "/manage") return <InstanceManagement bridge={bridge} accountUrl={accountUrl} />;
  return <div id="browser-app"><App hostKind="browser" fixedOrigin={apiOrigin} accountUrl={accountUrl} hostedDeployment={enrollment?.mode === "hosted"} />{enrollment?.mode === "community" && enrollment.owner && <a id="browser-manage-server-link" href="/manage">Manage server</a>}</div>;
}

function boot(): void {
  const reasons = missingCapabilities();
  if (reasons.length) return unsupported(reasons);
  showBooting();
  try {
    const worker = new SharedWorker("/worker.js", { type: "module", name: "peppy-browser-enrollment-v1" });
    const bridge = new BrowserBridge(worker.port);
    installBrowserBridge(bridge);
    const root = createRoot(document.getElementById("root")!);
    let ready = false;
    let disposed = false;
    bridge.onReady(() => {
      if (ready || disposed) return;
      ready = true;
      void startBrowserApplication({
        fetchConfig: fetchHostedWebConfig,
        exchangeCallback: exchangeHostedCallback,
        setCsrf: csrf => bridge.enrollment_set_hosted_csrf(csrf),
        retryAuthorization: retryHostedAuthorizationAfterSignIn,
        mount: config => root.render(<StrictMode><BrowserApp bridge={bridge} config={config} /></StrictMode>),
        isActive: () => !disposed,
      });
    });
    bridge.onStopped((reason) => {
      disposed = true;
      root.unmount();
      if (ready || startupStopUsesStoppedScreen(reason)) renderBrowserStopped(document.getElementById("root")!, reason, () => location.reload());
      else showStartupFailure(reason);
    });
    worker.onerror = () => bridge.workerError();
    window.addEventListener("pagehide", () => {
      disposed = true;
      bridge.dispose();
      root.unmount();
      document.getElementById("root")!.replaceChildren();
    }, { once: true });
    window.addEventListener("pageshow", (event) => {
      restoreAfterPersistedPageShow(event, appSessionRenewal);
      if (event.persisted) location.reload();
    }, { once: true });
  } catch {
    unsupported(["Peppy could not start its browser worker"]);
  }
}

boot();
