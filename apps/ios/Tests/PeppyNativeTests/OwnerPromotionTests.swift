import Foundation
import Testing
import PeppyBindings
@testable import PeppyNative

private final class PromotionProbe: @unchecked Sendable {
    private let lock = NSLock()
    private var entries: [String] = []
    func record(_ value: String) { lock.withLock { entries.append(value) } }
    var events: [String] { lock.withLock { entries } }
}

private actor PromotionAccount {
    var session: String?
    func set(_ value: String) { session = value }
}

@Suite struct OwnerPromotionTests {
    private func host(
        _ probe: PromotionProbe,
        hosted: Bool = false,
        session: String? = nil,
        prepareError: (any Error & Sendable)? = nil,
        storeFails: Bool = false,
        response: OwnerPromotionHTTPResponse? = .init(status: 200, body: Data(" raw body ".utf8)),
        alreadyOwner: Bool = false
    ) -> OwnerPromotionHost {
        OwnerPromotionHost(
            hosted: hosted, accountSessionProvider: { session },
            prepareRequest: { phrase in
                await Task.yield()
                probe.record("prepare:\(phrase)")
                if let prepareError { throw prepareError }
                let identity = EnrollmentIdentity(origin: "https://example.com", vaultId: "vault", deviceId: "device")
                return OwnerPromotionPrepared(identity: identity, keyEpoch: 1, requestJson: "request")
            },
            saveVerifiedSecret: { phrase, _, _ in
                await Task.yield()
                probe.record("save:\(phrase)")
                if storeFails { throw MobileBindingsError.Crypto }
            },
            sendRequest: { request, session in
                probe.record("send:\(request.requestJson):\(session ?? "nil")")
                guard let response else { throw ClientError.notEnrolled }
                return response
            },
            completePromotion: { body, _, _ in
                await Task.yield()
                probe.record("verify:\(body)")
                probe.record("persist")
                return alreadyOwner
            }
        )
    }

    @Test func promotionOrdersDurableSecretBeforeNetworkAndPersistsBothOutcomes() async {
        for alreadyOwner in [false, true] {
            let probe = PromotionProbe()
            let outcome = await host(probe, alreadyOwner: alreadyOwner).promote(passphrase: "typed", accountReadOnly: false)
            #expect(outcome == .promoted(alreadyOwner: alreadyOwner))
            #expect(probe.events == ["prepare:typed", "save:typed", "send:request:nil", "verify: raw body ", "persist"])
        }
    }

    @Test func invalidPhraseAndStoreFailureStopBeforeNetwork() async {
        let wrong = PromotionProbe()
        #expect(await host(wrong, prepareError: MobileBindingsError.WrongPassphrase).promote(passphrase: "bad", accountReadOnly: false) == .failed("wrong-passphrase"))
        #expect(wrong.events == ["prepare:bad"])
        let empty = PromotionProbe()
        #expect(await host(empty).promote(passphrase: "", accountReadOnly: false) == .failed("wrong-passphrase"))
        #expect(empty.events.isEmpty)
        let store = PromotionProbe()
        #expect(await host(store, storeFails: true).promote(passphrase: "typed", accountReadOnly: false) == .failed("secure-store-unavailable"))
        #expect(store.events == ["prepare:typed", "save:typed"])
        let cache = PromotionProbe()
        #expect(await host(cache, prepareError: ClientError.secureStorage(status: -1)).promote(passphrase: "typed", accountReadOnly: false) == .failed("secure-store-unavailable"))
        #expect(cache.events == ["prepare:typed"])
    }

    @Test func accountChecksPrecedeAnyWorkAndHostedSessionIsForwarded() async {
        let readOnly = PromotionProbe()
        #expect(await host(readOnly).promote(passphrase: "typed", accountReadOnly: true) == .failed("operation_not_permitted"))
        #expect(readOnly.events.isEmpty)
        for session: String? in [nil, ""] {
            let probe = PromotionProbe()
            #expect(await host(probe, hosted: true, session: session).promote(passphrase: "typed", accountReadOnly: false) == .failed("account-required"))
            #expect(probe.events.isEmpty)
        }
        let probe = PromotionProbe()
        #expect(await host(probe, hosted: true, session: "account").promote(passphrase: "typed", accountReadOnly: false) == .promoted(alreadyOwner: false))
        #expect(probe.events.contains("send:request:account"))
    }

    @Test func hostedRetryReadsFreshAccountSession() async {
        let account = PromotionAccount()
        let identity = EnrollmentIdentity(origin: "https://example.com", vaultId: "vault", deviceId: "device")
        let host = OwnerPromotionHost(
            hosted: true, accountSessionProvider: { await account.session },
            prepareRequest: { _ in .init(identity: identity, keyEpoch: 1, requestJson: "{}") },
            saveVerifiedSecret: { _, _, _ in },
            sendRequest: { _, token in
                #expect(token == "fresh")
                return .init(status: 200, body: Data("{}".utf8))
            },
            completePromotion: { _, _, _ in false }
        )
        #expect(await host.promote(passphrase: "typed", accountReadOnly: false) == .failed("account-required"))
        await account.set("fresh")
        #expect(await host.promote(passphrase: "typed", accountReadOnly: false) == .promoted(alreadyOwner: false))
    }

    @Test func rejectedAndOfflineRequestsKeepSavedSecretWithoutPersistingRole() async {
        let cases: [(OwnerPromotionHTTPResponse?, String)] = [
            (.init(status: 202, body: Data()), "server-rejected"),
            (.init(status: 403, body: Data(#"{"code":"operation_not_permitted"}"#.utf8)), "operation_not_permitted"),
            (.init(status: 429, body: Data(#"{"code":"promotion_limited"}"#.utf8)), "promotion_limited"),
            (.init(status: 403, body: Data(#"{"code":"device_not_eligible"}"#.utf8)), "device_not_eligible"),
            (.init(status: 401, body: Data(#"{"code":"enrollment_unauthorized"}"#.utf8)), "account-required"),
            (nil, "offline")
        ]
        for (response, expected) in cases {
            let probe = PromotionProbe()
            #expect(await host(probe, hosted: true, session: "account", response: response).promote(passphrase: "typed", accountReadOnly: false) == .failed(expected))
            #expect(probe.events == ["prepare:typed", "save:typed", "send:request:account"])
        }
    }

    @Test func bindingErrorMapping() {
        #expect(OwnerPromotionHost.mapBindingError(ClientError.secureStorage(status: -1)) == "secure-store-unavailable")
        #expect(OwnerPromotionHost.mapBindingError(ClientError.identityMismatch) == "enrollment-state")
        for (error, expected) in [(MobileBindingsError.WrongPassphrase, "wrong-passphrase"), (.InvalidProfile, "stale_device_epoch"), (.KeysUnavailable, "lock-required"), (.Crypto, "enrollment")] {
            #expect(OwnerPromotionHost.mapBindingError(error) == expected)
        }
    }
}
