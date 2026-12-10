import Foundation
#if canImport(PeppyBindings)
import PeppyBindings
#endif

public enum ContactsSyncIntent: Sendable, Equatable {
    case unset
    case on
    case stopped
}

/// Transient UI-only consent state. It deliberately has no durable storage: an
/// interrupted permission request must require a new in-app consent action.
public struct ContactsConsentDecision: Sendable, Equatable {
    public enum Phase: Sendable, Equatable { case idle, disclosure, awaitingAccess, awaitingSettings, applying }
    public enum Effect: Sendable, Equatable { case none, requestAccess, apply, openSettings }

    public private(set) var phase: Phase = .idle
    public init() {}

    public mutating func requestEnable() {
        guard phase == .idle else { return }
        phase = .disclosure
    }

    public mutating func agree(access: ContactsAccess) -> Effect {
        guard phase == .disclosure else { return .none }
        switch access {
        case .full, .limited: phase = .applying; return .apply
        case .notDetermined: phase = .awaitingAccess; return .requestAccess
        case .denied: phase = .awaitingSettings; return .openSettings
        case .restricted: phase = .idle; return .none
        }
    }

    /// Consumes the one permission result. Later unrelated access changes do
    /// not apply a previous request.
    public mutating func accessResult(granted: Bool) -> Effect {
        guard phase == .awaitingAccess else { return .none }
        phase = granted ? .applying : .idle
        return granted ? .apply : .none
    }

    /// A Settings return is valid only for the explicit denied flow that opened it.
    /// It is consumed once so an unrelated later permission change cannot opt in.
    public mutating func settingsAccessResult(granted: Bool) -> Effect {
        guard phase == .awaitingSettings else { return .none }
        phase = granted ? .applying : .idle
        return granted ? .apply : .none
    }

    public mutating func finish() { phase = .idle }
    public mutating func cancel() { phase = .idle }
}

/// Native-only contact preference: the user's local intent. Books, policy, the new-contact account,
/// revisions, item IDs, scan checkpoints, history tokens and the edit ledger live in the Rust core.
public struct ContactsPreferences: Sendable, Equatable {
    public var intent: ContactsSyncIntent

    public var enabled: Bool {
        get { intent == .on }
        set { intent = newValue ? .on : .stopped }
    }

    public init(enabled: Bool? = nil, intent: ContactsSyncIntent? = nil) {
        self.intent = intent ?? enabled.map { $0 ? .on : .stopped } ?? .unset
    }
}

public protocol ContactsPreferencesStore: Sendable {
    func load() -> ContactsPreferences
    func save(_ preferences: ContactsPreferences)
}

public final class UserDefaultsContactsPreferences: ContactsPreferencesStore, @unchecked Sendable {
    private let defaults: UserDefaults
    private let lock = NSLock()

    public init(defaults: UserDefaults = .standard) { self.defaults = defaults }

    public func load() -> ContactsPreferences {
        lock.withLock {
            guard defaults.object(forKey: "contacts.enabled") != nil else { return ContactsPreferences() }
            return ContactsPreferences(enabled: defaults.bool(forKey: "contacts.enabled"))
        }
    }

    public func save(_ value: ContactsPreferences) {
        lock.withLock {
            switch value.intent {
            case .unset: defaults.removeObject(forKey: "contacts.enabled")
            case .on: defaults.set(true, forKey: "contacts.enabled")
            case .stopped: defaults.set(false, forKey: "contacts.enabled")
            }
        }
    }
}

public final class InMemoryContactsPreferences: ContactsPreferencesStore, @unchecked Sendable {
    private let lock = NSLock()
    var value: ContactsPreferences
    public init(_ value: ContactsPreferences = ContactsPreferences()) { self.value = value }
    public func load() -> ContactsPreferences { lock.withLock { value } }
    public func save(_ newValue: ContactsPreferences) { lock.withLock { value = newValue } }
}

public struct ContactsSyncReport: Sendable, Equatable {
    public enum Outcome: Sendable, Equatable {
        case disabled
        /// Vault keys are locked (or a new epoch needs the passphrase); nothing was captured.
        case needsUnlock
        case busy
        /// The current server does not provide fenced compaction snapshots.
        case serverIncompatible
        /// Local historical contact state is still being prepared for compaction.
        case backfillPending
        /// A latched projection repair has not promoted yet; no capture or OS write ran.
        case repairPending
        /// The core is still waiting for replay or local device-hint registration. No OS read ran.
        case waitingForReplay
        /// Access is not granted; the book was published as unavailable, never emptied.
        case noAccess
        /// OS change history showed no contact changes since the last checkpoint.
        case unchanged
        /// Only the contacts named by OS change history were captured.
        case incremental
        case completed
        /// Cancelled, bounded or limited: captured content was kept, nothing was inferred as deleted.
        case partial
    }

    public var outcome: Outcome
    public var access: ContactsAccess?
    public var bookId: String?
    public var captured = 0
    public var authoritative = false
    public var deleted = 0
    /// Removals the core held for approval (mass disappearance).
    public var held = 0
    public var limitExceeded = false
    public var photosCaptured = 0
    public var photosRemoved = 0
    public var photoFailures = 0
    /// Contacts still waiting for a photo check (history backlog or an unfinished sweep).
    public var photoWorkRemaining = false
    public var applied = 0
    public var failed = 0
    public var outcomeUnknown = 0
    public var awaitingApproval: [String] = []
    /// Permits waiting for a photo download (`waiting_media`).
    public var waitingMedia = 0
    public var media = ContactMediaReport()
    public var projectionFailure: String?
    /// Core readiness state which prevented contact capture or OS writes.
    public var readinessState: String?
    /// Retention is paused until every vault device has declared compaction fencing.
    public var retentionPaused = false
    public var syncError: String?
    /// Durable owner work still awaiting a fresh scan after this bounded pass.
    public var remoteScanPending = false

    public init(outcome: Outcome) { self.outcome = outcome }
}

/// A pending owner decision or in-flight edit. Scan holds are mass-disappearance approvals.
public struct ContactsPendingRequest: Sendable, Equatable, Identifiable {
    public let id: String
    /// `requested`, `approved`, `applying`, `outcome_unknown` or `awaiting_approval`.
    public let state: String
    public let requester: String
    public let expiresAt: Date?
    /// `create`, `update`, `delete` or `scan_deletions`.
    public let kind: String
    public let displayName: String?
    public let fieldPaths: [String]
    public let isScanHold: Bool
    public let count: Int?
    public let sampleNames: [String]
}

public struct ContactsAccount: Sendable, Equatable, Identifiable {
    /// Native-only OS container id; never leaves the phone.
    public let id: String
    public let name: String
    public let writable: Bool
}

/// Owner-book state for settings. Account ids are native-only and come from owner settings.
public struct ContactsOverview: Sendable, Equatable {
    public var bookId: String?
    public var state: String?
    public var remoteEdits: String?
    public var contactCount: Int?
    public var accounts: [ContactsAccount] = []
    public var defaultAccountId: String?
    public var pending: [ContactsPendingRequest] = []

    public init() {}
}

/// Provider for core-only operations (settings, approvals, retire) that never touch the OS.
struct NoContactsProvider: ContactsProvider {
    func access() async throws -> ContactsAccess { .notDetermined }
    func containers() async throws -> [ContactContainer] { [] }
    func fetchAll(isCancelled: @Sendable () -> Bool) async throws -> ContactsFetch { ContactsFetch(contacts: [], complete: false) }
    func contact(id: String) async throws -> PlatformContact? { nil }
    func historyToken() async -> Data? { nil }
    func photo(id: String, thumbnail: Bool) async throws -> ContactPhotoRead { .none }
    func save(_ write: ContactsWrite) async throws -> ContactsWriteResult { .outOfGrant }
}

enum ContactsCoordinatorError: Error, Equatable {
    case invalidCoreResponse(String)
}

/// Owner-local opaque checkpoint stored by the core (`contact_scan_state_json`), never synced.
struct ContactsCheckpoint: Equatable {
    /// OS change-history token read before the last complete scan or applied history batch.
    var historyToken: Data?
    /// Source keys from change history whose photo has not been checked yet.
    var pendingPhotoKeys: [String] = []
    /// A photo sweep over the core book (offset into `contact_book_view`), started by a complete scan.
    var sweepActive = false
    var sweepOffset = 0
    /// Attachment ids whose download answered 404, with the unix time; retried after a day.
    var deadDownloads: [String: Int] = [:]
    /// A full scan is a durable, bounded walk. `scanCursor` is the last source id observed.
    var scanId: String?
    var scanCursor: String?
    var scanHistoryToken: Data?
    var scanIncomplete = false

    static let deadDownloadRetry = 24 * 60 * 60
    static let maxPendingPhotoKeys = 400

    init() {}

    init(json: [String: Any]?) {
        guard let json else { return }
        historyToken = (json["history_token"] as? String).flatMap { Data(base64Encoded: $0) }
        pendingPhotoKeys = json["pending_photo_keys"] as? [String] ?? []
        sweepActive = json["sweep_active"] as? Bool ?? false
        sweepOffset = json["sweep_offset"] as? Int ?? 0
        deadDownloads = json["dead_downloads"] as? [String: Int] ?? [:]
        scanId = json["scan_id"] as? String
        scanCursor = json["scan_cursor"] as? String
        scanHistoryToken = (json["scan_history_token"] as? String).flatMap { Data(base64Encoded: $0) }
        scanIncomplete = json["scan_incomplete"] as? Bool ?? false
    }

    var json: [String: Any] {
        var out: [String: Any] = [
            "version": 1, "pending_photo_keys": Array(pendingPhotoKeys.prefix(Self.maxPendingPhotoKeys)),
            "sweep_active": sweepActive, "sweep_offset": sweepOffset, "dead_downloads": deadDownloads,
            "scan_incomplete": scanIncomplete,
        ]
        if let historyToken { out["history_token"] = historyToken.base64EncodedString() }
        if let scanHistoryToken { out["scan_history_token"] = scanHistoryToken.base64EncodedString() }
        if let scanId { out["scan_id"] = scanId }
        if let scanCursor { out["scan_cursor"] = scanCursor }
        return out
    }

    mutating func addPhotoKeys(_ keys: [String]) {
        var known = Set(pendingPhotoKeys)
        for key in keys where known.insert(key).inserted { pendingPhotoKeys.append(key) }
        if pendingPhotoKeys.count > Self.maxPendingPhotoKeys {
            // Overflow: a full sweep covers everything instead.
            pendingPhotoKeys.removeAll()
            sweepActive = true
            sweepOffset = 0
        }
    }

    func isDead(_ id: String, now: Int) -> Bool { deadDownloads[id].map { now - $0 < Self.deadDownloadRetry } ?? false }

    mutating func pruneDead(now: Int) {
        deadDownloads = deadDownloads.filter { now - $0.value < Self.deadDownloadRetry }
        while deadDownloads.count > 100, let oldest = deadDownloads.min(by: { $0.value < $1.value }) {
            deadDownloads.removeValue(forKey: oldest.key)
        }
    }
}

/// Network access for photo transfers within the pass budget.
final class ContactsMediaSession: @unchecked Sendable {
    let transfer: ContactMediaTransfer
    var meter: RequestMeter
    var report = ContactMediaReport()

    init(transfer: ContactMediaTransfer, meter: RequestMeter) {
        self.transfer = transfer
        self.meter = meter
    }
}

/// Per-pass photo bounds: OS photo reads and contacts examined by the sweep.
struct ContactsPhotoBudget: Sendable {
    var reads: Int
    var sweep: Int

    static func `for`(_ reason: ContactsPassReason) -> ContactsPhotoBudget {
        switch reason {
        case .backgroundRefresh: ContactsPhotoBudget(reads: 10, sweep: 100)
        case .changeNotification, .foreground: ContactsPhotoBudget(reads: 50, sweep: 500)
        case .backgroundProcessing: ContactsPhotoBudget(reads: 400, sweep: 5_000)
        }
    }
}

/// One bounded contact pass against the already-open `NativeClient`:
/// repair gate → book state → OS change history fast path (≤200 changed contacts, no deletions)
/// or full scan (observe/finish) → bounded photo work → owner edit permits.
/// Never retries an ambiguous write and never infers deletions from a partial or limited scan.
struct NativeContactsCoordinator {
    static let batchSize = 200
    static let historyLimit = 200

    let client: NativeClient
    let deviceId: String
    let provider: any ContactsProvider
    let preferences: any ContactsPreferencesStore
    /// Protected directory for transient photo files handed to the core normalizer.
    var scratch: URL = FileManager.default.temporaryDirectory.appendingPathComponent("peppy-contact-photos", isDirectory: true)
    var media: ContactsMediaSession?
    var photoBudget: ContactsPhotoBudget?

    func run(reason: ContactsPassReason, isCancelled: @escaping @Sendable () -> Bool) async throws -> ContactsSyncReport {
        guard preferences.load().enabled else {
            if let book = try ownedBook() {
                try setScanRequestCapability(bookId: book.id, enabled: false)
                try reportPendingScanBlocked(bookId: book.id, reason: "sync_disabled")
            }
            return ContactsSyncReport(outcome: .disabled)
        }
        try removeInactivePhotoScratch()
        let readiness = try Self.object(client.contactSyncReadinessJson())
        let contactsReady = readiness["contacts_ready"] as? Bool ?? false
        let supported = readiness["server_supported"] as? Bool ?? false
        let active = readiness["server_active"] as? Bool ?? false
        guard contactsReady else {
            let state = readiness["state"] as? String ?? "needs_unlock"
            let outcome: ContactsSyncReport.Outcome = switch state {
            case "server_unsupported": .serverIncompatible
            case "backfill_pending": .backfillPending
            default: .needsUnlock
            }
            var report = ContactsSyncReport(outcome: outcome)
            report.readinessState = state
            report.retentionPaused = supported && !active
            return report
        }
        if try client.contactRepairRequired() {
            // The projection is rebuilt from a fenced snapshot first; republishing now would fight it.
            var report = ContactsSyncReport(outcome: .repairPending)
            if let status = try client.snapshotProjectionStatus(), status.state == .failed {
                report.projectionFailure = status.reason ?? "failed"
            }
            report.retentionPaused = supported && !active
            return report
        }
        retireSupersededBooks()
        let resolution = try Self.resolveSelection(select: client.contactBookSelection, book: book)
        let selected: (book: OwnedBook?, id: String, inherited: Bool)
        switch resolution {
        case let .selected(book, id, inherited):
            selected = (book, id, inherited)
        case .wait:
            var report = ContactsSyncReport(outcome: .waitingForReplay)
            report.retentionPaused = supported && !active
            return report
        case .unavailable:
            var report = ContactsSyncReport(outcome: .partial)
            report.retentionPaused = supported && !active
            return report
        }
        let existing = selected.book
        let access = try await provider.access()
        guard !isCancelled() else { return ContactsSyncReport(outcome: .partial) }
        let bookId = selected.id
        let generation = existing?.generation ?? "1"
        var report = ContactsSyncReport(outcome: .partial)
        report.retentionPaused = supported && !active
        report.access = access
        report.bookId = bookId
        guard access.mayRead else {
            // Permission loss publishes the book state only; existing contacts are never removed.
            _ = try capture(book: bookBody(id: bookId, generation: generation, access: access, containers: []), entries: [])
            try reportPendingScanBlocked(bookId: bookId, reason: "permission_denied")
            report.outcome = .noAccess
            return report
        }
        let containers = try await provider.containers()
        guard !isCancelled() else { return report }
        let book = bookBody(id: bookId, generation: generation, access: access, containers: containers)
        // Book state is republished by the core only when it changed (or on its heartbeat).
        _ = try capture(book: book, entries: [])
        if access == .limited { try reportPendingScanBlocked(bookId: bookId, reason: "limited_access") }
        let pendingRemoteScan = try hasPendingRemoteScan(bookId: bookId)
        var checkpoint = existing == nil ? ContactsCheckpoint() : try readCheckpoint(bookId)
        let original = checkpoint
        let budget = photoBudget ?? .for(reason)

        var handled = false
        if let token = Self.incrementalToken(
            checkpoint: checkpoint, hasBook: existing != nil, inherited: selected.inherited,
            pendingRemoteScan: pendingRemoteScan, access: access
        ) {
            handled = try await incremental(since: token, book: book, checkpoint: &checkpoint, report: &report, isCancelled: isCancelled)
        }
        if !handled {
            try await fullScan(reason: reason, book: book, bookId: bookId, generation: generation,
                               checkpoint: &checkpoint, report: &report, isCancelled: isCancelled)
        }
        if checkpoint != original { try writeCheckpoint(bookId, checkpoint) }
        if !isCancelled() {
            try await photoWork(book: book, bookId: bookId, budget: budget, checkpoint: &checkpoint, report: &report, isCancelled: isCancelled)
        }
        if !isCancelled() {
            try await processRequests(book: book, bookId: bookId, access: report.access ?? access,
                                      checkpoint: &checkpoint, report: &report, isCancelled: isCancelled)
        }
        if selected.inherited, report.authoritative, !isCancelled() {
            retireSupersededBooks()
        }
        report.photoWorkRemaining = !checkpoint.pendingPhotoKeys.isEmpty || checkpoint.sweepActive
        report.remoteScanPending = try hasPendingRemoteScan(bookId: bookId)
        try writeCheckpoint(bookId, checkpoint)
        if let media { report.media = media.report }
        return report
    }

    /// The OS change-history token this pass may continue from, or nil when it must run a full scan.
    /// An inherited book is taken over by a full scan only, also when the core opens a completed
    /// takeover again to reconcile the predecessor's contacts.
    static func incrementalToken(
        checkpoint: ContactsCheckpoint, hasBook: Bool, inherited: Bool, pendingRemoteScan: Bool, access: ContactsAccess
    ) -> Data? {
        guard hasBook, !inherited, checkpoint.scanId == nil, !pendingRemoteScan, access == .full else { return nil }
        return checkpoint.historyToken
    }

    /// OS change history fast path. Returns false when a full scan is required instead. The token
    /// advances only together with the durable photo backlog for the changed contacts.
    private func incremental(
        since token: Data, book: [String: Any], checkpoint: inout ContactsCheckpoint, report: inout ContactsSyncReport,
        isCancelled: @escaping @Sendable () -> Bool
    ) async throws -> Bool {
        guard case let .changed(ids, next) = await provider.changes(since: token, limit: Self.historyLimit) else { return false }
        var contacts: [PlatformContact] = []
        for id in ids {
            guard !isCancelled() else { return true }
            // A changed contact that is no longer readable (deleted, moved out of grant) needs the full scan.
            guard let contact = try await provider.contact(id: id) else { return false }
            guard !isCancelled() else { return true }
            contacts.append(contact)
        }
        guard try await provider.access() == .full else { return false }
        guard !isCancelled() else { return true }
        let accepted = try captureRepresentable(book: book, contacts: contacts, report: &report)
        checkpoint.addPhotoKeys(accepted)
        guard accepted.count == contacts.count else {
            report.outcome = .partial
            return true
        }
        checkpoint.historyToken = next
        report.authoritative = false
        report.outcome = ids.isEmpty ? .unchanged : .incremental
        return true
    }

    private func fullScan(
        reason: ContactsPassReason, book: [String: Any], bookId: String, generation: String,
        checkpoint: inout ContactsCheckpoint, report: inout ContactsSyncReport, isCancelled: @escaping @Sendable () -> Bool
    ) async throws {
        let tokenBefore = await provider.historyToken()
        let accessBefore = try await provider.access()
        guard !isCancelled() else { return }
        if checkpoint.scanId != nil && (accessBefore != .full || checkpoint.scanHistoryToken != tokenBefore) {
            try abandonScan(&checkpoint)
            try writeCheckpoint(bookId, checkpoint)
        }
        let page: ContactsPage?
        let input: ContactsPassInput
        if accessBefore == .full {
            let fetched = try await provider.fetchPage(after: checkpoint.scanCursor, limit: Self.batchSize, isCancelled: isCancelled)
            guard !isCancelled() else { return }
            page = fetched
            let accessAfter = try await provider.access()
            guard !isCancelled() else { return }
            input = ContactsPassInput(
                reason: reason, access: accessAfter, contacts: accessAfter == .full ? fetched.contacts : [], containers: [],
                cancelled: isCancelled(), limitExceeded: fetched.limitExceeded,
                authoritative: accessAfter == .full && fetched.complete && !isCancelled()
            )
        } else {
            page = nil
            input = try await ContactsPass(provider: provider).capture(reason: reason, isCancelled: isCancelled)
            guard !isCancelled() else { return }
        }
        report.access = input.access
        report.limitExceeded = input.limitExceeded
        if input.access != .full {
            try abandonScan(&checkpoint)
            try writeCheckpoint(bookId, checkpoint)
        }
        guard input.access.mayRead else {
            _ = try capture(book: bookBody(id: bookId, generation: generation, access: input.access, containers: []), entries: [])
            report.outcome = .noAccess
            return
        }
        var interrupted = false
        if input.access == .full {
            // Membership is recorded across bounded passes.  The source-id cursor makes repeats
            // harmless and avoids restarting at the beginning after a background expiration.
            let scanId = checkpoint.scanId ?? UUID().uuidString.lowercased()
            if checkpoint.scanId == nil {
                checkpoint.scanId = scanId
                checkpoint.scanCursor = nil
                checkpoint.scanHistoryToken = tokenBefore
                checkpoint.scanIncomplete = false
                // A crash after core acceptance must resume this identity, not orphan it.
                try writeCheckpoint(bookId, checkpoint)
            }
            _ = try call(client.beginContactScan, [
                "schema_version": 1, "scan_id": scanId, "book_id": bookId,
                "generation": generation, "access": "full", "authoritative": true,
            ])
            if !input.authoritative && !isCancelled() { checkpoint.scanIncomplete = true }
            let ordered = input.contacts.sorted { $0.id < $1.id }
            let pending = ordered.filter { contact in
                checkpoint.scanCursor.map { contact.id > $0 } ?? true
            }
            let maximum = Self.batchSize
            for (index, contact) in pending.prefix(maximum).enumerated() {
                if isCancelled() { interrupted = true; break }
                // One unrepresentable record never wedges the book.  It makes this scan
                // non-authoritative, but other records and pending owner work still progress.
                do {
                    _ = try call(client.observeContactScan, ["schema_version": 1, "scan_id": scanId, "source": Self.textEntry(contact)])
                    report.captured += 1
                } catch MobileBindingsError.InvalidRequest {
                    checkpoint.scanIncomplete = true
                    report.limitExceeded = true
                }
                checkpoint.scanCursor = contact.id
                if index % 20 == 19 { try writeCheckpoint(bookId, checkpoint) }
            }
            if !interrupted && !isCancelled(), let page { checkpoint.scanCursor = page.nextCursor }
            let exhausted = !(page?.hasMore ?? (pending.count > maximum))
            let tokenAfter = await provider.historyToken()
            let unchangedHistory = checkpoint.scanHistoryToken != nil && checkpoint.scanHistoryToken == tokenAfter
            if !unchangedHistory { checkpoint.scanIncomplete = true }
            let complete = exhausted && input.authoritative && unchangedHistory && !checkpoint.scanIncomplete && !interrupted && !isCancelled()
            guard exhausted && !interrupted && !isCancelled() else {
                report.outcome = .partial
                return
            }
            let finished = try call(client.finishContactScan, ["schema_version": 1, "scan_id": scanId, "complete": complete])
            report.deleted = finished["deleted"] as? Int ?? 0
            report.held = finished["held"] as? Int ?? 0
            report.authoritative = complete
            report.outcome = complete ? .completed : .partial
            checkpoint.scanId = nil
            checkpoint.scanCursor = nil
            checkpoint.scanHistoryToken = nil
            checkpoint.scanIncomplete = false
            if complete {
                // Only a token read before a complete scan may anchor later history.
                checkpoint.historyToken = tokenBefore
                checkpoint.pendingPhotoKeys.removeAll()
                checkpoint.sweepActive = true
                checkpoint.sweepOffset = 0
            } else if !checkpoint.sweepActive {
                checkpoint.sweepActive = true
                checkpoint.sweepOffset = 0
            }
        } else {
            let containers = try await provider.containers()
            guard !isCancelled() else { return }
            let limitedBook = bookBody(id: bookId, generation: generation, access: input.access, containers: containers)
            var start = 0
            while start < input.contacts.count {
                if isCancelled() { break }
                let batch = Array(input.contacts[start..<min(start + Self.batchSize, input.contacts.count)])
                start += batch.count
                let accepted = try captureRepresentable(book: limitedBook, contacts: batch, report: &report)
                checkpoint.addPhotoKeys(accepted)
            }
            // A limited grant never anchors history; its photos are checked through the pending list.
            checkpoint.historyToken = nil
            report.outcome = .partial
        }
    }

    private func abandonScan(_ checkpoint: inout ContactsCheckpoint) throws {
        if let id = checkpoint.scanId {
            _ = try call(client.finishContactScan, ["schema_version": 1, "scan_id": id, "complete": false])
        }
        checkpoint.scanId = nil
        checkpoint.scanCursor = nil
        checkpoint.scanHistoryToken = nil
        checkpoint.scanIncomplete = false
        checkpoint.historyToken = nil
    }

    /// Reject only unrepresentable records, without losing progress on the rest of a batch.
    private func captureRepresentable(book: [String: Any], contacts: [PlatformContact], report: inout ContactsSyncReport) throws -> [String] {
        var accepted: [String] = []
        for contact in contacts {
            do {
                _ = try capture(book: book, entries: [Self.textEntry(contact)])
                accepted.append(contact.id)
                report.captured += 1
            } catch MobileBindingsError.InvalidRequest {
                report.limitExceeded = true
            }
        }
        return accepted
    }
}

/// Pure conversion between provider contacts and core contact JSON. Labels are canonical tokens for
/// standard Contacts labels and verbatim for custom ones, so round trips are deterministic.
enum ContactsCoreMapping {
    enum PatchError: Error, Equatable { case unsupported, missingItem }

    private static let labels: [(raw: String, token: String)] = [
        ("_$!<Mobile>!$_", "mobile"), ("iPhone", "iphone"), ("_$!<Home>!$_", "home"), ("_$!<Work>!$_", "work"),
        ("_$!<Main>!$_", "main"), ("_$!<HomeFAX>!$_", "home_fax"), ("_$!<WorkFAX>!$_", "work_fax"),
        ("_$!<OtherFAX>!$_", "other_fax"), ("_$!<Pager>!$_", "pager"), ("_$!<Other>!$_", "other"),
        ("_$!<School>!$_", "school"), ("_$!<AppleWatch>!$_", "apple_watch"),
    ]

    static func token(_ raw: String?) -> String? {
        guard let raw else { return nil }
        return labels.first { $0.raw == raw }?.token ?? raw
    }

    static func raw(_ token: String?) -> String? {
        guard let token else { return nil }
        return labels.first { $0.token == token }?.raw ?? token
    }

    static var addressKeys: [(json: String, path: WritableKeyPath<PostalAddressValue, String>)] {
        [
            ("street", \.street), ("sub_locality", \.subLocality), ("city", \.city),
            ("sub_administrative_area", \.subAdministrativeArea), ("state", \.state), ("postal_code", \.postalCode),
            ("country", \.country), ("iso_country_code", \.isoCountryCode),
        ]
    }

    /// Core `fields` for capture. `photo` is never set here: callers add it only after inspecting
    /// the OS photo (an omitted photo keeps the stored one in core).
    static func fields(_ c: PlatformContact) -> [String: Any] {
        var out: [String: Any] = ["display_name": displayName(c)]
        var name: [String: Any] = [:]
        for (key, value) in [("given", c.givenName), ("family", c.familyName), ("middle", c.middleName),
                             ("prefix", c.namePrefix), ("suffix", c.nameSuffix)] where !value.isEmpty {
            name[key] = value
        }
        if !name.isEmpty { out["name"] = name }
        if !c.nickname.isEmpty { out["nickname"] = c.nickname }
        if !c.organization.isEmpty { out["organization"] = c.organization }
        if !c.jobTitle.isEmpty { out["title"] = c.jobTitle }
        let item = { (f: ContactField) -> [String: Any] in
            var v: [String: Any] = ["id": f.id, "value": f.value]
            if let label = token(f.label) { v["label"] = label }
            return v
        }
        if let birthday = c.birthday, let month = birthday.month, let day = birthday.day {
            var value: [String: Any] = ["month": month, "day": day]
            if let year = birthday.year { value["year"] = year }
            out["birthday"] = value
        }
        if !c.phones.isEmpty { out["phones"] = c.phones.map(item) }
        if !c.emails.isEmpty { out["emails"] = c.emails.map(item) }
        if !c.postalAddresses.isEmpty {
            out["addresses"] = c.postalAddresses.map { a -> [String: Any] in
                var v: [String: Any] = ["id": a.id]
                if let label = token(a.label) { v["label"] = label }
                for key in addressKeys where !a.value[keyPath: key.path].isEmpty { v[key.json] = a.value[keyPath: key.path] }
                return v
            }
        }
        return out
    }

    static func displayName(_ c: PlatformContact) -> String {
        let person = [c.namePrefix, c.givenName, c.middleName, c.familyName, c.nameSuffix].filter { !$0.isEmpty }.joined(separator: " ")
        let candidates = [person, c.nickname, c.organization, c.phones.first?.value ?? "", c.emails.first?.value ?? ""]
        return String((candidates.first { !$0.isEmpty } ?? "").prefix(1024))
    }

    static func modeledBody(_ body: [String: Any]) -> String {
        let keys = ["display_name", "name", "nickname", "organization", "title", "birthday", "phones", "emails", "addresses"]
        let value = Dictionary(uniqueKeysWithValues: keys.compactMap { key in body[key].map { (key, $0) } })
        return (try? String(decoding: JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]), as: UTF8.self)) ?? ""
    }

    static func createContentMatches(_ candidate: PlatformContact, _ expected: PlatformContact) -> Bool {
        func content(_ contact: PlatformContact) -> String {
            var body = fields(contact)
            for key in ["phones", "emails", "addresses"] {
                if let items = body[key] as? [[String: Any]] {
                    body[key] = items.map { item in
                        var value = item
                        value.removeValue(forKey: "id")
                        return value
                    }
                }
            }
            return modeledBody(body)
        }
        return content(candidate) == content(expected)
    }

    static func preserveUnrepresentedNativeValues(from fresh: PlatformContact, in desired: inout PlatformContact, patches: [[String: Any]]) {
        let touched = Set(patches.compactMap { $0["path"] as? String })
        if !touched.contains("birthday"), fresh.birthday?.month == nil || fresh.birthday?.day == nil { desired.birthday = fresh.birthday }
        func labels(_ fresh: [ContactField], _ desired: [ContactField]) -> [ContactField] {
            let byId = Dictionary(fresh.map { ($0.id, $0.label) }, uniquingKeysWith: { first, _ in first })
            return desired.map { item in
                guard !item.id.isEmpty, let label = byId[item.id], token(label) == token(item.label) else { return item }
                return ContactField(id: item.id, label: label, value: item.value)
            }
        }
        desired.phones = labels(fresh.phones, desired.phones)
        desired.emails = labels(fresh.emails, desired.emails)
        let addressLabels = Dictionary(fresh.postalAddresses.map { ($0.id, $0.label) }, uniquingKeysWith: { first, _ in first })
        desired.postalAddresses = desired.postalAddresses.map { item in
            guard let label = addressLabels[item.id], token(label) == token(item.label) else { return item }
            return ContactAddressField(id: item.id, label: label, value: item.value)
        }
    }

    /// Desired provider contact from core JSON. Items whose id is not a known native item become new.
    static func platform(_ f: [String: Any], id: String, knownItemIds: [String: Set<String>], useDisplayNameFallback: Bool = false) -> PlatformContact {
        let name = f["name"] as? [String: Any] ?? [:]
        let text = { (key: String) in f[key] as? String ?? "" }
        let givenName = name["given"] as? String ?? ""
        let displayName = text("display_name")
        let itemId = { (field: String, item: [String: Any]) -> String in
            let value = item["id"] as? String ?? ""
            return knownItemIds[field, default: []].contains(value) ? value : ""
        }
        let list = { (field: String) -> [ContactField] in
            (f[field] as? [[String: Any]] ?? []).map {
                ContactField(id: itemId(field, $0), label: raw($0["label"] as? String), value: $0["value"] as? String ?? "")
            }
        }
        let fallbackName = useDisplayNameFallback && name.isEmpty ? displayName : ""
        let addresses = (f["addresses"] as? [[String: Any]] ?? []).map { item -> ContactAddressField in
            var value = PostalAddressValue()
            for key in addressKeys { value[keyPath: key.path] = item[key.json] as? String ?? "" }
            return ContactAddressField(id: itemId("addresses", item), label: raw(item["label"] as? String), value: value)
        }
        let birthday = (f["birthday"] as? [String: Any]).flatMap { b -> ContactBirthday? in
            guard let month = b["month"] as? Int, let day = b["day"] as? Int else { return nil }
            return ContactBirthday(year: b["year"] as? Int, month: month, day: day)
        }
        return PlatformContact(
            id: id, givenName: givenName.isEmpty ? fallbackName : givenName, middleName: name["middle"] as? String ?? "",
            familyName: name["family"] as? String ?? "", namePrefix: name["prefix"] as? String ?? "",
            nameSuffix: name["suffix"] as? String ?? "", nickname: text("nickname"), organization: text("organization"),
            jobTitle: text("title"), phones: list("phones"), emails: list("emails"), postalAddresses: addresses,
            birthday: birthday
        )
    }

    static func nativeIds(_ fieldSources: [[String: Any]]) -> [String: Set<String>] {
        var out: [String: Set<String>] = [:]
        for source in fieldSources {
            if let field = source["field"] as? String, let id = source["source_id"] as? String { out[field, default: []].insert(id) }
        }
        return out
    }

    /// Native → core item IDs, so a scan observation matches the captured body exactly.
    static func coreBody(observed: [String: Any], fieldSources: [[String: Any]]) -> [String: Any] {
        var map: [String: [String: String]] = [:]
        for source in fieldSources {
            if let field = source["field"] as? String, let native = source["source_id"] as? String, let core = source["id"] as? String {
                map[field, default: [:]][native] = core
            }
        }
        var body = observed
        for field in ["phones", "emails", "addresses"] {
            guard let items = body[field] as? [[String: Any]] else { continue }
            body[field] = items.map { item -> [String: Any] in
                var item = item
                if let native = item["id"] as? String, let core = map[field]?[native] { item["id"] = core }
                return item
            }
        }
        return body
    }

    /// Applies validated core patches to the observed (native-ID) contact. Core item IDs in paths are
    /// translated through the owner's field map. `display_name` is derived on iOS and not written.
    static func applying(_ patches: [[String: Any]], to observed: [String: Any], fieldSources: [[String: Any]]) throws -> [String: Any] {
        var toNative: [String: [String: String]] = [:]
        for source in fieldSources {
            if let field = source["field"] as? String, let native = source["source_id"] as? String, let core = source["id"] as? String {
                toNative[field, default: [:]][core] = native
            }
        }
        var body = observed
        for patch in patches {
            guard let op = patch["op"] as? String, let path = patch["path"] as? String else { throw PatchError.unsupported }
            let value = patch["value"]
            switch path {
            case "display_name": continue
            case "notes": throw PatchError.unsupported
            case "nickname", "organization", "title":
                body[path] = op == "replace" ? value : nil
                continue
            case "birthday":
                body[path] = op == "remove" ? nil : value
                continue
            default: break
            }
            if path.hasPrefix("name.") {
                var name = body["name"] as? [String: Any] ?? [:]
                name[String(path.dropFirst(5))] = op == "replace" ? value : nil
                body["name"] = name
                continue
            }
            if ["phones", "emails", "addresses"].contains(path), op == "add", let item = value as? [String: Any] {
                body[path] = (body[path] as? [[String: Any]] ?? []) + [item]
                continue
            }
            guard let open = path.firstIndex(of: "["), path.hasSuffix("]") else { throw PatchError.unsupported }
            let field = String(path[..<open])
            let core = String(path[path.index(after: open)..<path.index(before: path.endIndex)])
            let native = toNative[field]?[core] ?? core
            var items = body[field] as? [[String: Any]] ?? []
            guard let index = items.firstIndex(where: { $0["id"] as? String == native }) else { throw PatchError.missingItem }
            switch op {
            case "remove": items.remove(at: index)
            case "replace":
                guard var item = value as? [String: Any] else { throw PatchError.unsupported }
                item["id"] = native
                items[index] = item
            default: throw PatchError.unsupported
            }
            body[field] = items
        }
        return body
    }
}
