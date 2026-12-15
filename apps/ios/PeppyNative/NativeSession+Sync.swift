import Foundation
import CryptoKit
#if canImport(PeppyBindings)
import PeppyBindings
#endif

/// What the UI may show. Opening the encrypted database does not imply the vault keys are unlocked.

extension NativeSession {
    // MARK: Sync

    /// One bounded foreground pass. Cancel the calling task to stop it.
    public func syncOnce(budget: SyncBudget = SyncBudget()) async throws -> SyncReport {
        guard let client, let record else { throw ClientError.notEnrolled }
        guard !syncing else { throw ClientError.syncInProgress }
        syncing = true
        defer { syncing = false }
        let identity = record.identity
        let started = Date()
        do {
            let server = try observedServer(identity)
            var retentionMeter = RequestMeter(limit: min(8, budget.maxRequests))
            _ = try await retentionPass(client: client, server: server, identity: identity, meter: &retentionMeter, allowReadyAdvertisement: false)
            let report = try await foregroundSync(client: client, server: server, identity: identity, budget: budget).run()
            registerDeviceHintIfContactsReady()
            _ = try await retentionPass(client: client, server: server, identity: identity, meter: &retentionMeter, allowReadyAdvertisement: true)
            refreshCount()
            await recordDiagnostic(.foregroundSync, fields: [
                .durationMs: Self.elapsedMs(since: started),
                .count: Int64(report.journaled + report.uploaded),
                .outcome: 1,
            ])
            return report
        } catch {
            let wrapped = ClientError.wrap(error)
            if wrapped == .unauthorized { await diagnosticsController?.wipeOnLifecycleEnd() }
            await recordDiagnostic(.foregroundSync, fields: [.durationMs: Self.elapsedMs(since: started), .outcome: 2])
            throw wrapped
        }
    }

    /// The only place a `ForegroundSync` is built, so every caller (message sync, contacts, wake) shares
    /// the too-large marker gate and records the same outcomes.
    func foregroundSync(
        client: NativeClient, server: ServerClient, identity: EnrollmentIdentity, budget: SyncBudget
    ) -> ForegroundSync {
        let markerStore = snapshotTooLargeStore
        let vaultID = identity.vaultId
        let build = appBuild
        let now = snapshotClock
        return ForegroundSync(
            client: client, server: server, vaultId: vaultID, budget: budget,
            shouldBeginSnapshot: { markerStore.shouldBeginSnapshot(vaultID: vaultID, build: build, now: now()) },
            didRejectSnapshotAsTooLarge: { rejection in
                markerStore.mark(vaultID: vaultID, build: build, rejection: rejection, now: now())
            },
            didBeginSnapshot: { markerStore.clear(vaultID: vaultID) }
        )
    }

    /// Rust owns the durable staging rows; this exposes only presentation-safe progress.
    public func setupProgress(snapshotRemaining: UInt64 = 0) throws -> SetupProgress? {
        guard let client else { throw ClientError.notEnrolled }
        if let progress = try client.snapshotProgress() {
            return .downloading(staged: progress.receivedRecords, expected: progress.expectedRecords)
        }
        return snapshotRemaining > 0 ? .organizing(remaining: snapshotRemaining) : nil
    }

    public func historyTooLarge() -> Bool {
        guard let record else { return false }
        return snapshotTooLargeStore.marker(for: record.identity.vaultId) != nil
    }

    /// Observes the enrolled server even while vault keys are locked. It does not open a socket or
    /// mutate local state, and shares the sync guard with full foreground passes.
    public func probeServerReachability() async throws {
        guard let record else { throw ClientError.notEnrolled }
        guard !syncing else { throw ClientError.syncInProgress }
        syncing = true
        defer { syncing = false }
        var meter = RequestMeter(limit: 1)
        do {
            try await observedServer(record.identity).probe(meter: &meter)
        } catch let error where ClientError.wrap(error) == .unauthorized {
            // A rejected credential while locked is terminal for diagnostics auto-share too.
            if self.record?.identity == record.identity { await diagnosticsController?.wipeOnLifecycleEnd() }
            throw ClientError.unauthorized
        }
    }

    public func serverReachability() -> ServerReachabilityState { reachability.state }

    /// Settings-only device status request. It is deliberately not called by sync or background work.
    public func attachmentStorageStatus() async throws -> AttachmentStorageStatusResult {
        guard client != nil, let record else { throw ClientError.notEnrolled }
        let identity = record.identity
        let request = attachmentRetentionStatusRequest()
        var meter = RequestMeter(limit: 1)
        let response = try await authenticatedServer(identity).exchange(
            request.method, request.relativePath,
            body: request.jsonBody.map { Data($0.utf8) },
            contentType: request.jsonBody == nil ? nil : "application/json",
            limit: Int(attachmentRetentionResponseReadLimitBytes()), meter: &meter
        )
        guard self.record?.identity == identity, !Task.isCancelled else { throw ClientError.canceled }
        guard let text = String(data: response.body, encoding: .utf8) else { throw ClientError.invalidResponse("retention status") }
        switch classifyDeviceRetentionAvailability(status: UInt16(clamping: response.status), responseJson: text) {
        case .unsupported: return .unsupported
        case .temporarilyUnavailable: return .temporarilyUnavailable
        case .other:
            guard response.status == request.expectedSuccessStatus,
                  response.body.count <= Int(attachmentRetentionResponseMaxBytes()) else {
                throw ClientError.server(status: response.status, code: nil)
            }
            let status = try parseAttachmentRetentionStatus(responseJson: text)
            return .available(status: status)
        }
    }

    /// Device-authenticated `GET /v1/account/access` for the enrollment the caller shows. It needs no vault
    /// keys, so it also runs on the lock screen. The raw status and body go to the shared Rust decision.
    public func accountAccessResponse(for identity: EnrollmentIdentity) async throws -> (status: UInt16, body: String) {
        guard let record, record.identity == identity else { throw ClientError.notEnrolled }
        let request = accountAccessRequest()
        var meter = RequestMeter(limit: 1)
        let response = try await authenticatedServer(identity).exchange(
            request.method, request.relativePath, limit: ServerClient.maxSmallBytes, meter: &meter
        )
        guard self.record?.identity == identity, !Task.isCancelled else { throw ClientError.canceled }
        guard let text = String(data: response.body, encoding: .utf8) else {
            throw ClientError.invalidResponse("account access")
        }
        return (UInt16(clamping: response.status), text)
    }
}
