import Foundation
import CryptoKit
#if canImport(PeppyBindings)
import PeppyBindings
#endif

/// What the UI may show. Opening the encrypted database does not imply the vault keys are unlocked.
public struct SessionStatus: Equatable, Sendable {
    public var identity: EnrollmentIdentity?
    public var role: String?
    public var keyEpoch: UInt32?
    public var ownerPromotionSupported: Bool = false
    public var databaseOpen = false
    public var keysUnlocked = false
    /// Stored key caches that the core rejected while reopening (kept, not deleted).
    public var rejectedKeyCaches = 0
    /// Nil when the core could not list conversations.
    public var conversations: Int?
}

public struct DeviceRosterItem: Identifiable, Equatable, Sendable {
    public let id: String
    public let role: String
    public let revoked: Bool
    public let keyEpoch: UInt32
    public let name: String?
    public let kind: String?

    public init(id: String, role: String, revoked: Bool, keyEpoch: UInt32, name: String? = nil, kind: String? = nil) {
        self.id = id
        self.role = role
        self.revoked = revoked
        self.keyEpoch = keyEpoch
        self.name = name
        self.kind = kind
    }
}

public enum GoogleMessagesLinkStatus: Equatable, Sendable {
    case connected
    case phoneNotResponding
    case unconfirmed
    case needsRelink
    case signedOut

    public var valueKey: String {
        switch self {
        case .connected: "google_messages_link_connection_connected"
        case .phoneNotResponding: "google_messages_link_connection_phone_not_responding"
        case .unconfirmed: "google_messages_link_connection_unconfirmed"
        case .needsRelink: "google_messages_link_status_needs_relink"
        case .signedOut: "google_messages_link_status_signed_out"
        }
    }

    public var helpKey: String? {
        switch self {
        case .connected: nil
        case .phoneNotResponding: "google_messages_link_remote_help_unresponsive"
        case .unconfirmed: "google_messages_link_remote_help_unconfirmed"
        case .needsRelink, .signedOut: "google_messages_link_remote_help_attention"
        }
    }

    public var needsAttention: Bool {
        switch self {
        case .phoneNotResponding, .needsRelink, .signedOut: true
        case .connected, .unconfirmed: false
        }
    }
}

public struct GoogleMessagesLinkPresentation: Equatable, Sendable {
    public let status: GoogleMessagesLinkStatus
    public let expiresAtMs: Int64?

    func expired(at nowMs: Int64) -> Self {
        guard let expiresAtMs, nowMs >= expiresAtMs else { return self }
        return Self(status: .unconfirmed, expiresAtMs: nil)
    }

    static func presentation(for status: NativeRcsLinkStatus?) -> Self? {
        guard let status else { return nil }
        guard status.state != .unlinked, status.state != .unavailable else { return nil }
        guard status.current,
              let expiresAtMs = status.expiresAtMs,
              expiresAtMs > 0
        else {
            return Self(status: .unconfirmed, expiresAtMs: nil)
        }

        switch status.state {
        case .linked:
            let presentation: GoogleMessagesLinkStatus
            if !status.phoneResponsive { presentation = .phoneNotResponding }
            else if !status.availability || !status.health { presentation = .unconfirmed }
            else { presentation = .connected }
            return Self(status: presentation, expiresAtMs: expiresAtMs)
        case .needsRelink: return Self(status: .needsRelink, expiresAtMs: expiresAtMs)
        case .signedOut: return Self(status: .signedOut, expiresAtMs: expiresAtMs)
        case .unlinked, .unavailable: return nil
        }
    }

    static func presentation(
        for device: DeviceRosterItem,
        currentDeviceID: String?,
        status: NativeRcsLinkStatus?
    ) -> Self? {
        guard device.role == "gateway" || device.role == "owner",
              !device.revoked, device.id != currentDeviceID else { return nil }
        return presentation(for: status)
    }
}

public enum GoogleMessagesLinkDeadlineWake: Equatable, Sendable {
    case wait(milliseconds: Int64)
    case expire

    static func next(deadlineMs: Int64?, nowMs: Int64) -> Self {
        guard let deadlineMs, deadlineMs > 0, nowMs >= 0 else { return .expire }
        guard nowMs < deadlineMs else { return .expire }
        return .wait(milliseconds: deadlineMs - nowMs)
    }

    static func taskKey(deadlineMs: Int64?, isForeground: Bool) -> String {
        "\(isForeground)-\(deadlineMs.map(String.init) ?? "none")"
    }
}

public struct GoogleMessagesLinkStatusRequest: Equatable, Sendable {
    let identityKey: String?
    let rosterRevision: Int
    let generation: Int
    let keysUnlocked: Bool

    func accepts(
        identityKey: String?,
        rosterRevision: Int,
        generation: Int,
        keysUnlocked: Bool
    ) -> Bool {
        self.identityKey == identityKey
            && self.rosterRevision == rosterRevision
            && self.generation == generation
            && self.keysUnlocked == keysUnlocked
    }
}

public struct DeviceRosterRefreshRequest: Equatable, Sendable {
    let identityKey: String?
    let generation: Int
    let keysUnlocked: Bool

    func accepts(identityKey: String?, generation: Int, keysUnlocked: Bool) -> Bool {
        self.identityKey == identityKey
            && self.generation == generation
            && self.keysUnlocked == keysUnlocked
    }
}

public struct PhoneEnrollmentStatus: Equatable, Sendable {
    public let verificationCode: String?
    public let awaitingOwner: Bool
    public let requiresSharedSecret: Bool
}

public struct SelfHostedInstanceDiscovery: Equatable, Sendable {
    public let origin: String
    public let setupCodeRequired: Bool
    public let claimed: Bool
}

public struct HostedWakeConfiguration: Equatable, Sendable {
    public let relayOrigin: String
    public let environment: String
}

/// Pure, host-owned mapping from the typed server status to portable copy keys.
public struct AttachmentStoragePresentation: Equatable, Sendable {
    public enum CapacityNotice: Equatable, Sendable {
        case none
        case nearFull
        case fullCleanup
        case nearFullBlocked(String)
        case cause(String)

        public var showsLearnMore: Bool {
            switch self {
            case .nearFull, .fullCleanup, .nearFullBlocked:
                true
            case .none, .cause:
                false
            }
        }
    }

    public let capacityNotice: CapacityNotice
    public let stateMessageKeys: [String]

    public init(status: NativeAttachmentStorageStatus) {
        let cause = Self.causeKey(status)
        let validCapacity = status.limitBytes > 0 && status.usedBytes >= 0
        let full = validCapacity && status.usedBytes >= status.limitBytes
        let nearFull = validCapacity && !full && status.usedBytes >= status.limitBytes - (status.limitBytes / 10)
        switch status.cleanupState {
        case .available:
            capacityNotice = full ? .fullCleanup : nearFull ? .nearFull : .none
            stateMessageKeys = []
        case .pending:
            capacityNotice = .cause("peppy.attachment_storage_cleanup_pending")
            stateMessageKeys = ["peppy.attachment_storage_cleanup_pending"]
        case .disabled, .blocked:
            let blockedCause = cause ?? "peppy.attachment_storage_unavailable"
            capacityNotice = nearFull ? .nearFullBlocked(blockedCause) : .cause(blockedCause)
            stateMessageKeys = [blockedCause]
        }
    }

    private static func causeKey(_ status: NativeAttachmentStorageStatus) -> String? {
        switch status.cleanupUnavailableReason {
        case .deviceNotReady: return "peppy.attachment_storage_device_update_required"
        case .readOnly: return "peppy.attachment_storage_read_only"
        case .billingMutationPending: return "peppy.attachment_storage_billing_pending"
        case .entitlementUnavailable, .providerReconciliationPending: return "peppy.attachment_storage_billing_unavailable"
        case .cleanupDisabled: return "peppy.attachment_storage_disabled"
        case .unknown: return "peppy.attachment_storage_unavailable"
        case nil: return status.cleanupState == .disabled ? "peppy.attachment_storage_disabled" : nil
        }
    }
}

public enum AttachmentStorageStatusResult: Sendable {
    case available(status: NativeAttachmentStorageStatus)
    case unsupported
    case temporarilyUnavailable
}

/// Protected-only replay context for a retiring wake route. It is never presented to UI or
/// defaults; its device credential is the exact value captured before enrollment changes.
public struct RelayWakeCleanupContext: Codable, Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    public let identity: RelayWakeIdentity
    public let relayOrigin: String
    public let deviceCredential: String
    public var retiring: Bool
    public var description: String { "RelayWakeCleanupContext(identity: \(identity.origin), relay: \(relayOrigin), credential: <redacted>)" }
    public var debugDescription: String { description }
    public var customMirror: Mirror { Mirror(self, children: ["identity": identity, "relayOrigin": relayOrigin, "deviceCredential": "<redacted>", "retiring": retiring]) }
}

public struct VaultRequestProgress: Equatable, Sendable {
    public let origin: String
    public let requestID: String
    public let displayName: String
    public let state: String
    public let accepted: Bool
    public let hasPreparedOwnerMaterial: Bool
    /// True only when the protected pending copy of the prepared vault secret is present (a read error throws instead).
    public var hasStoredVaultSecret = false
}

struct InstanceDiscoveryResponse: Decodable {
    let mode: String
    let claimed: Bool
    let setupRequired: Bool?

    enum CodingKeys: String, CodingKey {
        case mode, claimed
        case setupRequired = "setup_required"
    }
}

/// Owns the single process-wide `NativeClient`, its Keychain-held secrets and foreground sync.
/// All message state lives in the Rust core; this actor only moves opaque values.
///
/// Enrollment changes (import, refresh, disconnect) are serialized: one runs at a time, and every
/// identity decision is re-checked on the actor after the network await, right before it is saved.
public actor NativeSession {
    let store: EnrollmentStore
    let transport: any HTTPTransport
    let databaseDirectory: URL
    let allowLoopbackHTTP: Bool
    var client: NativeClient?
    var record: EnrollmentRecord?
    var status = SessionStatus()
    var reachability = ServerReachability()
    let attachmentRetentionHTTP = AttachmentRetentionHTTPState()
    let snapshotTooLargeStore: SnapshotTooLargeStore
    let appBuild: String
    let snapshotClock: @Sendable () -> Date
    var syncing = false
    var changingEnrollment = false
    struct PhoneClaimContext: Sendable {
        let origin: String
        let invitationID: String
        let method: EnrollmentMethod
        let host: EnrollmentHost
    }

    var phoneProducer: NativeEnrollmentRequestProducer?
    var phoneClaimContext: PhoneClaimContext?
    var phoneConfirmationRequest: String?
    /// The verified phrase remains native-only until the shared-secret identity has unlocked
    /// its fresh epoch. It is deliberately never checkpointed or exposed to SwiftUI state.
    var phoneSharedSecret: String?
    var vaultRequestProducer: NativeEnrollmentRequestProducer?
    var vaultRequestOrigin: String?
    var instanceSession: (origin: String, token: String, vaultID: String)?
    var diagnosticsController: DiagnosticsController?

    public init(
        secureStore: any SecureStore,
        transport: any HTTPTransport,
        databaseDirectory: URL,
        allowLoopbackHTTP: Bool,
        snapshotTooLargeStore: SnapshotTooLargeStore = SnapshotTooLargeStore(),
        appBuild: String = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "unknown",
        snapshotClock: @escaping @Sendable () -> Date = Date.init
    ) {
        store = EnrollmentStore(secure: secureStore)
        self.transport = transport
        self.databaseDirectory = databaseDirectory
        self.allowLoopbackHTTP = allowLoopbackHTTP
        self.snapshotTooLargeStore = snapshotTooLargeStore
        self.appBuild = appBuild
        self.snapshotClock = snapshotClock
    }
}

public struct CapturedRelayWakeRoutePublisher: RelayWakeRoutePublisher {
    let server: ServerClient

    init(server: ServerClient) { self.server = server }

    public func publish(routeId: String, wakeCredential: String) async throws {
        var meter = RequestMeter(limit: 2)
        let response = try await server.exchange(
            "PUT", "/v1/devices/self/wake-route",
            body: try JSONSerialization.data(withJSONObject: ["route_id": routeId, "wake_credential": wakeCredential]),
            contentType: "application/json", limit: ServerClient.maxSmallBytes, meter: &meter
        )
        guard (200..<300).contains(response.status) else { throw ClientError.server(status: response.status, code: nil) }
    }

    public func remove(routeId: String) async throws {
        var meter = RequestMeter(limit: 2)
        let response = try await server.exchange(
            "DELETE", "/v1/devices/self/wake-route", query: [URLQueryItem(name: "route_id", value: routeId)],
            limit: ServerClient.maxSmallBytes, meter: &meter
        )
        // 404/405: the route is gone or the server predates route deletion; relay cleanup must proceed.
        guard (200..<300).contains(response.status) || response.status == 404 || response.status == 405 else {
            throw ClientError.server(status: response.status, code: nil)
        }
    }
}
