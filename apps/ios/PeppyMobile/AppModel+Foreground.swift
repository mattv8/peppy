import Foundation
import Observation
#if canImport(LocalAuthentication)
import LocalAuthentication
#endif
#if canImport(UIKit)
import UIKit
#endif
#if canImport(PeppyNative)
import PeppyNative
#endif

/// Main-actor UI state over the `NativeSession` actor. Holds no secrets: the passphrase lives
/// only in the SecureField binding until it is handed to the core once.

@MainActor extension AppModel {
    /// One bounded pass while the app is in the foreground. SwiftUI cancels the calling task when
    /// the scene leaves the foreground; there is no background or long-lived connection.
    func syncInForeground() async {
        guard status.databaseOpen, status.keysUnlocked, activity == .idle else { return }
        activity = .syncing
        defer { activity = .idle }
        // The setup card shows only while an import is actually staged or draining.
        let importInProgress = (try? await session.setupProgress(snapshotRemaining: lastSync?.snapshotRemaining ?? 0)) != nil
        setupProgress = importInProgress ? SetupProgress.checking : nil
        var passesRun = 0
        do {
            while true {
                let report = try await session.syncOnce()
                passesRun += 1
                lastSync = report
                lastSyncDate = Date()
                let persistedHistoryTooLarge = await session.historyTooLarge()
                historyTooLarge = report.historyTooLarge || persistedHistoryTooLarge
                if historyTooLarge {
                    setupProgress = nil
                } else {
                    setupProgress = try await session.setupProgress(snapshotRemaining: report.snapshotRemaining)
                }
                if setupTracker.observe(progress: setupProgress, historyTooLarge: historyTooLarge, complete: report.complete) {
                    #if canImport(UIKit)
                    UIAccessibility.post(
                        notification: .announcement,
                        argument: String(localized: "peppy.sync_setup_done_title", table: "Peppy")
                    )
                    #endif
                }
                lastError = report.uploadRefused.map { "Upload refused; the message stays queued. \($0.userMessage)" }
                if report.refusedByAccountPolicy { await refreshAccountAccessAfterPolicyDenial() }
                guard ForegroundPassLoop.shouldRepeat(
                    after: report, passesRun: passesRun, foregroundActive: foregroundActive, cancelled: Task.isCancelled
                ) else { break }
            }
        } catch ClientError.canceled {
            // Leaving the foreground is not a failure.
            setupProgress = nil
        } catch ClientError.syncInProgress {
            // A contact pass holds the sync guard; it uploads and receives too.
            setupProgress = nil
        } catch is CancellationError {
            setupProgress = nil
        } catch {
            setupProgress = nil
            lastError = (error as? ClientError)?.userMessage ?? "Sync failed."
        }
        if let opened = try? await session.open() { setStatus(opened) }
        await refreshGoogleMessagesLinkStatuses()
        await publishServerReachability()
        await runContactsPass(.foreground)
    }

    /// Launch and foreground read of the account decision. It runs with or without vault keys, and a failure keeps
    /// the last good notice.
    func refreshAccountAccess() async {
        guard let identity = status.identity else { return }
        let session = self.session
        await accountAccess.refresh(identity: identity, trustedOrigins: Self.accountTrustedOrigins(for: identity)) {
            try await session.accountAccessResponse(for: $0)
        }
    }

    /// A coded policy pause re-reads the decision, at most once per interval and never while already read-only.
    private func refreshAccountAccessAfterPolicyDenial() async {
        guard let identity = status.identity else { return }
        let session = self.session
        await accountAccess.refreshAfterPolicyDenial(identity: identity, trustedOrigins: Self.accountTrustedOrigins(for: identity)) {
            try await session.accountAccessResponse(for: $0)
        }
    }

    /// The server origin and the hosted account origin are the only places a manage URL may point.
    private static func accountTrustedOrigins(for identity: EnrollmentIdentity) -> [String] {
        [identity.origin, HostedAccountClient.productionOrigin]
    }

    /// Starts foreground-only observation for the current enrollment. A full sync supplies the
    /// observation when unlocked; locked vaults use one bounded authenticated probe instead.
    func setForegroundActive(_ active: Bool) {
        foregroundActive = active
        guard active else { stopForegroundReachability(); return }
        startForegroundReachabilityIfNeeded()
        // Opportunistic, bounded spool upload on each foreground entry; no background retry loop.
        let diagnostics = self.diagnostics
        Task { [weak self] in
            await diagnostics.flushSpoolIfDue()
            await self?.refreshDiagnosticsState()
        }
    }

    private func startForegroundReachabilityIfNeeded() {
        guard foregroundActive, foregroundReachabilityTask == nil, status.identity != nil else { return }
        let token = foregroundReachabilityOwnership.start()
        foregroundReachabilityTask = Task { [weak self] in
            await self?.foregroundReachabilityLoop(token: token)
        }
    }

    func stopForegroundReachability() {
        foregroundReachabilityTask?.cancel()
        foregroundReachabilityTask = nil
        foregroundReachabilityOwnership.stop()
    }

    private func foregroundReachabilityLoop(token: Int) async {
        defer {
            let ownsCurrentTask = foregroundReachabilityOwnership.isCurrent(token)
            foregroundReachabilityOwnership.finish(token)
            if ownsCurrentTask { foregroundReachabilityTask = nil }
        }
        var delay: UInt64 = 30
        while !Task.isCancelled, status.identity != nil {
            if status.keysUnlocked {
                await syncInForeground()
            } else {
                do { try await session.probeServerReachability() }
                catch ClientError.syncInProgress, ClientError.canceled {}
                catch is CancellationError {}
                catch {}
            }
            await publishServerReachability()
            guard serverReachability != .available else { return }
            do {
                try await Task.sleep(for: .seconds(delay))
            } catch { return }
            delay = min(delay * 2, 300)
        }
    }

    func publishServerReachability() async {
        serverReachability = await session.serverReachability()
        if serverReachability == .unavailable { startForegroundReachabilityIfNeeded() }
    }

    func setStatus(_ nextStatus: SessionStatus) {
        if status.identity != nextStatus.identity || status.keysUnlocked != nextStatus.keysUnlocked {
            clearAttachmentStorage()
            devices = []
            devicesLoaded = false
            invalidateGoogleMessagesLinkStatuses()
        }
        if status.identity != nextStatus.identity {
            // Too-large state and setup progress belong to the vault that produced them.
            historyTooLarge = false
            setupProgress = nil
            setupTracker = SetupProgressTracker()
            lastSync = nil
            lastSyncDate = nil
        }
        status = nextStatus
    }

    func run(_ activity: Activity, _ body: (NativeSession) async throws -> SessionStatus) async {
        self.activity = activity
        defer { self.activity = .idle }
        do {
            let previousIdentity = status.identity
            let nextStatus = try await body(session)
            setStatus(nextStatus)
            if status.identity != previousIdentity {
                serverReachability = .unknown
                wakeFence.preferenceChanged()
                wakeEnrollmentBinding = nil
                relay = nil
            }
            lastError = nil
            await reconcileWakeRegistration()
        } catch {
            let failure = error as? ClientError
            lastError = failure?.userMessage ?? "Unexpected error."
        }
    }

    func setupErrorMessage(for error: ClientError?) -> String? {
        switch error {
        case .server(_, "invalid_setup_token"):
            String(localized: "peppy.enrollment_error_invalid_setup_token", table: "Peppy")
        case .server(_, "setup_window_closed"):
            "Setup window closed. Restart the server to continue setup."
        case .server(_, "instance_already_claimed"):
            String(localized: "peppy.enrollment_error_already_claimed", table: "Peppy")
        default:
            nil
        }
    }
}
