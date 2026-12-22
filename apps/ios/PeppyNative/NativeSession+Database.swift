import Foundation
import CryptoKit
#if canImport(PeppyBindings)
import PeppyBindings
#endif

/// What the UI may show. Opening the encrypted database does not imply the vault keys are unlocked.

extension NativeSession {
    // MARK: Database and keys

    /// Opens the active enrollment's database with its Keychain key and restores stored key caches.
    @discardableResult
    public func open() throws -> SessionStatus {
        try openActive()
    }

    func openActive() throws -> SessionStatus {
        do {
            retryPendingVaultBindingCleanup()
            guard let identity = try store.activeIdentity() else {
                close()
                return status
            }
            if let open = record?.identity, open != identity { throw ClientError.identityMismatch }
            let record = try store.record(identity)
            if let client {
                try applyEpochAnchor(record.epochAnchor, to: client)
                if self.record?.epochAnchor != record.epochAnchor { status.keysUnlocked = false }
            }
            if client == nil {
                let opened = try openClient(identity)
                var openedStatus = SessionStatus(identity: identity, databaseOpen: true)
                do {
                    try applyEpochAnchor(record.epochAnchor, to: opened)
                    for (epoch, cache) in try store.keyCaches(identity, through: record.keyEpoch) {
                    do {
                        try opened.importNativeKeyCacheFromNativeStorage(bytes: cache)
                        if epoch == record.keyEpoch { openedStatus.keysUnlocked = true }
                    } catch {
                        openedStatus.rejectedKeyCaches += 1
                    }
                }
                } catch {
                    try? opened.dispose()
                    throw error
                }
                client = opened
                status = openedStatus
            }
            self.record = record
            reachability.bind(identity)
            status.role = record.role
            status.keyEpoch = record.keyEpoch
            status.ownerPromotionSupported = record.ownerPromotionSupported
            refreshCount()
            return status
        } catch {
            close()
            throw ClientError.wrap(error)
        }
    }

    /// Unlocks with the vault's existing shared passphrase. After core verification, its exact
    /// value may be saved in the native-only device binding; only opaque key caches are otherwise kept.
    ///
    /// Only this manual unlock activates the server-verified epoch of the current record (a no-op
    /// when it is already active). Import, refresh and key-cache restoration never activate an epoch.
    public func unlock(passphrase: String) throws -> SessionStatus {
        guard let client, let record else { throw ClientError.notEnrolled }
        do {
            try client.unlock(profileJson: record.profileJson, headerJson: record.headerJson, passphrase: passphrase)
            HostedProvisioningStorage.withLock {
                _ = try? VaultSecretStore(secure: store.secure).saveVerifiedBindingIfMissing(passphrase, for: record.identity)
            }
            try client.activateVerifiedEpoch(epoch: record.keyEpoch)
            let cache = try client.exportNativeKeyCacheForNativeStorage(epoch: record.keyEpoch)
            try store.saveKeyCache(cache, epoch: record.keyEpoch, for: record.identity)
        } catch {
            throw ClientError.wrap(error)
        }
        status.keysUnlocked = true
        registerDeviceHintIfContactsReady()
        refreshCount()
        return status
    }

    /// The hint is independent of the vault binding and survives reinstall. A Keychain read error
    /// never replaces an unreadable value; the device registers without a hint so contact sync
    /// can still start, only without succession.
    private func registerDeviceHintIfAvailable() throws {
        guard let client else { return }
        let hint: Data
        do {
            hint = try DeviceHintStore(secure: store.secure).readOrCreate()
        } catch ClientError.invalidResponse {
            try client.registerNoDeviceHint()
            return
        } catch {
            return
        }
        try client.registerDeviceHint(platform: "ios", hint: hint)
    }

    /// Hint registration is contact-only work: wait until the core has a usable compaction key,
    /// and never let an optional hint prevent unlocking or ordinary synchronization.
    func registerDeviceHintIfContactsReady() {
        guard let client,
              let json = try? client.contactSyncReadinessJson(),
              let data = json.data(using: .utf8),
              let object = try? JSONSerialization.jsonObject(with: data),
              let readiness = object as? [String: Any],
              readiness["contacts_ready"] as? Bool == true
        else { return }
        do {
            try registerDeviceHintIfAvailable()
        } catch {
            NSLog("Peppy device hint registration failed")
        }
    }
}
