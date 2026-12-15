import Foundation
import Observation
#if os(iOS)
import BackgroundTasks
#endif
#if canImport(LocalAuthentication)
import LocalAuthentication
#endif
#if canImport(UIKit)
import UIKit
#endif
#if canImport(PeppyNative)
import PeppyNative
#endif

#if os(iOS)
/// Completes one diagnostics BGAppRefresh task exactly once, whether the work finishes or the system expires it.
/// Main-actor ownership keeps the SDK's non-Sendable `BGTask` on one actor, as `ContactsBackground` does.
@MainActor
private final class DiagnosticsRefreshLifecycle {
    private let task: BGTask
    private var work: Task<Void, Never>?
    private var completed = false

    init(task: BGTask) { self.task = task }

    func start(_ body: @escaping @MainActor () async -> Bool) {
        task.expirationHandler = { @Sendable [self] in
            Task { @MainActor [self] in expire() }
        }
        work = Task { @MainActor [self] in
            complete(await body())
        }
    }

    private func expire() {
        guard !completed else { return }
        work?.cancel()
        complete(false)
    }

    private func complete(_ success: Bool) {
        guard !completed else { return }
        completed = true
        task.expirationHandler = nil
        task.setTaskCompleted(success: success)
        work = nil
    }
}
#endif

/// Main-actor UI state over the `NativeSession` actor. Holds no secrets: the passphrase lives
/// only in the SecureField binding until it is handed to the core once.
@MainActor @Observable
final class AppModel {
    struct WakeEnrollmentBinding {
        let identity: RelayWakeIdentity
        let target: RelayWakeRegistrationTarget
    }

    struct WakeReconcileKey: Equatable {
        let generation: UInt
        let identity: EnrollmentIdentity?
    }

    enum Activity: Equatable { case idle, unlocking, enrolling, syncing, refreshing, disconnecting }

    var status = SessionStatus()
    var activity = Activity.idle
    var lastError: String?
    var lastSync: SyncReport?
    var lastSyncDate: Date?
    var setupProgress: SetupProgress?
    var historyTooLarge = false
    var setupTracker = SetupProgressTracker()
    var serverReachability: ServerReachabilityState = .unknown
    /// The global ribbon's account notice. It stays empty until the first successful read.
    let accountAccess = AccountAccessModel()
    private(set) var attachmentStorage: AttachmentStorageStatusResult?
    private(set) var attachmentStorageRefreshing = false
    private(set) var attachmentStorageIsStale = false
    var devices: [DeviceRosterItem] = []
    var googleMessagesLinkStatuses: [String: GoogleMessagesLinkPresentation] = [:]
    var deviceRosterRevision = 0
    var deviceRefreshGeneration = 0
    var linkStatusRequestGeneration = 0
    var devicesLoaded = false
    var relay: RelayWakeClient?
    var relayOrigin = UserDefaults.standard.string(forKey: "peppy.relay-origin") ?? ""
    enum WakeStatus: Equatable { case settingUp, registered, retrying, paused, unavailable }
    var wakeStatus = WakeStatus.settingUp
    let wakePreferenceKey = "peppy.background-updates-preference"
    /// Observable mirror of the durable preference. Network/OS state never writes this value.
    var wakePreferenceValue = "automatic"
    @ObservationIgnored var wakeFence = WakeWorkFence()
    @ObservationIgnored var wakeEnrollmentBinding: WakeEnrollmentBinding?
    @ObservationIgnored let wakeReconcile = CoalescedWakeWork<WakeReconcileKey>()
    let telephony = TelephonyEligibility.evaluate()
    /// Contact sync settings and last pass, shown by `ContactsSection`.
    var contacts = ContactsState()

    let session: NativeSession
    /// Opt-in diagnostics recorder: local log, one-click report and 7-day Hosted auto-share.
    let diagnostics: DiagnosticsController
    private(set) var diagnosticsState = DiagnosticsStateSnapshot(
        enabled: false, retainedBytes: 0, limitBytes: 4 * 1024 * 1024, droppedEvents: 0, storageError: false,
        canSendReport: false, ingestHost: nil, canAutoShare: false, autoShareEnabled: false, autoShareExpiresAtMs: nil
    )
    #if DEBUG
    private var isDiagnosticsPreview = false

    static func diagnosticsPreview(_ state: DiagnosticsStateSnapshot) -> AppModel {
        let model = AppModel()
        model.isDiagnosticsPreview = true
        model.diagnosticsState = state
        return model
    }
    #endif
    let contactsPreferences = UserDefaultsContactsPreferences()
    let contactsProvider: any ContactsProvider = CNContactStoreProvider()
    /// One contact pass at a time across foreground, change notifications and BackgroundTasks.
    @ObservationIgnored private(set) var contactPasses: ContactsPassCoordinator!
    #if os(iOS)
    /// Retained for the process lifetime; BackgroundTasks hold no other reference.
    @ObservationIgnored private var contactsScheduler: ContactsBackgroundScheduler?
    #endif
    @ObservationIgnored var contactsObserver: (any NSObjectProtocol)?
    /// Limits a newly received remote scan request to one extra bounded local pass.
    @ObservationIgnored var remoteScanFollowUpQueued = false
    @ObservationIgnored var foregroundReachabilityTask: Task<Void, Never>?
    @ObservationIgnored let foregroundReachabilityOwnership = ForegroundReachabilityLoopOwnership()
    @ObservationIgnored var foregroundActive = false

    init() {
        #if DEBUG
        let allowLoopbackHTTP = true
        #else
        let allowLoopbackHTTP = false
        #endif
        let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        session = NativeSession(
            secureStore: KeychainSecureStore(),
            transport: URLSessionTransport(),
            databaseDirectory: support.appendingPathComponent("Peppy", isDirectory: true),
            allowLoopbackHTTP: allowLoopbackHTTP
        )
        let session = self.session
        diagnostics = DiagnosticsController(
            appVersion: (Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String) ?? "0.1",
            environment: Self.diagnosticsEnvironment,
            configuredIngestUrl: Self.configuredDiagnosticsIngestUrl(),
            enrolledContextProvider: { [session] in await session.activeDiagnosticsEnrolledContext() }
        )
        let provider = contactsProvider
        let preferences = contactsPreferences
        contactPasses = ContactsPassCoordinator { [weak self] reason, isCancelled in
            var budget = SyncBudget()
            if reason == .backgroundRefresh {
                // BGAppRefresh grants about 25 seconds; keep the network share small.
                budget.maxRequests = 8
                budget.maxUploads = 4
                budget.maxApplyRounds = 4
            }
            if reason == .backgroundRefresh || reason == .backgroundProcessing {
                // iOS imports snapshots only in the foreground; a background pass never starts or continues one.
                budget.snapshotTimeLimit = 0
            }
            let report = try await session.contactsPass(
                reason: reason, provider: provider, preferences: preferences, budget: budget,
                isCancelled: { isCancelled() || !preferences.load().enabled }
            )
            await self?.contactsPassFinished(report)
            return [.completed, .unchanged, .incremental].contains(report.outcome)
        }
        contacts.enabled = preferences.load().enabled
        migrateWakePreference()
        wakePreferenceValue = UserDefaults.standard.string(forKey: wakePreferenceKey) ?? "automatic"
    }

    /// Must run during launch, before the app finishes launching (BackgroundTasks requirement).
    func registerBackgroundTasks() {
        #if os(iOS)
        let scheduler = ContactsBackgroundScheduler(coordinator: contactPasses)
        scheduler.register()
        contactsScheduler = scheduler
        if contacts.enabled { scheduler.scheduleAll() }
        BGTaskScheduler.shared.register(forTaskWithIdentifier: Self.diagnosticsRefreshIdentifier, using: .main) { [weak self] task in
            MainActor.assumeIsolated { self?.runDiagnosticsRefresh(task) }
        }
        #endif
    }

    func scheduleContactsBackgroundWork() {
        #if os(iOS)
        contactsScheduler?.scheduleAll()
        #endif
    }

    #if os(iOS)
    static let diagnosticsRefreshIdentifier = "dev.peppy.mobile.diagnostics-refresh"
    /// No latency promise: iOS decides when (and whether) this runs.
    private static let diagnosticsRefreshInterval: TimeInterval = 15 * 60
    #endif

    /// Keeps one pending refresh only while the 7-day auto-share is on; otherwise cancels it.
    func scheduleDiagnosticsBackgroundWork() {
        #if os(iOS)
        guard diagnosticsState.autoShareEnabled else {
            BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: Self.diagnosticsRefreshIdentifier)
            return
        }
        let request = BGAppRefreshTaskRequest(identifier: Self.diagnosticsRefreshIdentifier)
        request.earliestBeginDate = Date(timeIntervalSinceNow: Self.diagnosticsRefreshInterval)
        try? BGTaskScheduler.shared.submit(request)
        #endif
    }

    #if os(iOS)
    /// One bounded spool upload, then a state refresh. Reschedules only if auto-share is still on, and never retries at once.
    private func runDiagnosticsRefresh(_ task: BGTask) {
        let diagnostics = self.diagnostics
        let lifecycle = DiagnosticsRefreshLifecycle(task: task)
        lifecycle.start { [weak self] in
            await diagnostics.flushSpoolIfDue()
            await self?.refreshDiagnosticsState()
            return true
        }
    }
    #endif

    /// Records a handled wake hint as integer codes only: no payload strings, challenge values or device tokens.
    func recordWakeHintDiagnostic(kind: Int, outcome: Int) async {
        try? await diagnostics.recorder.record(
            event: DiagnosticEvent.wakeHint.rawValue,
            fields: [.reason: Int64(kind), .outcome: Int64(outcome)]
        )
    }

    func load() async {
        await session.setDiagnosticsController(diagnostics)
        await diagnostics.setStateObserver { [weak self] snapshot in
            await MainActor.run { self?.applyDiagnosticsState(snapshot) }
        }
        await diagnostics.hydrate()
        await run(.idle) { try await $0.open() }
        // After open(), so canAutoShare sees the opened session's enrolled Hosted identity.
        await refreshDiagnosticsState()
        if status.identity == nil { serverReachability = .unknown }
        await reconcileWakeRegistration()
        await refreshContacts()
    }

    private func applyDiagnosticsState(_ snapshot: DiagnosticsStateSnapshot) {
        diagnosticsState = snapshot
        scheduleDiagnosticsBackgroundWork()
    }

    func refreshDiagnosticsState() async {
        #if DEBUG
        if isDiagnosticsPreview { return }
        #endif
        applyDiagnosticsState(await diagnostics.state())
    }

    func setDiagnosticsEnabled(_ value: Bool) async throws {
        #if DEBUG
        if isDiagnosticsPreview {
            if value || !diagnosticsState.autoShareEnabled { diagnosticsState.enabled = value }
            return
        }
        #endif
        do {
            applyDiagnosticsState(try await diagnostics.setEnabled(value))
        } catch {
            await refreshDiagnosticsState()
            throw error
        }
    }

    func setDiagnosticsAutoShare(_ enabled: Bool) async throws {
        #if DEBUG
        if isDiagnosticsPreview {
            diagnosticsState.autoShareEnabled = enabled
            diagnosticsState.enabled = enabled
            return
        }
        #endif
        do {
            applyDiagnosticsState(try await diagnostics.setAutoShare(enabled))
        } catch {
            await refreshDiagnosticsState()
            throw error
        }
    }

    func sendDiagnosticsReport(category: DiagnosticReportCategory) async -> Result<DiagnosticsReportOutcome, DiagnosticsControllerError> {
        #if DEBUG
        if isDiagnosticsPreview {
            return .success(DiagnosticsReportOutcome(reportId: "PEPPY-23456789", receivedEvents: 12))
        }
        #endif
        let result: Result<DiagnosticsReportOutcome, DiagnosticsControllerError>
        do {
            result = .success(try await diagnostics.sendReport(category: category))
        } catch let error as DiagnosticsControllerError {
            result = .failure(error)
        } catch {
            result = .failure(.uploadFailed)
        }
        await refreshDiagnosticsState()
        return result
    }

    func exportDiagnosticsFile() async throws -> URL {
        #if DEBUG
        if isDiagnosticsPreview { throw ClientError.canceled }
        #endif
        return try await diagnostics.exportFile()
    }

    func clearDiagnosticsLogs() async throws {
        #if DEBUG
        if isDiagnosticsPreview {
            diagnosticsState.retainedBytes = 0
            if diagnosticsState.autoShareEnabled { diagnosticsState.enabled = false }
            diagnosticsState.autoShareEnabled = false
            return
        }
        #endif
        do {
            applyDiagnosticsState(try await diagnostics.clearLogs())
        } catch {
            await refreshDiagnosticsState()
            throw error
        }
    }

    private static var diagnosticsEnvironment: String {
        #if DEBUG
        "development"
        #else
        "production"
        #endif
    }

    /// The build-injected ingest URL; an unset build setting arrives as an empty or `$(…)` string.
    private static func configuredDiagnosticsIngestUrl() -> String? {
        guard let raw = Bundle.main.object(forInfoDictionaryKey: "PEPPY_DIAGNOSTICS_INGEST_URL") as? String,
              !raw.isEmpty, !raw.contains("$(") else { return nil }
        return raw
    }

    func refresh() async {
        let previousIdentity = status.identity
        await run(.refreshing) { try await $0.refreshEnrollment() }
        if status.identity == previousIdentity, lastError == nil { await refreshDevices() }
    }

    /// Invoked only from the visible Account settings surface or its explicit refresh control.
    func refreshAttachmentStorage() async {
        guard let identity = status.identity, identity.origin == "https://peppy.pro" else {
            clearAttachmentStorage()
            return
        }
        attachmentStorageRefreshing = true
        defer { if status.identity == identity { attachmentStorageRefreshing = false } }
        do {
            let result = try await session.attachmentStorageStatus()
            guard status.identity == identity else { return }
            if case .temporarilyUnavailable = result, case .available = attachmentStorage {
                attachmentStorageIsStale = true
            } else {
                attachmentStorage = result
                attachmentStorageIsStale = false
            }
        } catch is CancellationError {
        } catch ClientError.canceled {
        } catch {
            guard status.identity == identity else { return }
            if case .available = attachmentStorage {
                attachmentStorageIsStale = true
            } else {
                attachmentStorage = .temporarilyUnavailable
            }
        }
    }

    func clearAttachmentStorage() {
        attachmentStorage = nil
        attachmentStorageRefreshing = false
        attachmentStorageIsStale = false
    }
}
