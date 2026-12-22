import Foundation
#if canImport(PeppyBindings)
import PeppyBindings
#endif

public enum OwnerPromotionOutcome: Equatable, Sendable {
    case promoted(alreadyOwner: Bool)
    case failed(String)
}

public struct OwnerPromotionHTTPResponse: Equatable, Sendable {
    public let status: Int
    public let body: Data

    public init(status: Int, body: Data) {
        self.status = status
        self.body = body
    }
}

public struct OwnerPromotionPrepared: Equatable, Sendable {
    public let identity: EnrollmentIdentity
    public let keyEpoch: UInt32
    public let requestJson: String

    public init(identity: EnrollmentIdentity, keyEpoch: UInt32, requestJson: String) {
        self.identity = identity
        self.keyEpoch = keyEpoch
        self.requestJson = requestJson
    }
}

public actor OwnerPromotionHost {
    private let hosted: Bool
    private let accountSessionProvider: @Sendable () async -> String?
    private let prepareRequest: @Sendable (String) async throws -> OwnerPromotionPrepared
    private let saveVerifiedSecret: @Sendable (String, EnrollmentIdentity, UInt32) async throws -> Void
    private let sendRequest: @Sendable (OwnerPromotionPrepared, String?) async throws -> OwnerPromotionHTTPResponse
    private let completePromotion: @Sendable (String, EnrollmentIdentity, UInt32) async throws -> Bool

    public init(
        hosted: Bool,
        accountSessionProvider: @escaping @Sendable () async -> String?,
        prepareRequest: @escaping @Sendable (String) async throws -> OwnerPromotionPrepared,
        saveVerifiedSecret: @escaping @Sendable (String, EnrollmentIdentity, UInt32) async throws -> Void,
        sendRequest: @escaping @Sendable (OwnerPromotionPrepared, String?) async throws -> OwnerPromotionHTTPResponse,
        completePromotion: @escaping @Sendable (String, EnrollmentIdentity, UInt32) async throws -> Bool
    ) {
        self.hosted = hosted
        self.accountSessionProvider = accountSessionProvider
        self.prepareRequest = prepareRequest
        self.saveVerifiedSecret = saveVerifiedSecret
        self.sendRequest = sendRequest
        self.completePromotion = completePromotion
    }

    static func mapBindingError(_ error: Error) -> String {
        if let error = error as? ClientError {
            switch error {
            case .secureStorage: return "secure-store-unavailable"
            case .identityMismatch: return "enrollment-state"
            default: break
            }
        }
        guard let error = error as? MobileBindingsError else { return "enrollment" }
        switch error {
        case .WrongPassphrase: return "wrong-passphrase"
        case .InvalidProfile: return "stale_device_epoch"
        case .KeysUnavailable: return "lock-required"
        default: return "enrollment"
        }
    }

    static func mapServerError(body: Data, hosted: Bool) -> String {
        guard let object = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any],
              let code = object["code"] as? String else { return "server-rejected" }
        switch code {
        case "operation_not_permitted", "promotion_limited", "device_not_eligible",
             "stale_device_epoch", "admission_key_unavailable", "invalid_promotion_request",
             "foreign_vault", "invalid_bearer":
            return code
        case "invalid_admission_proof": return "wrong-passphrase"
        case "enrollment_unauthorized": return hosted ? "account-required" : code
        default: return "server-rejected"
        }
    }

    public func promote(passphrase: String, accountReadOnly: Bool) async -> OwnerPromotionOutcome {
        guard !passphrase.isEmpty else { return .failed("wrong-passphrase") }
        guard !accountReadOnly else { return .failed("operation_not_permitted") }
        let accountSession = hosted ? await accountSessionProvider() : nil
        guard !hosted || !(accountSession?.isEmpty ?? true) else { return .failed("account-required") }

        let request: OwnerPromotionPrepared
        do { request = try await prepareRequest(passphrase) }
        catch { return .failed(Self.mapBindingError(error)) }

        do { try await saveVerifiedSecret(passphrase, request.identity, request.keyEpoch) }
        catch {
            if let error = error as? ClientError, error == .identityMismatch { return .failed("enrollment-state") }
            return .failed("secure-store-unavailable")
        }

        let response: OwnerPromotionHTTPResponse
        do {
            response = try await sendRequest(request, accountSession)
        } catch {
            if let error = error as? ClientError, error == .identityMismatch { return .failed("enrollment-state") }
            return .failed("offline")
        }

        guard response.status == 200 else {
            return .failed(Self.mapServerError(body: response.body, hosted: hosted))
        }
        guard let body = String(data: response.body, encoding: .utf8) else { return .failed("enrollment") }
        do {
            let alreadyOwner = try await completePromotion(body, request.identity, request.keyEpoch)
            return .promoted(alreadyOwner: alreadyOwner)
        } catch {
            return .failed(Self.mapBindingError(error))
        }
    }
}
