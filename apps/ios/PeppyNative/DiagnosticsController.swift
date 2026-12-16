import Darwin
import Foundation

public struct DiagnosticsStateSnapshot: Equatable, Sendable {
    public var retainedBytes: Int
    public var limitBytes: Int
    public var droppedEvents: Int
    public var storageError: Bool
    public var canSendReport: Bool
    public var ingestHost: String?
    public var canAutoShare: Bool
    public var autoShareEnabled: Bool
    public var autoShareExpiresAtMs: Int64?
    /// Unix epoch milliseconds of the oldest retained record. Nil unless the range is accurately anchored.
    public var oldestEventAtMs: Int64?
    /// Unix epoch milliseconds of the newest retained record. Nil unless the range is accurately anchored.
    public var newestEventAtMs: Int64?

    public init(
        retainedBytes: Int,
        limitBytes: Int,
        droppedEvents: Int,
        storageError: Bool,
        canSendReport: Bool,
        ingestHost: String?,
        canAutoShare: Bool,
        autoShareEnabled: Bool,
        autoShareExpiresAtMs: Int64?,
        oldestEventAtMs: Int64? = nil,
        newestEventAtMs: Int64? = nil
    ) {
        self.retainedBytes = retainedBytes
        self.limitBytes = limitBytes
        self.droppedEvents = droppedEvents
        self.storageError = storageError
        self.canSendReport = canSendReport
        self.ingestHost = ingestHost
        self.canAutoShare = canAutoShare
        self.autoShareEnabled = autoShareEnabled
        self.autoShareExpiresAtMs = autoShareExpiresAtMs
        self.oldestEventAtMs = oldestEventAtMs
        self.newestEventAtMs = newestEventAtMs
    }
}

public struct DiagnosticsReportOutcome: Equatable, Sendable {
    public let reportId: String
    public let receivedEvents: Int
    /// The feedback form, with the report reference in the fragment only when the id is well formed. Otherwise the bare URL.
    public let feedbackURL: URL

    private static let feedbackBaseURL = URL(string: "https://peppy.pro/feedback")!
    private static let validReportIdPattern = "^PEPPY-[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{8}$"

    public init(reportId: String, receivedEvents: Int) {
        self.reportId = reportId
        self.receivedEvents = receivedEvents
        let isValid = reportId.range(of: Self.validReportIdPattern, options: .regularExpression) != nil
        feedbackURL = isValid ? URL(string: "\(Self.feedbackBaseURL.absoluteString)#report=\(reportId)") ?? Self.feedbackBaseURL : Self.feedbackBaseURL
    }
}

public enum DiagnosticsControllerError: Error, Equatable, Sendable {
    case emptyLog, missingIngestUrl, notHosted, uploadFailed, autoShareFailed, storageFailed
}

public struct DiagnosticsEnrolledContext: Equatable, Sendable {
    public let origin: String
    public let deviceBearer: String

    public init(origin: String, deviceBearer: String) {
        self.origin = origin
        self.deviceBearer = deviceBearer
    }
}

/// Stream ids whose auto-share was revoked but could not be fully removed. Fails closed: unreadable state counts as revoked.
protocol DiagnosticsRevocationStore: Sendable {
    func isRevoked(_ streamId: String) -> Bool
    func markRevoked(_ streamId: String) -> Bool
}

/// Lives beside the `diagnostics` directory, so it stays writable when that directory cannot be cleaned up.
/// Fails closed: a malformed or unreadable list counts as revoked and is never overwritten.
struct FileDiagnosticsRevocationStore: DiagnosticsRevocationStore {
    private let url: URL
    private let renameAtomically: @Sendable (URL, URL) throws -> Void

    /// Replaces the target in one step. The default is POSIX `rename`, which never falls back to a copy.
    init(
        diagnosticsDirectory: URL,
        renameAtomically: @escaping @Sendable (URL, URL) throws -> Void = { source, destination in
            guard Darwin.rename(source.path, destination.path) == 0 else {
                throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
            }
        }
    ) {
        url = diagnosticsDirectory.deletingLastPathComponent().appendingPathComponent("diagnostics-revoked-streams")
        self.renameAtomically = renameAtomically
    }

    func isRevoked(_ streamId: String) -> Bool {
        switch load() {
        case .absent: return false
        case let .entries(entries): return entries.contains(streamId)
        case .malformed: return true
        }
    }

    func markRevoked(_ streamId: String) -> Bool {
        guard isValidStreamId(streamId) else { return false }
        var entries: [String]
        switch load() {
        case .absent: entries = []
        case let .entries(existing): entries = existing
        case .malformed: return false
        }
        if !entries.contains(streamId) { entries.append(streamId) }

        let temporary = url.appendingPathExtension("tmp")
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? FileManager.default.removeItem(at: temporary)
            guard FileManager.default.createFile(atPath: temporary.path, contents: nil, attributes: [.posixPermissions: 0o600]) else {
                throw CocoaError(.fileWriteUnknown)
            }
            let handle = try FileHandle(forWritingTo: temporary)
            do {
                try handle.write(contentsOf: Data(entries.map { $0 + "\n" }.joined().utf8))
                try handle.synchronize()
                try handle.close()
            } catch {
                try? handle.close()
                throw error
            }
            try renameAtomically(temporary, url)
            return true
        } catch {
            try? FileManager.default.removeItem(at: temporary)
            return false
        }
    }

    private enum Load {
        case absent, entries([String]), malformed
    }

    /// A missing file is an empty list. Any other read error counts as malformed.
    private func load() -> Load {
        let data: Data
        do {
            data = try Data(contentsOf: url)
        } catch {
            return isMissingFile(error) ? .absent : .malformed
        }
        guard let entries = Self.parse(data) else { return .malformed }
        return .entries(entries)
    }

    /// Otherwise the text must be valid UTF-8 ending in a newline, with every line a valid stream id. Empty data is
    /// malformed, not an empty list: `markRevoked` never writes an empty file, so an existing one is truncated and fails closed.
    private static func parse(_ data: Data) -> [String]? {
        guard !data.isEmpty else { return nil }
        guard let text = String(data: data, encoding: .utf8), text.hasSuffix("\n") else { return nil }
        let lines = text.dropLast().split(separator: "\n", omittingEmptySubsequences: false)
        guard lines.allSatisfy({ isValidStreamId($0) }) else { return nil }
        return lines.map(String.init)
    }
}

/// Stream ids are 1 to 64 ASCII characters from `A-Za-z0-9_.:/-`.
private func isValidStreamId<S: StringProtocol>(_ value: S) -> Bool {
    let bytes = value.utf8
    guard (1...64).contains(bytes.count) else { return false }
    return bytes.allSatisfy { byte in
        switch byte {
        case UInt8(ascii: "a")...UInt8(ascii: "z"), UInt8(ascii: "A")...UInt8(ascii: "Z"), UInt8(ascii: "0")...UInt8(ascii: "9"),
             UInt8(ascii: "_"), UInt8(ascii: "."), UInt8(ascii: ":"), UInt8(ascii: "/"), UInt8(ascii: "-"):
            return true
        default:
            return false
        }
    }
}

/// Only `ENOENT` and Cocoa's no-such-file read error mean the file is absent. Any other error is not absence.
private func isMissingFile(_ error: Error) -> Bool {
    let nsError = error as NSError
    if nsError.domain == NSCocoaErrorDomain { return nsError.code == NSFileReadNoSuchFileError }
    return nsError.domain == NSPOSIXErrorDomain && nsError.code == Int(ENOENT)
}

/// The `auto_share_stream` sentinel. Anything but a valid id or a clean absence is unreadable, which fails closed.
private enum AutoShareStream: Equatable {
    case absent, present(String), unreadable
}

/// How a revoke ended. `superseded` means the target grant no longer owns the stored Auto-share, so nothing was touched.
private enum RevokeOutcome: Equatable {
    case revoked, failedCleanup, superseded
}

/// A failed durable cleanup awaiting retry. `streamId` is nil when the failing grant's stream could not be read.
private struct PendingRevokeCleanup: Equatable {
    let streamId: String?
    let generation: Int
}

/// What `reconcileAutoShare` decided under the generation lock. Its log calls run afterwards, guarded by the generation it decided at.
private enum ReconcileDecision {
    case discardInvalid(grant: AutoShareGrant, epoch: Int)
    case restore(grant: AutoShareGrant, epoch: Int)
    case disarmed(epoch: Int)
}

private struct AutoShareGrant: Codable, Equatable, Sendable {
    let grantToken: String
    let expiresAtMs: Int64
    let streamId: String
    let ingestUrl: String
}

private struct GrantResponse: Decodable {
    let grantToken: String
    let expiresAt: Int64
    let ingestUrl: String
}

private struct ValidatedIngest {
    let base: String
    let host: String
}

/// Owns the local recorder, one-time reports and optional 7-day Hosted Auto-share.
public actor DiagnosticsController {
    private static let grantAccount = "diagnostics-auto-share-v1"
    private static let grantPath = "/hosted/v1/diagnostics/grant"
    private static let responseLimitBytes = 64 * 1024
    /// Seven-day grant lifetime plus five minutes of clock-skew slack.
    private static let grantMaxLifetimeMs: Int64 = (604_800 + 300) * 1_000
    /// Record ceiling for one report, including the state line. Keeps OTLP JSON well under the serializer's 4 MiB cap.
    private static let reportLineLimit = 3_500
    private static let reportRawBudgetBytes = 384 * 1024
    private static let sessionStartPrefix = "event=31 "
    private static let maxBackoffExponent = 4
    private static let maxBackoffMs = 15 * 60_000
    private static let baseBackoffMs = 60_000
    /// Longest sleep for the expiry watcher, so it re-checks at least once a minute.
    private static let expiryWatchMaxSleepMs: Int64 = 60_000

    private let directory: URL
    private let log: DiagnosticsLog
    private let transport: any HTTPTransport
    private let secureStore: any SecureStore
    private let appVersion: String
    private let environment: String
    private let configuredIngest: ValidatedIngest?
    private let enrolledContextProvider: (@Sendable () async -> DiagnosticsEnrolledContext?)?
    private let now: @Sendable () -> Date
    private let revocationStore: any DiagnosticsRevocationStore

    private var activeGrant: AutoShareGrant?
    /// Set when a durable step of a revoke failed. Restoring the Keychain grant is blocked until a retry succeeds.
    /// Set when a revoke, clear or rollback could not delete its own grant. Names that grant's stream and the generation
    /// that failed, so a retry never deletes storage a newer grant now owns.
    private var pendingRevokeCleanup: PendingRevokeCleanup?
    /// Expires the active grant locally, without the network.
    private var expiryTask: Task<Void, Never>?
    /// The stream whose expiry `expiryTask` watches, so a repeat schedule for the same grant is a no-op.
    private var watchedExpiryStreamId: String?
    /// Notified with a fresh snapshot when the controller ends Auto-share by itself, such as at grant expiry.
    private var stateObserver: (@Sendable (DiagnosticsStateSnapshot) async -> Void)?
    /// Test suspension points at mint and flush boundaries. Nil in production.
    private var afterMintClearSpool: (@Sendable () async -> Void)?
    private var afterMintCommit: (@Sendable () async -> Void)?
    private var afterFlushPeek: (@Sendable () async -> Void)?
    private var afterReportRead: (@Sendable () async -> Void)?
    private var afterHydrate: (@Sendable () async -> Void)?
    private var afterRevokeDurableWrites: (@Sendable () async -> Void)?
    /// Reports each expiry-watcher check, with whether the grant was past expiry at that check. Kept across checks.
    private var onExpiryWatchCheck: (@Sendable (Bool) async -> Void)?
    /// One-shot reconcile boundaries: just before the reconcile takes the generation lock, and just after it releases the lock.
    private var beforeReconcileLock: (@Sendable () async -> Void)?
    private var afterReconcileLock: (@Sendable () async -> Void)?
    /// Set when `wipeOnDeviceRemoval` could not delete records or consent. Surfaces as `storageError`; the next removal retries.
    private var pendingDeviceWipe = false
    private var deviceWipeInProgress = false
    private var deviceWipeMarker: URL {
        directory.deletingLastPathComponent().appendingPathComponent("diagnostics-wipe-pending")
    }
    private var isFlushing = false
    private var consecutiveFailures = 0
    private var nextAllowedFlushMs: Int64 = 0

    public init(
        directory: URL = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("diagnostics"),
        log: DiagnosticsLog? = nil,
        transport: any HTTPTransport = URLSessionTransport(),
        secureStore: any SecureStore = KeychainSecureStore(),
        appVersion: String = "0.1",
        environment: String = "production",
        configuredIngestUrl: String? = nil,
        enrolledContextProvider: (@Sendable () async -> DiagnosticsEnrolledContext?)? = nil,
        now: @Sendable @escaping () -> Date = Date.init
    ) {
        self.directory = directory
        self.log = log ?? DiagnosticsLog(directory: directory, appVersion: appVersion)
        self.transport = transport
        self.secureStore = secureStore
        self.appVersion = appVersion
        self.environment = environment
        self.configuredIngest = Self.validateIngest(configuredIngestUrl)
        self.enrolledContextProvider = enrolledContextProvider
        self.now = now
        self.revocationStore = FileDiagnosticsRevocationStore(diagnosticsDirectory: directory)
    }

    deinit {
        expiryTask?.cancel()
    }

    /// The shared recorder. Sync, wake and auth hooks write numeric events into this same log.
    public nonisolated var recorder: DiagnosticsLog { log }

    public func setStateObserver(_ observer: (@Sendable (DiagnosticsStateSnapshot) async -> Void)?) {
        stateObserver = observer
    }

    /// Deterministic suspension points for regression tests. Each boundary suspension hook fires once and clears itself,
    /// so a hook that calls back into the controller cannot re-trigger itself; `onExpiryWatchCheck` stays registered
    /// across watcher checks until replaced or cleared.
    func setTestHooks(
        afterMintClearSpool: (@Sendable () async -> Void)? = nil,
        afterMintCommit: (@Sendable () async -> Void)? = nil,
        afterFlushPeek: (@Sendable () async -> Void)? = nil,
        afterReportRead: (@Sendable () async -> Void)? = nil,
        afterHydrate: (@Sendable () async -> Void)? = nil,
        afterRevokeDurableWrites: (@Sendable () async -> Void)? = nil,
        onExpiryWatchCheck: (@Sendable (Bool) async -> Void)? = nil,
        beforeReconcileLock: (@Sendable () async -> Void)? = nil,
        afterReconcileLock: (@Sendable () async -> Void)? = nil
    ) {
        self.onExpiryWatchCheck = onExpiryWatchCheck
        self.beforeReconcileLock = beforeReconcileLock
        self.afterReconcileLock = afterReconcileLock
        self.afterMintClearSpool = afterMintClearSpool
        self.afterMintCommit = afterMintCommit
        self.afterFlushPeek = afterFlushPeek
        self.afterReportRead = afterReportRead
        self.afterHydrate = afterHydrate
        self.afterRevokeDurableWrites = afterRevokeDurableWrites
    }

    // MARK: - State

    /// Reconciles the Keychain grant and the local preference with the recorder. Safe to call repeatedly.
    public func hydrate() async {
        if pendingDeviceWipe || FileManager.default.fileExists(atPath: deviceWipeMarker.path) {
            pendingDeviceWipe = true
            await log.setWipePending(true)
            if !FileManager.default.fileExists(atPath: deviceWipeMarker.path) {
                do {
                    try FileManager.default.createDirectory(at: deviceWipeMarker.deletingLastPathComponent(), withIntermediateDirectories: true)
                    try Data("pending".utf8).write(to: deviceWipeMarker, options: .atomic)
                } catch {
                    // Still attempt every cleanup; the missing marker keeps the wipe pending.
                }
            }
            await completeDeviceWipe()
            guard !pendingDeviceWipe else { return }
        }
        await reconcileAutoShare()
        if let hook = afterHydrate {
            afterHydrate = nil
            await hook()
        }
    }

    private func reconcileAutoShare() async {
        let context = await enrolledContextProvider?()
        if let hook = beforeReconcileLock {
            beforeReconcileLock = nil
            await hook()
        }
        // Every storage read and write here happens in one generation-locked step, so no commit can land in the middle.
        let decision: ReconcileDecision = log.withGenerationLock { generation in
            if let pending = pendingRevokeCleanup {
                retryPendingGrantCleanup(pending, generation: generation)
            }
            if let grant = restoredGrant(currentGeneration: generation) {
                guard context?.origin == HostedAccountClient.productionOrigin,
                      context?.deviceBearer.isEmpty == false,
                      let ingest = Self.validateIngest(grant.ingestUrl),
                      isGrantAcceptable(expiresAtMs: grant.expiresAtMs, ingest: ingest)
                else {
                    return .discardInvalid(grant: grant, epoch: generation)
                }
                activeGrant = grant
                return .restore(grant: grant, epoch: generation)
            }
            activeGrant = nil
            cancelExpiryWatch()
            // A legacy "1" with no sentinel is ambiguous consent evidence: fail closed and discard any grant.
            if readPreference() == "1", readAutoShareStreamState() == .absent {
                _ = deleteGrantIfPresent()
            }
            _ = clearDisarmedResidue(generation: generation)
            return .disarmed(epoch: generation)
        }
        if let hook = afterReconcileLock {
            afterReconcileLock = nil
            await hook()
        }
        switch decision {
        case let .discardInvalid(grant, epoch):
            // Discarding an expired or unacceptable grant must not void an enable that is running this hydrate.
            await revokeAutoShare(forGrant: grant, bumpEpoch: false, expectedEpoch: epoch)
        case let .restore(grant, epoch):
            guard (try? await log.setEnabled(true, generation: epoch)) == true else { return }
            // Arm only if nothing was revoked or enabled while the log was being enabled.
            guard await enrolledContextProvider?() == context,
                  log.currentGeneration() == epoch, activeGrant == grant, await log.activateAutoShare(generation: epoch) else { return }
            scheduleExpiryWatch(for: grant)
        case let .disarmed(epoch):
            await log.deactivateAutoShare(forGenerationAtMost: epoch)
        }
    }

    public func state() async -> DiagnosticsStateSnapshot {
        await hydrate()
        await enforceExpiryIfDue()
        return await currentStateSnapshot()
    }

    private func currentStateSnapshot() async -> DiagnosticsStateSnapshot {
        let context = await enrolledContextProvider?()
        let ingest = configuredIngest
        let retainedBytes = await log.retainedBytes()
        let droppedEvents = await log.droppedEvents
        let logStorageError = await log.storageError
        let storageError = logStorageError || pendingDeviceWipe
        let timing = await log.timingBounds()
        return DiagnosticsStateSnapshot(
            retainedBytes: retainedBytes,
            limitBytes: DiagnosticsLog.fileLimit * 2,
            droppedEvents: droppedEvents,
            storageError: storageError,
            canSendReport: ingest != nil,
            ingestHost: ingest?.host,
            canAutoShare: ingest != nil && context?.origin == HostedAccountClient.productionOrigin,
            autoShareEnabled: activeGrant != nil,
            autoShareExpiresAtMs: activeGrant?.expiresAtMs,
            oldestEventAtMs: timing.oldestMs,
            newestEventAtMs: timing.newestMs
        )
    }

    public func exportFile() async throws -> URL {
        await hydrate()
        guard !pendingDeviceWipe else { throw DiagnosticsControllerError.storageFailed }
        return try await log.exportFile()
    }

    // MARK: - Reports

    /// Reports always go to the configured ingest, never to a grant's URL.
    public func sendReport(category: DiagnosticReportCategory) async throws -> DiagnosticsReportOutcome {
        await hydrate()
        guard !pendingDeviceWipe else { throw DiagnosticsControllerError.storageFailed }
        guard let ingest = configuredIngest else { throw DiagnosticsControllerError.missingIngestUrl }
        let epoch = log.currentGeneration()
        guard await log.retainedBytes() > 0 else { throw DiagnosticsControllerError.emptyLog }
        let lines = await log.retainedLines()
        guard !lines.isEmpty else { throw DiagnosticsControllerError.emptyLog }
        if let hook = afterReportRead {
            afterReportRead = nil
            await hook()
        }
        let stateLine = await log.stateLine()
        guard log.currentGeneration() == epoch, !pendingDeviceWipe else { throw DiagnosticsControllerError.storageFailed }
        let reportId = DiagnosticsOtlpSerializer.generateReportId()
        let payload: BoundedOtlpPayload
        do {
            payload = try DiagnosticsOtlpSerializer.serializeBoundedGzipped(
                lines: Self.boundedReportLines(lines, stateLine: stateLine),
                appVersion: appVersion,
                environment: environment,
                kind: .report(id: reportId, category: category),
                nowEpochNanos: currentNanos()
            )
        } catch {
            throw DiagnosticsControllerError.uploadFailed
        }
        guard let url = URL(string: ingest.base + "/report/v1/logs") else { throw DiagnosticsControllerError.uploadFailed }
        let response: HTTPResponse
        do {
            response = try await post(url, headers: ["Content-Type": "application/json", "Content-Encoding": "gzip"], body: payload.gzippedBody)
        } catch {
            throw DiagnosticsControllerError.uploadFailed
        }
        guard (200..<300).contains(response.status) else { throw DiagnosticsControllerError.uploadFailed }
        return DiagnosticsReportOutcome(reportId: reportId, receivedEvents: payload.emittedEvents)
    }

    /// Reserves the state line and each session's latest `session_start` anchor, even when older than the tail,
    /// then fills the rest of one combined record and raw-byte budget with the newest lines. Retained order is preserved.
    private static func boundedReportLines(_ lines: [String], stateLine: String) -> [String] {
        var latestAnchor: [String: Int] = [:]
        for (index, line) in lines.enumerated() where line.hasPrefix(sessionStartPrefix) {
            latestAnchor[sessionToken(of: line)] = index
        }
        var keep = Set<Int>()
        var recordsLeft = reportLineLimit - 1
        var bytesLeft = reportRawBudgetBytes - stateLine.utf8.count - 1
        for index in latestAnchor.values.sorted(by: >) where recordsLeft > 0 {
            let size = lines[index].utf8.count + 1
            guard size <= bytesLeft else { continue }
            keep.insert(index)
            recordsLeft -= 1
            bytesLeft -= size
        }
        for index in lines.indices.reversed() where !keep.contains(index) {
            let size = lines[index].utf8.count + 1
            guard recordsLeft > 0, size <= bytesLeft else { break }
            keep.insert(index)
            recordsLeft -= 1
            bytesLeft -= size
        }
        return [stateLine] + lines.indices.filter { keep.contains($0) }.map { lines[$0] }
    }

    private static func sessionToken(of line: String) -> String {
        line.split(separator: " ").first { $0.hasPrefix("session=") }.map(String.init) ?? ""
    }

    // MARK: - Auto-share

    public func setAutoShare(_ enabled: Bool) async throws -> DiagnosticsStateSnapshot {
        let epoch = log.advanceGeneration()
        await hydrate()
        guard !pendingDeviceWipe else { throw DiagnosticsControllerError.storageFailed }
        if enabled {
            // A revoke, clear or wipe that landed during hydration wins over this enable.
            guard log.currentGeneration() == epoch else { return await state() }
            try await mintGrant(epoch: epoch)
        } else {
            // Turning Auto-share off clears only grant residue. Recording is never stopped.
            if activeGrant != nil {
                guard await revokeAutoShare() != .failedCleanup else { throw DiagnosticsControllerError.storageFailed }
            } else {
                guard await disarmResidueAsNewGeneration() else { throw DiagnosticsControllerError.storageFailed }
            }
            consecutiveFailures = 0
            nextAllowedFlushMs = 0
        }
        return await state()
    }

    /// Removes retained records, ends Auto-share and discards pending records. Recording continues afterwards.
    public func clearLogs() async throws -> DiagnosticsStateSnapshot {
        _ = log.advanceGeneration()
        await hydrate()
        guard !pendingDeviceWipe else { throw DiagnosticsControllerError.storageFailed }
        if activeGrant != nil {
            guard await revokeAutoShare() != .failedCleanup else { throw DiagnosticsControllerError.storageFailed }
        } else if hasGrantResidue() {
            guard await disarmResidueAsNewGeneration() else { throw DiagnosticsControllerError.storageFailed }
        }
        try await log.clear()
        try removePreferenceIfPresent()
        return await state()
    }

    /// Sign-out or any account change that keeps the device enrolled: ends Auto-share and keeps retained records.
    public func wipeOnLifecycleEnd() async {
        _ = log.advanceGeneration()
        await hydrate()
        if activeGrant != nil {
            _ = await revokeAutoShare()
        } else if hasGrantResidue() {
            _ = await disarmResidueAsNewGeneration()
        }
        await stateObserver?(await currentStateSnapshot())
    }

    /// Destructive removal: device revocation, vault replacement or account deletion. Ends Auto-share, deletes retained
    /// records, the spool and consent, and fences in-flight writes. The revocation ledger is kept so old streams stay revoked.
    /// Never throws: a failed step is recorded in `pendingDeviceWipe`, retried on the next hydrate, and surfaced as
    /// `storageError`. The state observer is notified on every path, so the revocation is broadcast even when a step failed.
    public func wipeOnDeviceRemoval() async {
        _ = log.advanceGeneration()
        pendingDeviceWipe = true
        await log.setWipePending(true)
        do {
            try FileManager.default.createDirectory(at: deviceWipeMarker.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data("pending".utf8).write(to: deviceWipeMarker, options: .atomic)
        } catch {
            // Still revoke and delete what we can. A missing marker keeps recording blocked.
        }
        await completeDeviceWipe()
        await stateObserver?(await currentStateSnapshot())
    }

    private func completeDeviceWipe() async {
        guard !deviceWipeInProgress else { return }
        deviceWipeInProgress = true
        defer { deviceWipeInProgress = false }
        pendingDeviceWipe = true
        await log.setWipePending(true)
        var removalComplete = true
        if activeGrant != nil {
            if await revokeAutoShare() == .failedCleanup { removalComplete = false }
        } else if hasGrantResidue() {
            if !(await disarmResidueAsNewGeneration()) { removalComplete = false }
        }
        removalComplete = await removeRecordsAndConsent() && removalComplete
        if removalComplete && (try? Data(contentsOf: deviceWipeMarker)) == Data("pending".utf8) {
            do { try FileManager.default.removeItem(at: deviceWipeMarker) } catch { removalComplete = false }
        } else {
            removalComplete = false
        }
        pendingDeviceWipe = !removalComplete
        if removalComplete { await log.setWipePending(false) }
    }

    /// Deletes retained records and the consent preference. Returns false when either step failed.
    private func removeRecordsAndConsent() async -> Bool {
        var removed = true
        do { try await log.clear() } catch { removed = false }
        do { try removePreferenceIfPresent() } catch { removed = false }
        return removed
    }

    /// Drains one spool batch when due. Failed uploads wait for the next call; they never loop immediately.
    public func flushSpoolIfDue() async {
        await hydrate()
        guard !pendingDeviceWipe,
              let context = await enrolledContextProvider?(),
              context.origin == HostedAccountClient.productionOrigin,
              !context.deviceBearer.isEmpty else { return }
        guard !isFlushing else { return }
        isFlushing = true
        defer { isFlushing = false }

        guard let grant = activeGrant else { return }
        let nowMs = currentMilliseconds()
        if nowMs >= grant.expiresAtMs {
            await enforceExpiryIfDue(forGrant: grant)
            return
        }
        guard nowMs >= nextAllowedFlushMs else { return }
        // Epoch and grant are captured before the peek, so a revoke that lands during it is detected.
        let epoch = log.currentGeneration()
        let batch = await log.peekSpoolBatch()
        if let hook = afterFlushPeek {
            afterFlushPeek = nil
            await hook()
        }
        guard log.currentGeneration() == epoch, activeGrant == grant, currentMilliseconds() < grant.expiresAtMs else {
            await enforceExpiryIfDue(forGrant: grant)
            return
        }
        // Continuous uploads go to the grant's own base, which keeps any same-origin path prefix.
        guard !batch.isEmpty, let url = URL(string: grant.ingestUrl + "/v1/logs") else { return }

        let payload: BoundedOtlpPayload
        do {
            payload = try DiagnosticsOtlpSerializer.serializeBoundedGzipped(
                lines: batch,
                appVersion: appVersion,
                environment: environment,
                kind: .continuous(streamId: grant.streamId),
                nowEpochNanos: currentNanos()
            )
        } catch {
            // Deterministic serialization failure: drop the batch so it cannot loop.
            await log.acknowledgeSpoolBatch(count: batch.count)
            return
        }
        if payload.emittedEvents == 0, payload.consumedLines > 0 {
            // Nothing in this prefix can be represented, such as one record over the body cap. Drop it so it cannot wedge the spool.
            await log.acknowledgeSpoolBatch(count: payload.consumedLines)
            return
        }

        // Serialization is synchronous, but the clock can still cross expiry while the body is built: expire before any request.
        guard log.currentGeneration() == epoch, currentMilliseconds() < grant.expiresAtMs,
              let currentContext = await enrolledContextProvider?(),
              currentContext == context else {
            await enforceExpiryIfDue(forGrant: grant)
            return
        }
        guard log.currentGeneration() == epoch, activeGrant == grant,
              currentMilliseconds() < grant.expiresAtMs, !pendingDeviceWipe else { return }

        let status: Int?
        do {
            let response = try await post(url, headers: [
                "Authorization": "Bearer \(grant.grantToken)",
                "Content-Type": "application/json",
                "Content-Encoding": "gzip",
            ], body: payload.gzippedBody)
            status = response.status
        } catch {
            status = nil
        }
        // A response that arrives after expiry expires the grant and is not acknowledged, so it cannot count as success.
        guard log.currentGeneration() == epoch, activeGrant == grant, currentMilliseconds() < grant.expiresAtMs else {
            await enforceExpiryIfDue(forGrant: grant)
            return
        }

        switch status {
        case let code? where (200..<300).contains(code):
            await log.acknowledgeSpoolBatch(count: payload.consumedLines)
            consecutiveFailures = 0
            nextAllowedFlushMs = 0
        case 401?, 403?:
            _ = await revokeAutoShare(forGrant: grant)
        case let code? where (400..<500).contains(code):
            await log.acknowledgeSpoolBatch(count: payload.consumedLines)
        default:
            consecutiveFailures += 1
            let exponent = min(consecutiveFailures - 1, Self.maxBackoffExponent)
            let delayMs = min(Self.maxBackoffMs, Self.baseBackoffMs * (1 << exponent))
            nextAllowedFlushMs = currentMilliseconds() + Int64(delayMs)
        }
    }

    // MARK: - Grant lifecycle

    /// Returns without persisting anything when a revoke overtook the mint.
    private func mintGrant(epoch: Int) async throws {
        guard let context = await enrolledContextProvider?(),
              context.origin == HostedAccountClient.productionOrigin,
              !context.deviceBearer.isEmpty
        else { throw DiagnosticsControllerError.notHosted }
        guard let grantURL = URL(string: HostedAccountClient.productionOrigin + Self.grantPath) else {
            throw DiagnosticsControllerError.autoShareFailed
        }

        let response: HTTPResponse
        do {
            response = try await post(grantURL, headers: [
                "Authorization": "Bearer \(context.deviceBearer)",
                "Content-Type": "application/json",
                "Accept": "application/json",
            ], body: Data("{\"project\":\"peppy\"}".utf8))
        } catch {
            throw DiagnosticsControllerError.autoShareFailed
        }
        // A revoke or enable during the request makes this mint stale, so it stops before touching the log.
        guard log.currentGeneration() == epoch else { return }
        guard response.status == 200,
              let decoded = try? Self.decodeGrant(response.body),
              !decoded.grantToken.isEmpty,
              let ingest = Self.validateIngest(decoded.ingestUrl)
        else { throw DiagnosticsControllerError.autoShareFailed }
        let (expiresAtMs, overflow) = decoded.expiresAt.multipliedReportingOverflow(by: 1000)
        guard !overflow, isGrantAcceptable(expiresAtMs: expiresAtMs, ingest: ingest) else {
            throw DiagnosticsControllerError.autoShareFailed
        }
        let grant = AutoShareGrant(
            grantToken: decoded.grantToken,
            expiresAtMs: expiresAtMs,
            streamId: UUID().uuidString.lowercased(),
            ingestUrl: ingest.base
        )
        // Leftover spool from an earlier grant must not be sent under the new stream. A stale generation leaves it alone.
        guard await log.clearSpool(forGenerationAtMost: epoch) else { return }
        if let hook = afterMintClearSpool {
            afterMintClearSpool = nil
            await hook()
        }
        // Durable commit: it runs only while this mint's generation is still current, and advances the generation atomically.
        let commitEpoch: Int?
        do {
            commitEpoch = try log.performCommitIfCurrentGeneration(epoch) { _ in
                try secureStore.upsert(Self.grantAccount, JSONEncoder().encode(grant))
                do {
                    try writeAutoShareStream(grant.streamId)
                    try writePreference("auto")
                } catch {
                    try? removeAutoShareStreamIfPresent()
                    try? secureStore.delete(Self.grantAccount)
                    throw error
                }
            }
        } catch {
            throw DiagnosticsControllerError.autoShareFailed
        }
        guard let commitEpoch else { return }
        pendingRevokeCleanup = nil
        activeGrant = grant
        do {
            guard try await log.setEnabled(true, generation: commitEpoch) else {
                await rollBackMint(grant, epoch: commitEpoch)
                return
            }
        } catch {
            await rollBackMint(grant, epoch: commitEpoch)
            throw DiagnosticsControllerError.autoShareFailed
        }
        guard log.currentGeneration() == commitEpoch, await log.activateAutoShare(generation: commitEpoch) else {
            await rollBackMint(grant, epoch: commitEpoch)
            return
        }
        if let hook = afterMintCommit {
            afterMintCommit = nil
            await hook()
        }
        guard log.currentGeneration() == commitEpoch else {
            await rollBackMint(grant, epoch: commitEpoch)
            return
        }
        scheduleExpiryWatch(for: grant)
    }

    /// Removes the grant, stops spooling and marks consent off. Local retained logs and recording are kept.
    /// Each step runs on its own, so a Keychain failure never leaves the preference on. A `targetGrant` that no
    /// longer owns the stored Auto-share is superseded, and nothing is touched. `.failedCleanup` means a durable
    /// step failed, and the cleanup retries on the next hydrate.
    /// `bumpEpoch: false` is only for hydrate's own discard of an expired grant, which must not void the enable running it.
    /// `expectedEpoch` makes that discard a no-op once a newer generation has started.
    @discardableResult
    private func revokeAutoShare(forGrant targetGrant: AutoShareGrant? = nil, bumpEpoch: Bool = true, expectedEpoch: Int? = nil) async -> RevokeOutcome {
        let expected = expectedEpoch ?? log.currentGeneration()
        // Every durable step runs under the generation lock, before the first suspension, so a newer enable cannot have its writes undone.
        guard let transition = log.performGenerationTransition(bump: bumpEpoch, expected: expected, when: {
            targetGrant.map { grantStillOwnsStorage($0) } ?? true
        }, { _ -> (succeeded: Bool, streamId: String?) in
            let oldStreamId = targetGrant?.streamId ?? storedStreamId() ?? storedKeychainStreamId() ?? activeGrant?.streamId
            let hadGrant = activeGrant != nil || grantMayExist()
            var keychainRemoved = true
            if hadGrant {
                do { try secureStore.delete(Self.grantAccount) } catch { keychainRemoved = false }
            }
            var streamRemoved = true
            do { try removeAutoShareStreamIfPresent() } catch { streamRemoved = false }
            // Both durable steps failed, so a later launch could restore this grant: record its stream as revoked.
            if !keychainRemoved, !streamRemoved, let oldStreamId { _ = revocationStore.markRevoked(oldStreamId) }
            var preferenceWritten = true
            do { try writePreferenceIfPresent("0") } catch { preferenceWritten = false }
            return (succeeded: keychainRemoved && streamRemoved && preferenceWritten, streamId: oldStreamId)
        }) else {
            // Stale or superseded: only this controller's own view is cleared.
            if targetGrant == nil || activeGrant == targetGrant {
                activeGrant = nil
                cancelExpiryWatch()
            }
            return .superseded
        }

        activeGrant = nil
        cancelExpiryWatch()
        pendingRevokeCleanup = transition.value.succeeded
            ? nil
            : PendingRevokeCleanup(streamId: transition.value.streamId, generation: transition.generation)
        let outcome: RevokeOutcome = transition.value.succeeded ? .revoked : .failedCleanup

        if let hook = afterRevokeDurableWrites {
            afterRevokeDurableWrites = nil
            await hook()
        }
        await log.deactivateAutoShare(forGenerationAtMost: transition.generation)
        return outcome
    }

    /// Clears disarmed residue under a fresh generation, which also fences out any enable still in flight.
    /// Returns false when residue could not be cleared.
    private func disarmResidueAsNewGeneration() async -> Bool {
        guard let transition = log.performGenerationTransition(bump: true, expected: 0, { generation in clearDisarmedResidue(generation: generation) }) else { return false }
        await log.deactivateAutoShare(forGenerationAtMost: transition.generation)
        return transition.value
    }

    /// Revokes a grant once its expiry has passed. Needs no network, so it also runs offline. A grant that has been
    /// superseded by a newer one is left to that grant, and reports false.
    @discardableResult
    func enforceExpiryIfDue() async -> Bool {
        await enforceExpiryIfDue(forGrant: nil)
    }

    @discardableResult
    private func enforceExpiryIfDue(forGrant targetGrant: AutoShareGrant?, bumpEpoch: Bool = true, expectedEpoch: Int? = nil) async -> Bool {
        guard let grant = targetGrant ?? activeGrant, currentMilliseconds() >= grant.expiresAtMs else { return false }
        let outcome = await revokeAutoShare(forGrant: grant, bumpEpoch: bumpEpoch, expectedEpoch: expectedEpoch)
        guard outcome != .superseded else { return false }
        await stateObserver?(await currentStateSnapshot())
        return true
    }

    /// Sleeps until the grant expires, re-checking at least once a minute. Ends when the grant is revoked or superseded,
    /// or the controller is gone. A repeat call for the same live grant keeps the existing watcher.
    private func scheduleExpiryWatch(for grant: AutoShareGrant) {
        if watchedExpiryStreamId == grant.streamId, let expiryTask, !expiryTask.isCancelled { return }
        cancelExpiryWatch()
        let initialDelayMs = min(max(grant.expiresAtMs - currentMilliseconds(), 1), Self.expiryWatchMaxSleepMs)
        watchedExpiryStreamId = grant.streamId
        expiryTask = Task { [weak self] in
            var waitMs = initialDelayMs
            while true {
                // Sleep first: the watcher never checks before the first delay has passed.
                try? await Task.sleep(nanoseconds: UInt64(waitMs) * 1_000_000)
                if Task.isCancelled { return }
                guard let nextMs = await self?.expiryWatchDelayMs(for: grant) else { return }
                waitMs = nextMs
            }
        }
    }

    private func cancelExpiryWatch() {
        expiryTask?.cancel()
        expiryTask = nil
        watchedExpiryStreamId = nil
    }

    /// Milliseconds until the next check, or nil once there is no longer this grant to watch.
    private func expiryWatchDelayMs(for grant: AutoShareGrant) async -> Int64? {
        let checkedExpired = activeGrant == grant && currentMilliseconds() >= grant.expiresAtMs
        let delayMs: Int64?
        if activeGrant != grant {
            delayMs = nil
        } else if await enforceExpiryIfDue(forGrant: grant) {
            delayMs = nil
        } else if activeGrant != grant {
            delayMs = nil
        } else {
            delayMs = min(max(grant.expiresAtMs - currentMilliseconds(), 1), Self.expiryWatchMaxSleepMs)
        }
        await onExpiryWatchCheck?(checkedExpired)
        return delayMs
    }

    /// Retries a failed revoke's cleanup, but only against storage that still belongs to the failing grant. A replacement
    /// grant, or a newer generation's grant, is left alone and the pending cleanup is dropped. Called under the generation lock,
    /// so it takes `generation` as a parameter and never reads the log.
    private func retryPendingGrantCleanup(_ pending: PendingRevokeCleanup, generation: Int) {
        let keychainStream = storedKeychainStreamId()
        let sentinelStream = storedStreamId()
        if let targetStream = pending.streamId {
            if (keychainStream != nil && keychainStream != targetStream) || (sentinelStream != nil && sentinelStream != targetStream) {
                pendingRevokeCleanup = nil
                return
            }
        } else if generation > pending.generation, keychainStream != nil || sentinelStream != nil {
            pendingRevokeCleanup = nil
            return
        }
        var keychainRemoved = true
        if grantMayExist() {
            do { try secureStore.delete(Self.grantAccount) } catch { keychainRemoved = false }
        }
        var streamRemoved = true
        do { try removeAutoShareStreamIfPresent() } catch { streamRemoved = false }
        if keychainRemoved, streamRemoved { pendingRevokeCleanup = nil }
    }

    private func hasGrantResidue() -> Bool {
        activeGrant != nil || pendingRevokeCleanup != nil || grantMayExist()
    }

    /// A read error counts as present, so cleanup still runs.
    private func grantMayExist() -> Bool {
        do { return try secureStore.read(Self.grantAccount) != nil } catch { return true }
    }

    /// Undoes one mint that a revoke overtook. It touches only its own grant: a newer grant, stream or enable is left alone.
    private func rollBackMint(_ grant: AutoShareGrant, epoch: Int) async {
        if let current = activeGrant, current != grant { return }
        if activeGrant == grant {
            activeGrant = nil
            cancelExpiryWatch()
        }
        // Under the generation lock: a newer grant, stream or enable is left alone.
        log.withGenerationLock { _ in
            let newerGrant = storedGrantIsNewer(than: grant)
            let newerStream = streamIsNewer(than: grant)
            var keychainRemoved = true
            if !newerGrant { keychainRemoved = deleteGrantIfPresent() }
            var streamRemoved = true
            if !newerStream {
                do { try removeAutoShareStreamIfPresent() } catch { streamRemoved = false }
            }
            // Both durable steps failed, so a later launch could restore this grant: record its stream as revoked.
            if !keychainRemoved, !streamRemoved { _ = revocationStore.markRevoked(grant.streamId) }
            // Cleanup that failed on storage still holding this grant is retried later, bound to this grant and generation.
            let failedRollback = (!newerGrant && !keychainRemoved) || (!newerStream && !streamRemoved)
            if failedRollback { pendingRevokeCleanup = PendingRevokeCleanup(streamId: grant.streamId, generation: epoch) }
            if !newerGrant, !newerStream, activeGrant == nil { try? writePreferenceIfPresent("0") }
        }
        await log.deactivateAutoShare(forGenerationAtMost: epoch)
    }

    /// A stored grant that belongs to another stream is newer than `grant`, so this rollback must leave it alone.
    private func storedGrantIsNewer(than grant: AutoShareGrant) -> Bool {
        guard let data = storedGrantData(), let stored = try? JSONDecoder().decode(AutoShareGrant.self, from: data) else { return false }
        return stored.streamId != grant.streamId
    }

    /// A sentinel that names another stream is newer than `grant`, so this rollback must leave it alone.
    private func streamIsNewer(than grant: AutoShareGrant) -> Bool {
        if case let .present(streamId) = readAutoShareStreamState() { return streamId != grant.streamId }
        return false
    }

    /// True while the Keychain or sentinel still holds `target`, or holds something unreadable that might be it.
    /// Called under the generation lock, so it must not touch the log.
    private func grantStillOwnsStorage(_ target: AutoShareGrant) -> Bool {
        if storedGrantIsNewer(than: target) || streamIsNewer(than: target) { return false }
        let keychainMayMatch: Bool
        do {
            if let data = try secureStore.read(Self.grantAccount) {
                keychainMayMatch = (try? JSONDecoder().decode(AutoShareGrant.self, from: data)).map { $0.streamId == target.streamId } ?? true
            } else {
                keychainMayMatch = false
            }
        } catch {
            keychainMayMatch = true
        }
        let streamMayMatch: Bool
        switch readAutoShareStreamState() {
        case .absent: streamMayMatch = false
        case let .present(streamId): streamMayMatch = streamId == target.streamId
        case .unreadable: streamMayMatch = true
        }
        return keychainMayMatch || streamMayMatch
    }

    /// Deletes the Keychain grant when one may exist. Returns false when the delete failed.
    @discardableResult
    private func deleteGrantIfPresent() -> Bool {
        guard grantMayExist() else { return true }
        do {
            try secureStore.delete(Self.grantAccount)
            return true
        } catch {
            return false
        }
    }

    /// Clears Auto-share residue while no grant is armed. A preference
    /// left as "auto", or beside a stream sentinel, is set to off. Returns false only when residue stays with no
    /// recorded revocation, so a later launch could restore it.
    @discardableResult
    private func clearDisarmedResidue(generation: Int) -> Bool {
        let stream = readAutoShareStreamState()
        let oldStreamId: String? = {
            if case let .present(streamId) = stream { return streamId }
            return storedKeychainStreamId()
        }()
        let keychainRemoved = deleteGrantIfPresent()
        var streamRemoved = true
        do { try removeAutoShareStreamIfPresent() } catch { streamRemoved = false }
        // Both durable steps failed, so a later launch could restore this grant: record its stream as revoked.
        var revocationRecorded = false
        if !keychainRemoved, !streamRemoved, case let .present(streamId) = stream {
            revocationRecorded = revocationStore.markRevoked(streamId)
        }
        var preferenceWritten = true
        if readPreference() == "auto" || stream != .absent {
            do { try writePreferenceIfPresent("0") } catch { preferenceWritten = false }
        }
        let clean = keychainRemoved && streamRemoved && preferenceWritten
        pendingRevokeCleanup = clean ? nil : PendingRevokeCleanup(streamId: oldStreamId, generation: generation)
        return clean || revocationRecorded
    }

    /// The stored grant is restored only while the preference is "auto" or legacy "1", and its stream sentinel
    /// matches the grant and is not revoked. Anything else is not restored here; `hydrate` cleans it up.
    private func restoredGrant(currentGeneration: Int) -> AutoShareGrant? {
        guard let data = storedGrantData(),
              let grant = try? JSONDecoder().decode(AutoShareGrant.self, from: data),
              !isBlockedByPendingCleanup(grant, currentGeneration: currentGeneration)
        else { return nil }
        let preference = readPreference()
        guard preference == "auto" || preference == "1",
              readAutoShareStreamState() == .present(grant.streamId),
              !revocationStore.isRevoked(grant.streamId)
        else { return nil }
        return grant
    }

    private func storedGrantData() -> Data? {
        do { return try secureStore.read(Self.grantAccount) } catch { return nil }
    }

    /// The stream of the grant stored in the Keychain, when it decodes.
    private func storedKeychainStreamId() -> String? {
        guard let data = storedGrantData(), let grant = try? JSONDecoder().decode(AutoShareGrant.self, from: data) else { return nil }
        return grant.streamId
    }

    /// A pending cleanup blocks restoring the grant it names. A stream-less cleanup blocks restore until a newer generation starts.
    private func isBlockedByPendingCleanup(_ grant: AutoShareGrant, currentGeneration: Int) -> Bool {
        guard let pending = pendingRevokeCleanup else { return false }
        if let pendingStream = pending.streamId { return grant.streamId == pendingStream }
        return currentGeneration <= pending.generation
    }

    /// The host, port included, must match the configured ingest ignoring case. The grant keeps its own base path.
    /// Expiry must be in the future and within the seven-day lifetime.
    private func isGrantAcceptable(expiresAtMs: Int64, ingest: ValidatedIngest) -> Bool {
        let nowMs = currentMilliseconds()
        guard let configured = configuredIngest, ingest.host.lowercased() == configured.host.lowercased() else { return false }
        let (ceilingMs, overflow) = nowMs.addingReportingOverflow(Self.grantMaxLifetimeMs)
        return !overflow && expiresAtMs > nowMs && expiresAtMs <= ceilingMs
    }

    private static func decodeGrant(_ data: Data) throws -> GrantResponse {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try decoder.decode(GrantResponse.self, from: data)
    }

    // MARK: - Preference file

    private var preferenceURL: URL {
        directory.appendingPathComponent("enabled")
    }

    private func readPreference() -> String? {
        (try? String(contentsOf: preferenceURL, encoding: .utf8))?.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private func writePreference(_ value: String) throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        var url = directory
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try url.setResourceValues(values)
        try Data(value.utf8).write(to: preferenceURL, options: .atomic)
    }

    private func writePreferenceIfPresent(_ value: String) throws {
        guard FileManager.default.fileExists(atPath: preferenceURL.path) else { return }
        try writePreference(value)
    }

    private func removePreferenceIfPresent() throws {
        guard FileManager.default.fileExists(atPath: preferenceURL.path) else { return }
        try FileManager.default.removeItem(at: preferenceURL)
    }

    // MARK: - Stream sentinel

    /// Names the stream of the one active grant. Restore needs it to match the Keychain grant.
    private var autoShareStreamURL: URL {
        directory.appendingPathComponent("auto_share_stream")
    }

    /// Absent only when the file is missing. Empty, malformed or unreadable content is `.unreadable`, which fails closed.
    private func readAutoShareStreamState() -> AutoShareStream {
        do {
            let text = try String(contentsOf: autoShareStreamURL, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
            return isValidStreamId(text) ? .present(text) : .unreadable
        } catch {
            return isMissingFile(error) ? .absent : .unreadable
        }
    }

    private func storedStreamId() -> String? {
        guard case let .present(streamId) = readAutoShareStreamState() else { return nil }
        return streamId
    }

    private func writeAutoShareStream(_ streamId: String) throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try removeAutoShareStreamIfPresent()
        try Data(streamId.utf8).write(to: autoShareStreamURL, options: .atomic)
    }

    private func removeAutoShareStreamIfPresent() throws {
        guard FileManager.default.fileExists(atPath: autoShareStreamURL.path) else { return }
        try FileManager.default.removeItem(at: autoShareStreamURL)
    }

    // MARK: - Transport

    private func post(_ url: URL, headers: [String: String], body: Data) async throws -> HTTPResponse {
        try await transport.send(HTTPRequest(method: "POST", url: url, headers: headers, body: body, maxResponseBytes: Self.responseLimitBytes))
    }

    // MARK: - Ingest validation

    /// Strict ingest parity: controls, whitespace, malformed or control-bearing percent escapes, `?`/`#`,
    /// bad ports and non-DNS hosts are all rejected. Percent escapes are decoded before URL parsing.
    private static func validateIngest(_ raw: String?) -> ValidatedIngest? {
        guard let raw, !raw.isEmpty else { return nil }
        guard !raw.unicodeScalars.contains(where: { isControl($0.value) || $0.properties.isWhitespace }) else { return nil }
        guard !raw.contains("?"), !raw.contains("#"), hasSafePercentEncoding(raw) else { return nil }
        guard let components = URLComponents(string: raw),
              components.scheme?.lowercased() == "https",
              components.user == nil,
              components.password == nil,
              components.query == nil,
              components.fragment == nil,
              hasValidPort(raw),
              let host = components.host,
              isValidHost(host)
        else { return nil }
        let hostPart = components.port.map { $0 == 443 ? host : "\(host):\($0)" } ?? host
        var base = raw
        while base.hasSuffix("/") { base.removeLast() }
        return ValidatedIngest(base: base, host: hostPart)
    }

    /// C0 and C1 controls plus DEL.
    private static func isControl(_ value: UInt32) -> Bool {
        value <= 0x1F || (0x7F...0x9F).contains(value)
    }

    /// Decoded escapes must be well formed, valid UTF-8, free of ASCII controls, and free of C1 controls.
    private static func hasSafePercentEncoding(_ raw: String) -> Bool {
        guard let decoded = percentDecoded(Array(raw.utf8)) else { return false }
        guard !decoded.contains(where: { $0 <= 0x1F || $0 == 0x7F }) else { return false }
        guard let text = String(bytes: decoded, encoding: .utf8) else { return false }
        return !text.unicodeScalars.contains { (0x80...0x9F).contains($0.value) }
    }

    private static func percentDecoded(_ bytes: [UInt8]) -> [UInt8]? {
        var output: [UInt8] = []
        output.reserveCapacity(bytes.count)
        var index = 0
        while index < bytes.count {
            guard bytes[index] == UInt8(ascii: "%") else {
                output.append(bytes[index])
                index += 1
                continue
            }
            guard index + 2 < bytes.count, let high = hexValue(bytes[index + 1]), let low = hexValue(bytes[index + 2]) else { return nil }
            output.append((high << 4) | low)
            index += 3
        }
        return output
    }

    private static func hexValue(_ byte: UInt8) -> UInt8? {
        switch byte {
        case UInt8(ascii: "0")...UInt8(ascii: "9"): return byte - UInt8(ascii: "0")
        case UInt8(ascii: "a")...UInt8(ascii: "f"): return byte - UInt8(ascii: "a") + 10
        case UInt8(ascii: "A")...UInt8(ascii: "F"): return byte - UInt8(ascii: "A") + 10
        default: return nil
        }
    }

    /// Requires a numeric port in 1...65535 when a colon is present, which rejects a trailing colon.
    /// IPv6 literals also fail here because their brackets are not digits.
    private static func hasValidPort(_ raw: String) -> Bool {
        guard let schemeEnd = raw.range(of: "://") else { return false }
        let authority = raw[schemeEnd.upperBound...].prefix { $0 != "/" }
        guard let colon = authority.lastIndex(of: ":") else { return true }
        let portText = authority[authority.index(after: colon)...]
        guard !portText.isEmpty, portText.allSatisfy({ $0.isASCII && $0.isNumber }), let port = Int(portText) else { return false }
        return (1...65535).contains(port)
    }

    private static func isValidHost(_ host: String) -> Bool {
        if isIPv4(host) { return true }
        guard host.utf8.count <= 253, host.contains(where: { $0.isASCII && $0.isLetter }) else { return false }
        return host.split(separator: ".", omittingEmptySubsequences: false).allSatisfy(isValidLabel)
    }

    private static func isValidLabel(_ label: Substring) -> Bool {
        (1...63).contains(label.count)
            && !label.hasPrefix("-")
            && !label.hasSuffix("-")
            && label.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-") }
    }

    private static func isIPv4(_ host: String) -> Bool {
        let parts = host.split(separator: ".", omittingEmptySubsequences: false)
        return parts.count == 4 && parts.allSatisfy { part in
            !part.isEmpty && !(part.count > 1 && part.first == "0") && part.count <= 3 && part.allSatisfy { $0.isASCII && $0.isNumber } && (Int(part) ?? 256) <= 255
        }
    }

    // MARK: - Clock

    private func currentMilliseconds() -> Int64 {
        Int64(now().timeIntervalSince1970 * 1000)
    }

    private func currentNanos() -> UInt64 {
        UInt64(max(0, now().timeIntervalSince1970) * 1_000_000_000)
    }
}
