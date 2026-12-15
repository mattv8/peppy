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
    func refreshDevices() async {
        let requestGeneration = deviceRefreshGeneration &+ 1
        deviceRefreshGeneration = requestGeneration
        let request = DeviceRosterRefreshRequest(
            identityKey: googleMessagesLinkIdentityKey,
            generation: requestGeneration,
            keysUnlocked: status.keysUnlocked
        )
        defer {
            if request.accepts(
                identityKey: googleMessagesLinkIdentityKey,
                generation: deviceRefreshGeneration,
                keysUnlocked: status.keysUnlocked
            ) {
                devicesLoaded = true
            }
        }
        do {
            let nextDevices = try await session.devices()
            guard request.accepts(
                identityKey: googleMessagesLinkIdentityKey,
                generation: deviceRefreshGeneration,
                keysUnlocked: status.keysUnlocked
            ) else { return }
            devices = nextDevices
            deviceRosterRevision &+= 1
            await refreshGoogleMessagesLinkStatuses()
        }
        catch {
            guard request.accepts(
                identityKey: googleMessagesLinkIdentityKey,
                generation: deviceRefreshGeneration,
                keysUnlocked: status.keysUnlocked
            ) else { return }
            lastError = (error as? ClientError)?.userMessage ?? "Could not load devices."
        }
    }

    func googleMessagesLinkStatus(for device: DeviceRosterItem) -> GoogleMessagesLinkPresentation? {
        googleMessagesLinkStatuses[device.id]
    }

    var googleMessagesLinkStatusDeadline: Int64? {
        googleMessagesLinkStatuses.values.compactMap(\.expiresAtMs).min()
    }

    func expireGoogleMessagesLinkStatuses(at nowMs: Int64) {
        guard nowMs >= 0 else {
            googleMessagesLinkStatuses = googleMessagesLinkStatuses.mapValues { _ in
                GoogleMessagesLinkPresentation(status: .unconfirmed, expiresAtMs: nil)
            }
            return
        }
        googleMessagesLinkStatuses = googleMessagesLinkStatuses.mapValues { $0.expired(at: nowMs) }
    }

    func refreshGoogleMessagesLinkStatuses() async {
        guard let identity = status.identity else {
            invalidateGoogleMessagesLinkStatuses()
            return
        }
        let requestGeneration = linkStatusRequestGeneration &+ 1
        linkStatusRequestGeneration = requestGeneration
        let request = GoogleMessagesLinkStatusRequest(
            identityKey: googleMessagesLinkIdentityKey,
            rosterRevision: deviceRosterRevision,
            generation: requestGeneration,
            keysUnlocked: status.keysUnlocked
        )
        let roster = devices
        let values = await session.googleMessagesLinkStatuses(
            for: roster,
            currentDeviceID: identity.deviceId
        )
        guard request.accepts(
            identityKey: googleMessagesLinkIdentityKey,
            rosterRevision: deviceRosterRevision,
            generation: linkStatusRequestGeneration,
            keysUnlocked: status.keysUnlocked
        )
        else { return }
        googleMessagesLinkStatuses = values
    }

    private var googleMessagesLinkIdentityKey: String? {
        status.identity.map { "\($0.origin)|\($0.vaultId)|\($0.deviceId)" }
    }

    func invalidateGoogleMessagesLinkStatuses() {
        deviceRefreshGeneration &+= 1
        linkStatusRequestGeneration &+= 1
        deviceRosterRevision &+= 1
        googleMessagesLinkStatuses = [:]
    }

    func revokeDevice(_ id: String) async {
        await run(.disconnecting) { try await $0.revokeDevice(id) }
        await refreshDevices()
        await refreshDiagnosticsState()
    }

    func deleteVault() async {
        guard let vault = status.identity?.vaultId else { return }
        await prepareIdentityTeardown()
        await run(.disconnecting) { try await $0.deleteVault(vaultId: vault) }
        await finishIdentityTeardownIfGone()
        await refreshDiagnosticsState()
    }

    func prepareIdentityTeardown() async {
        clearAttachmentStorage()
        stopForegroundReachability()
        await diagnostics.wipeOnLifecycleEnd()
        await refreshDiagnosticsState()
        wakeFence.preferenceChanged()
        wakeEnrollmentBinding = nil
        let retiringRelay = relay
        relay = nil
        // Capture cleanup before the active credential can be removed; failures remain an escape hatch.
        try? await session.retireRelayWakeContexts()
        await retiringRelay?.revoke()
    }

    func finishIdentityTeardownIfGone() async {
        guard status.identity == nil else { return }
        await stopContactsForIdentityTeardown()
        relay = nil
        UserDefaults.standard.set(false, forKey: "peppy.relay-opted-in")
        UserDefaults.standard.removeObject(forKey: "peppy.relay-origin")
        relayOrigin = ""
        lastSync = nil
        lastSyncDate = nil
        devices = []
        invalidateGoogleMessagesLinkStatuses()
        serverReachability = .unknown
        clearAttachmentStorage()
    }
}
