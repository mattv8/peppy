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
        #endif
    }

    func scheduleContactsBackgroundWork() {
        #if os(iOS)
        contactsScheduler?.scheduleAll()
        #endif
    }

    func load() async {
        await run(.idle) { try await $0.open() }
        if status.identity == nil { serverReachability = .unknown }
        await reconcileWakeRegistration()
        await refreshContacts()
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
