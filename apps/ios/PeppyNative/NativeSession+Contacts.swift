import Foundation
import CryptoKit
#if canImport(PeppyBindings)
import PeppyBindings
#endif

/// What the UI may show. Opening the encrypted database does not imply the vault keys are unlocked.

extension NativeSession {
    // MARK: Contacts

    /// One bounded contact pass for foreground, change notifications and BackgroundTasks. It shares
    /// the sync guard, so it never overlaps a message sync. A background relaunch reopens the cached
    /// enrollment and key caches; locked keys (including a new epoch awaiting its passphrase) return
    /// `.needsUnlock` without capturing anything. Incoming records are applied before any permit.
    public func contactsPass(
        reason: ContactsPassReason,
        provider: any ContactsProvider,
        preferences: any ContactsPreferencesStore,
        budget: SyncBudget = SyncBudget(),
        isCancelled: @escaping @Sendable () -> Bool
    ) async throws -> ContactsSyncReport {
        let started = Date()
        do {
            let report = try await runContactsPass(reason: reason, provider: provider, preferences: preferences, budget: budget, isCancelled: isCancelled)
            await recordDiagnostic(.contactPass, fields: [.durationMs: Self.elapsedMs(since: started), .outcome: 1])
            return report
        } catch {
            if ClientError.wrap(error) == .unauthorized { await diagnosticsController?.wipeOnLifecycleEnd() }
            await recordDiagnostic(.contactPass, fields: [.durationMs: Self.elapsedMs(since: started), .outcome: 2])
            throw error
        }
    }

    private func runContactsPass(
        reason: ContactsPassReason,
        provider: any ContactsProvider,
        preferences: any ContactsPreferencesStore,
        budget: SyncBudget,
        isCancelled: @escaping @Sendable () -> Bool
    ) async throws -> ContactsSyncReport {
        let contactsEnabled = preferences.load().enabled
        if client == nil {
            if contactsEnabled { _ = try open() } else { _ = try? open() }
        }
        guard let client, let record else {
            return ContactsSyncReport(outcome: contactsEnabled ? .needsUnlock : .disabled)
        }
        guard status.keysUnlocked else {
            return ContactsSyncReport(outcome: contactsEnabled ? .needsUnlock : .disabled)
        }
        guard !syncing else { return ContactsSyncReport(outcome: .busy) }
        syncing = true
        defer { syncing = false }
        let identity = record.identity
        do {
            let server = try observedServer(identity)
            let sync = foregroundSync(client: client, server: server, identity: identity, budget: budget)
            var retentionMeter = RequestMeter(limit: min(8, budget.maxRequests))
            var retention = try await retentionPass(client: client, server: server, identity: identity, meter: &retentionMeter, allowReadyAdvertisement: false)
            var syncError: ClientError?
            // Incoming records (requests, approvals, a repair snapshot) are applied before any permit.
            do {
                let pulled = try await sync.run()
                if pulled.contactRepairRequired, pulled.repairUnavailable { syncError = .unexpected("contact repair needs a compaction-capable server") }
            } catch {
                let wrapped = ClientError.wrap(error)
                if wrapped == .canceled || wrapped == .unauthorized || wrapped == .forbidden { throw wrapped }
                syncError = wrapped // Offline is not fatal: capture stays local and uploads next time.
            }
            registerDeviceHintIfContactsReady()
            retention = try await retentionPass(client: client, server: server, identity: identity, meter: &retentionMeter, allowReadyAdvertisement: true)
            if retention == .unresolved, contactsEnabled {
                var deferred = ContactsSyncReport(outcome: .partial)
                deferred.photoWorkRemaining = true
                deferred.syncError = syncError?.userMessage
                return deferred
            }
            if !contactsEnabled {
                let coordinator = NativeContactsCoordinator(
                    client: client, deviceId: identity.deviceId, provider: provider, preferences: preferences
                )
                var report = try await coordinator.run(reason: reason, isCancelled: isCancelled)
                if syncError == nil, !isCancelled(), !Task.isCancelled {
                    do { _ = try await sync.run() } catch { syncError = ClientError.wrap(error) }
                }
                report.syncError = syncError?.userMessage
                refreshCount()
                return report
            }
            let scratch = databaseDirectory.appendingPathComponent("contact-media-tmp", isDirectory: true)
            try FileManager.default.createDirectory(at: scratch, withIntermediateDirectories: true)
            try Self.protectUntilFirstUnlock(scratch)
            let media = syncError == nil ? ContactsMediaSession(
                transfer: ContactMediaTransfer(client: client, server: try authenticatedServer(identity), scratch: scratch),
                meter: RequestMeter(limit: budget.maxRequests)
            ) : nil
            var coordinator = NativeContactsCoordinator(
                client: client, deviceId: identity.deviceId, provider: provider, preferences: preferences
            )
            coordinator.scratch = scratch
            coordinator.media = media
            var report = try await coordinator.run(reason: reason, isCancelled: isCancelled)
            retention = try await retentionPass(client: client, server: server, identity: identity, meter: &retentionMeter, allowReadyAdvertisement: false)
            if let media, retention != .unresolved, syncError == nil, !isCancelled(), !Task.isCancelled {
                // Core-created uses are registered before quota-bearing reserve and publication.
                do {
                    try await media.transfer.uploadAndRegister(meter: &media.meter, report: &media.report)
                    try await media.transfer.reclaim(meter: &media.meter, report: &media.report)
                } catch {
                    let wrapped = ClientError.wrap(error)
                    if wrapped == .canceled { throw wrapped }
                    if wrapped != .budgetExhausted { syncError = wrapped }
                }
                report.media = media.report
            }
            if syncError == nil, !isCancelled(), !Task.isCancelled {
                do {
                    _ = try await sync.run()
                    _ = try await retentionPass(client: client, server: server, identity: identity, meter: &retentionMeter, allowReadyAdvertisement: true)
                } catch {
                    let wrapped = ClientError.wrap(error)
                    if wrapped == .canceled || wrapped == .unauthorized || wrapped == .forbidden { throw wrapped }
                    syncError = wrapped
                }
            }
            if let bookId = report.bookId {
                report.remoteScanPending = (try? coordinator.hasPendingRemoteScan(bookId: bookId)) ?? report.remoteScanPending
            }
            report.syncError = syncError?.userMessage
            refreshCount()
            return report
        } catch {
            throw ClientError.wrap(error)
        }
    }

    /// Owner book summary for settings: sanitized core state plus pending owner requests.
    public func contactsOverview() throws -> ContactsOverview {
        try withContactsCoordinator { try $0.overview() }
    }

    /// Owner policy for remote edits: `auto`, `confirm` or `off`. Stored and published by the core.
    public func setContactsRemoteEdits(_ mode: String) throws -> ContactsOverview {
        try withContactsCoordinator { coordinator in
            try coordinator.setRemoteEdits(mode)
            return try coordinator.overview()
        }
    }

    /// The account (OS container) new contacts are saved to; an owner setting stored by the core.
    public func setContactsDefaultAccount(_ accountId: String) throws -> ContactsOverview {
        try withContactsCoordinator { coordinator in
            try coordinator.setDefaultAccount(accountId)
            return try coordinator.overview()
        }
    }

    /// A local, explicit owner decision. Approval does not write: the next pass takes the permit.
    public func decideContactRequest(_ requestId: String, approve: Bool, scanHold: Bool = false) throws -> ContactsOverview {
        try withContactsCoordinator { coordinator in
            try coordinator.decide(requestId, approve: approve, scanHold: scanHold)
            return try coordinator.overview()
        }
    }

    /// Publishes the owned book as retired and turns syncing off. OS contacts are untouched; enabling
    /// again starts a new book.
    public func retireContacts(preferences: any ContactsPreferencesStore) throws -> ContactsOverview {
        guard client != nil, record != nil else { throw ClientError.notEnrolled }
        guard !syncing else { throw ClientError.syncInProgress }
        return try withContactsCoordinator(preferences: preferences) { coordinator in
            try coordinator.retire()
            var prefs = preferences.load()
            prefs.enabled = false
            preferences.save(prefs)
            return try coordinator.overview()
        }
    }

    private func withContactsCoordinator<T>(
        preferences: any ContactsPreferencesStore = InMemoryContactsPreferences(),
        _ action: (NativeContactsCoordinator) throws -> T
    ) throws -> T {
        guard let client, let record else { throw ClientError.notEnrolled }
        do {
            let coordinator = NativeContactsCoordinator(
                client: client, deviceId: record.identity.deviceId, provider: NoContactsProvider(),
                preferences: preferences
            )
            return try action(coordinator)
        } catch {
            throw ClientError.wrap(error)
        }
    }

    public func conversations() throws -> [NativeConversation] {
        guard let client else { throw ClientError.notEnrolled }
        do { return try client.listConversations() } catch { throw ClientError.wrap(error) }
    }

    func retentionPass(
        client: NativeClient, server: ServerClient, identity: EnrollmentIdentity,
        meter: inout RequestMeter, allowReadyAdvertisement: Bool
    ) async throws -> AttachmentRetentionPassResult {
        let generation = attachmentRetentionHTTP.generation()
        do {
            return try await AttachmentRetentionDriver(
                client: client, server: server, state: attachmentRetentionHTTP,
                isActive: { [weak self, attachmentRetentionHTTP] in
                    guard attachmentRetentionHTTP.isCurrent(generation: generation) else { return false }
                    return await self?.record?.identity == identity
                }
            ).reconcile(meter: &meter, allowReadyAdvertisement: allowReadyAdvertisement)
        } catch {
            let wrapped = ClientError.wrap(error)
            if wrapped == .canceled || wrapped == .unauthorized || wrapped == .forbidden { throw wrapped }
            return .unresolved
        }
    }

    func authenticatedServer(_ identity: EnrollmentIdentity) throws -> ServerClient {
        try ServerClient(
            origin: ServerOrigin(canonical: identity.origin, allowLoopbackHTTP: allowLoopbackHTTP),
            token: store.token(identity), transport: transport, attachmentRetention: attachmentRetentionHTTP
        )
    }

    func observedServer(_ identity: EnrollmentIdentity) throws -> ServerClient {
        let binding = ServerReachabilityBinding(identity: identity)
        let generation = reachability.generation
        let reachability = reachability
        return ServerClient(
            origin: try ServerOrigin(canonical: identity.origin, allowLoopbackHTTP: allowLoopbackHTTP),
            token: try store.token(identity), transport: transport,
            observeResponse: { state in
                reachability.record(state, binding: binding, generation: generation)
            }, attachmentRetention: attachmentRetentionHTTP
        )
    }

    public func setDiagnosticsController(_ controller: DiagnosticsController?) {
        self.diagnosticsController = controller
    }

    /// The enrolled origin and device bearer that the Hosted auto-share grant needs. Nil when not enrolled.
    public func activeDiagnosticsEnrolledContext() -> DiagnosticsEnrolledContext? {
        guard let identity = record?.identity ?? (try? store.activeIdentity()),
              let bearer = try? store.token(identity),
              !bearer.isEmpty
        else { return nil }
        return DiagnosticsEnrolledContext(origin: identity.origin, deviceBearer: bearer)
    }

    /// Numeric, opt-in events only: no identifiers, URLs or user data.
    func recordDiagnostic(_ event: DiagnosticEvent, fields: [DiagnosticField: Int64]) async {
        guard let recorder = diagnosticsController?.recorder else { return }
        try? await recorder.record(event: event.rawValue, fields: fields)
    }

    static func elapsedMs(since started: Date) -> Int64 {
        Int64(Date().timeIntervalSince(started) * 1000)
    }

    /// Releases the client. Nothing on disk or in the Keychain changes.
    public func close() {
        try? client?.dispose()
        client = nil
        record = nil
        status = SessionStatus()
        reachability.bind(nil)
        attachmentRetentionHTTP.reset()
    }

    func refreshCount() {
        status.conversations = try? client?.listConversations().count
    }

    private func databaseURL(_ identity: EnrollmentIdentity) -> URL {
        databaseDirectory.appendingPathComponent("\(identity.vaultId)-\(identity.deviceId).sqlcipher")
    }

    func databaseExists(_ identity: EnrollmentIdentity) -> Bool {
        FileManager.default.fileExists(atPath: databaseURL(identity).path)
    }

    /// Background passes run while the device is locked after its first unlock, so the database,
    /// its sidecars and media must use `completeUntilFirstUserAuthentication`. New files inherit the
    /// directory's class; existing ones are set explicitly. A no-op off iOS.
    static func protectUntilFirstUnlock(_ directory: URL) throws {
        #if os(iOS)
        let attributes: [FileAttributeKey: Any] = [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        let manager = FileManager.default
        try manager.setAttributes(attributes, ofItemAtPath: directory.path)
        guard let items = manager.enumerator(at: directory, includingPropertiesForKeys: nil) else { return }
        for case let item as URL in items {
            try manager.setAttributes(attributes, ofItemAtPath: item.path)
        }
        #endif
    }

    /// Fails closed when this identity's database was created before but is gone, or when a
    /// database file exists without its key; neither is ever replaced by a fresh database.
    /// Sets a credential's epoch anchor. The core refuses a lower floor or a different fingerprint at the same floor.
    func applyEpochAnchor(_ anchor: EpochAnchor?, to client: NativeClient) throws {
        guard let anchor else { return }
        do {
            try client.setEpochAnchor(floor: anchor.epochFloor, fingerprint: anchor.profileFingerprint)
        } catch {
            throw ClientError.wrap(error)
        }
    }

    func openClient(_ identity: EnrollmentIdentity) throws -> NativeClient {
        let exists = databaseExists(identity)
        if try store.databaseWasCreated(identity), !exists { throw ClientError.localDatabaseMissing }
        var key = try store.databaseKey(identity, mayCreate: !exists)
        defer { key.resetBytes(in: 0..<key.count) }
        do {
            try FileManager.default.createDirectory(at: databaseDirectory, withIntermediateDirectories: true)
            var directory = databaseDirectory
            var values = URLResourceValues()
            // The database key is device-only, so a backed-up copy of the database could never be opened.
            values.isExcludedFromBackup = true
            try directory.setResourceValues(values)
            try Self.protectUntilFirstUnlock(databaseDirectory)
            let opened = try openNativeClient(config: NativeOpenConfig(
                databasePath: databaseURL(identity).path, vaultId: identity.vaultId, deviceId: identity.deviceId, databaseKey: key
            ))
            do {
                // Pending portable imports must also fence verified phrase/handoff installs.
                try applyEpochAnchor(try store.recordIfPresent(identity)?.epochAnchor, to: opened)
                // SQLCipher creates its -wal/-shm sidecars and media directories on open.
                try Self.protectUntilFirstUnlock(databaseDirectory)
                try store.markDatabaseCreated(identity)
                return opened
            } catch {
                try? opened.dispose()
                throw error
            }
        } catch {
            throw ClientError.wrap(error)
        }
    }
}
