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
    func configureRelay() {
        do {
            let origin = try ServerOrigin(canonical: relayOrigin, allowLoopbackHTTP: false)
            UserDefaults.standard.set(origin.serialized, forKey: "peppy.relay-origin")
            UserDefaults.standard.set(true, forKey: "peppy.relay-opted-in")
            wakePreferenceValue = "enabled"
            wakeFence.preferenceChanged()
            wakeEnrollmentBinding = nil
            UserDefaults.standard.set("enabled", forKey: wakePreferenceKey)
            relayOrigin = origin.serialized
            lastError = nil
            let retiringRelay = relay
            relay = nil
            Task {
                try? await session.retireRelayWakeContexts()
                await retiringRelay?.revoke()
                await reconcileWakeRegistration()
            }
        } catch { lastError = "Enter a canonical HTTPS relay origin." }
    }

    var backgroundUpdatesEnabled: Bool { wakePreferenceValue != "paused" }

    func setBackgroundUpdatesEnabled(_ enabled: Bool) {
        let preference = enabled ? "enabled" : "paused"
        wakePreferenceValue = preference
        wakeFence.preferenceChanged()
        wakeEnrollmentBinding = nil
        UserDefaults.standard.set(preference, forKey: wakePreferenceKey)
        let retiringRelay = relay
        if !enabled { relay = nil }
        Task {
            if enabled { await reconcileWakeRegistration() }
            else {
                wakeStatus = .paused
                // Persist retirement before attempting network work so this survives an offline
                // pause or a process death with no in-memory relay client.
                try? await session.retireRelayWakeContexts()
                await retiringRelay?.revoke()
                await drainRetiringWakeContexts()
            }
        }
    }

    /// APNs registration has no visible notification prompt. It occurs only for an eligible hosted
    /// enrollment and a non-paused durable preference.
    ///
    /// One reconcile runs per preference generation and identity. Overlapping callers (cold-start
    /// load, the foreground task, token callbacks) join it instead of building a second relay client
    /// and registering twice. The work is unstructured, so a joiner cancelled by a view-task restart
    /// leaves it to finish; preference changes start a new generation, while the identity component
    /// separates work after identity changes. Older work stops at its next fence checkpoint.
    func reconcileWakeRegistration() async {
        if status.identity == nil, let opened = try? await session.open() { setStatus(opened) }
        let captured = wakeFence.generation
        let key = WakeReconcileKey(generation: captured, identity: status.identity)
        await wakeReconcile.run(key: key) { [weak self] in
            await self?.performWakeReconcile(captured: captured)
        }
    }

    private func performWakeReconcile(captured: UInt) async {
        wakeEnrollmentBinding = nil
        let existingRelay = relay
        relay = nil
        guard backgroundUpdatesEnabled, let identity = status.identity else {
            // Retiring contexts outlive the active enrollment and preference. Drain them before
            // returning so opting out cannot strand a server route after a cold restart.
            await drainRetiringWakeContexts()
            if !backgroundUpdatesEnabled { wakeStatus = .paused }
            return
        }
        await registerEnabledWake(identity, captured: captured, existingRelay: existingRelay)
        // Every enabled exit sweeps retiring contexts: unavailable, failed probes, thrown errors and
        // publication. A pause that won the race already retired and drained, so it is not repeated.
        if backgroundUpdatesEnabled { await drainRetiringWakeContexts() }
    }

    private func registerEnabledWake(
        _ identity: EnrollmentIdentity,
        captured: UInt,
        existingRelay: RelayWakeClient?
    ) async {
        #if DEBUG
        let environment = "sandbox"
        #else
        let environment = "production"
        #endif
        do {
            let hosted = await session.isHostedWakeEligible(origin: identity.origin)
            guard await wakeWorkMayContinue(captured) else { return }
            let target: RelayWakeRegistrationTarget
            let wakeIdentity: RelayWakeIdentity
            if hosted {
                guard let configuration = try await session.hostedWakeConfiguration(environment: environment),
                      let configuredTarget = RelayWakeRegistrationTarget.hosted(configuration: configuration) else {
                    wakeStatus = .unavailable
                    return
                }
                target = configuredTarget
                wakeIdentity = RelayWakeIdentity(origin: identity.origin, vaultId: identity.vaultId, deviceId: identity.deviceId, environment: configuration.environment)
            } else {
                guard let configuredTarget = RelayWakeRegistrationTarget.custom(
                    backgroundUpdatesEnabled: backgroundUpdatesEnabled,
                    optedIn: UserDefaults.standard.bool(forKey: "peppy.relay-opted-in"),
                    persistedOrigin: UserDefaults.standard.string(forKey: "peppy.relay-origin"),
                    environment: environment
                ) else {
                    wakeStatus = .unavailable
                    return
                }
                target = configuredTarget
                wakeIdentity = RelayWakeIdentity(origin: identity.origin, vaultId: identity.vaultId, deviceId: identity.deviceId, environment: environment)
            }
            let supportsCandidates = try await session.relayWakeSupportsCandidates(origin: target.origin)
            // A capability answer that completes after a pause must not reactivate the context.
            guard await wakeWorkMayContinue(captured) else { return }
            // Hosted automatic registration requires replay-safe confirmation; explicit community
            // relays retain their legacy wire compatibility when capability is absent.
            guard !hosted || supportsCandidates else {
                wakeStatus = .unavailable
                return
            }
            let selectedRelay: RelayWakeClient
            if let existingRelay,
               await existingRelay.isBound(to: wakeIdentity, relayOrigin: target.origin.serialized) {
                selectedRelay = existingRelay
            } else {
                let publisher = try await session.capturedRelayWakeRoutePublisher()
                selectedRelay = RelayWakeClient(origin: target.origin, transport: URLSessionTransport(), secure: KeychainSecureStore(), publisher: publisher, identity: wakeIdentity, supportsCandidates: supportsCandidates)
                await selectedRelay.setDiagnostics(diagnostics.recorder)
                try await selectedRelay.migrateLegacyRouteIfNeeded()
            }
            // Every enabled reconcile reactivates this identity's context, including a bound client
            // resumed after a pause. This clears any retiring duplicate, so the drain sweep cannot
            // revoke the route that is about to be published.
            guard await wakeWorkMayContinue(captured) else { return }
            try await session.registerRelayWakeContext(identity: wakeIdentity, relayOrigin: target.origin.serialized)
            // A pause that landed during registration retires the context it just made live.
            guard await wakeWorkMayContinue(captured) else { return }
            wakeEnrollmentBinding = WakeEnrollmentBinding(identity: wakeIdentity, target: target)
            relay = selectedRelay
            await selectedRelay.retryCleanup()
            _ = try await selectedRelay.publishConfirmedRoute()
            await refreshWakeStatus()
            #if canImport(UIKit)
            UIApplication.shared.registerForRemoteNotifications()
            #endif
        } catch {
            wakeStatus = .retrying
        }
    }

    /// Re-reads the preference after an await. A pause retires and drains whatever this reconcile may
    /// have made live; a newer preference generation leaves the work to its own reconcile.
    private func wakeWorkMayContinue(_ captured: UInt) async -> Bool {
        switch wakeFence.checkpoint(captured: captured, enabled: backgroundUpdatesEnabled) {
        case .proceed:
            return true
        case .superseded:
            return false
        case .retirePaused:
            wakeStatus = .paused
            let retiringRelay = relay
            relay = nil
            try? await session.retireRelayWakeContexts()
            await retiringRelay?.revoke()
            await drainRetiringWakeContexts()
            return false
        }
    }

    private func drainRetiringWakeContexts() async {
        await session.drainRetiringRelayWakeContexts(relayTransport: URLSessionTransport(), secure: KeychainSecureStore())
    }

    func receiveAPNSToken(_ token: String) async {
        guard backgroundUpdatesEnabled else { return }
        // A verified binding from the last reconcile is reused. Reconciling again here would call
        // registerForRemoteNotifications, which returns a token and re-enters this callback.
        if wakeEnrollmentBinding == nil || relay == nil { await reconcileWakeRegistration() }
        guard !Task.isCancelled,
              let binding = wakeEnrollmentBinding,
              let relay,
              await relay.isBound(to: binding.identity, relayOrigin: binding.target.origin.serialized) else {
            return
        }
        do {
            _ = try await relay.beginEnrollment(deviceToken: token)
            await refreshWakeStatus()
        } catch {
            wakeStatus = .retrying
        }
    }

    func refreshWakeStatus() async {
        guard backgroundUpdatesEnabled else { wakeStatus = .paused; return }
        guard let status = try? await relay?.registrationStatus() else { wakeStatus = .unavailable; return }
        switch status.phase {
        case .registered: wakeStatus = .registered
        case .pending, .confirmedUnpublished: wakeStatus = .settingUp
        case .paused: wakeStatus = .paused
        case .idle: wakeStatus = .unavailable
        }
    }

    func apnsRegistrationFailed() { if backgroundUpdatesEnabled { wakeStatus = .retrying } }

    func wakeSync() async -> Bool {
        // A background APNs launch has no SwiftUI `.task` to open the session first.
        guard let opened = try? await session.open(), opened.databaseOpen, opened.keysUnlocked else { return false }
        do {
            // Wake sync is background work: it never starts or continues a snapshot import.
            var budget = SyncBudget()
            budget.snapshotTimeLimit = 0
            let report = try await session.syncOnce(budget: budget)
            await publishServerReachability()
            // The OS fetch result means new data arrived: only records fetched from the server in this
            // pass count. A deferred or caught-up pass reports false, and nothing claims the vault is caught up.
            return report.journaled > 0 || report.snapshotRecords > 0
        } catch {
            await publishServerReachability()
            return false
        }
    }

    func wakeContacts() async -> Bool {
        guard contacts.enabled else { return true }
        await runContactsPass(.backgroundRefresh)
        return !Task.isCancelled
    }

    func migrateWakePreference() {
        guard UserDefaults.standard.object(forKey: wakePreferenceKey) == nil else { return }
        if UserDefaults.standard.object(forKey: "peppy.relay-opted-in") == nil {
            UserDefaults.standard.set("automatic", forKey: wakePreferenceKey)
        } else if UserDefaults.standard.bool(forKey: "peppy.relay-opted-in") {
            UserDefaults.standard.set("enabled", forKey: wakePreferenceKey)
        } else {
            UserDefaults.standard.set("paused", forKey: wakePreferenceKey)
        }
    }
}
