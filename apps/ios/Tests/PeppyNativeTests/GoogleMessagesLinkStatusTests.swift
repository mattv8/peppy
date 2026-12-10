import PeppyBindings
import Testing
@testable import PeppyNative

@Suite struct GoogleMessagesLinkStatusTests {
    private let gatewayID = "00000000-0000-0000-0000-000000000001"

    private func status(
        _ state: NativeRcsLinkState,
        current: Bool = true,
        availability: Bool = true,
        health: Bool = true,
        phoneResponsive: Bool = true,
        expiresAtMs: Int64? = 1
    ) -> NativeRcsLinkStatus {
        NativeRcsLinkStatus(
            state: state,
            current: current,
            availability: availability,
            health: health,
            phoneResponsive: phoneResponsive,
            observedAtMs: 0,
            capabilityRevision: 1,
            featureBits: 0,
            expiresAtMs: expiresAtMs
        )
    }

    @Test func mapsMissingAndUnlinkedStatusesToNoPresentation() {
        #expect(GoogleMessagesLinkPresentation.presentation(for: nil) == nil)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.unlinked)) == nil)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.unavailable)) == nil)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.unlinked, current: false)) == nil)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.unavailable, current: false)) == nil)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.linked, expiresAtMs: nil))?.status == .unconfirmed)
    }

    @Test func mapsCurrentStatusesAndAttentionHelp() {
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.linked))?.status == .connected)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.linked, phoneResponsive: false))?.status == .phoneNotResponding)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.linked, availability: false, health: false, phoneResponsive: false))?.status == .phoneNotResponding)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.linked, availability: false))?.status == .unconfirmed)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.linked, health: false))?.status == .unconfirmed)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.needsRelink))?.status == .needsRelink)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.signedOut))?.status == .signedOut)
        #expect(GoogleMessagesLinkStatus.needsRelink.helpKey == "google_messages_link_remote_help_attention")
        #expect(GoogleMessagesLinkStatus.phoneNotResponding.helpKey == "google_messages_link_remote_help_unresponsive")
    }

    @Test func mapsStaleEvidenceToUnconfirmedBeforeLinkHealth() {
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.linked, current: false))?.status == .unconfirmed)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.needsRelink, current: false))?.status == .unconfirmed)
        #expect(GoogleMessagesLinkPresentation.presentation(for: status(.signedOut, current: false))?.status == .unconfirmed)
    }

    @Test func filtersRowsAndKeepsAPresentRemoteGateway() {
        let remoteGateway = DeviceRosterItem(id: gatewayID, role: "gateway", revoked: false, keyEpoch: 1)
        #expect(GoogleMessagesLinkPresentation.presentation(for: remoteGateway, currentDeviceID: nil, status: status(.linked))?.status == .connected)
        #expect(GoogleMessagesLinkPresentation.presentation(for: DeviceRosterItem(id: gatewayID, role: "gateway", revoked: true, keyEpoch: 1), currentDeviceID: nil, status: status(.linked)) == nil)
        #expect(GoogleMessagesLinkPresentation.presentation(for: DeviceRosterItem(id: gatewayID, role: "device", revoked: false, keyEpoch: 1), currentDeviceID: nil, status: status(.linked)) == nil)
        #expect(GoogleMessagesLinkPresentation.presentation(for: remoteGateway, currentDeviceID: gatewayID, status: status(.linked)) == nil)
    }

    @Test func expiresCurrentPresentationAtTheCoreDeadline() {
        let current = GoogleMessagesLinkPresentation.presentation(for: status(.linked, expiresAtMs: 1_001))!
        #expect(current.expired(at: 1_000).status == .connected)
        #expect(current.expired(at: 1_001).status == .unconfirmed)
        #expect(current.expired(at: 1_001).expiresAtMs == nil)
    }

    @Test func presentsRemoteOwnerPhoneWithLinkEvidence() {
        let ownerPhone = DeviceRosterItem(id: gatewayID, role: "owner", revoked: false, keyEpoch: 1)

        #expect(GoogleMessagesLinkPresentation.presentation(for: ownerPhone, currentDeviceID: nil, status: status(.linked))?.status == .connected)
        #expect(GoogleMessagesLinkPresentation.presentation(for: ownerPhone, currentDeviceID: nil, status: status(.needsRelink))?.status == .needsRelink)
    }

    @Test func excludesRevokedSelfAndOwnerWithoutLinkEvidence() {
        let ownerPhone = DeviceRosterItem(id: gatewayID, role: "owner", revoked: false, keyEpoch: 1)
        let revokedOwner = DeviceRosterItem(id: gatewayID, role: "owner", revoked: true, keyEpoch: 1)

        #expect(GoogleMessagesLinkPresentation.presentation(for: revokedOwner, currentDeviceID: nil, status: status(.linked)) == nil)
        #expect(GoogleMessagesLinkPresentation.presentation(for: ownerPhone, currentDeviceID: gatewayID, status: status(.linked)) == nil)
        #expect(GoogleMessagesLinkPresentation.presentation(for: ownerPhone, currentDeviceID: nil, status: nil) == nil)
        #expect(GoogleMessagesLinkPresentation.presentation(for: ownerPhone, currentDeviceID: nil, status: status(.unlinked)) == nil)
        #expect(GoogleMessagesLinkPresentation.presentation(for: ownerPhone, currentDeviceID: nil, status: status(.unavailable)) == nil)
    }

    @Test func discardsAStatusReadAfterLockOrIdentityChange() {
        let request = GoogleMessagesLinkStatusRequest(
            identityKey: "origin|vault|device",
            rosterRevision: 2,
            generation: 4,
            keysUnlocked: true
        )

        #expect(request.accepts(identityKey: "origin|vault|device", rosterRevision: 2, generation: 4, keysUnlocked: true))
        #expect(!request.accepts(identityKey: "origin|vault|device", rosterRevision: 2, generation: 4, keysUnlocked: false))
        #expect(!request.accepts(identityKey: "next-origin|vault|device", rosterRevision: 2, generation: 4, keysUnlocked: true))
        #expect(!request.accepts(identityKey: "origin|vault|device", rosterRevision: 3, generation: 4, keysUnlocked: true))
        #expect(!request.accepts(identityKey: "origin|vault|device", rosterRevision: 2, generation: 5, keysUnlocked: true))
    }

    @Test func newerRosterCompletionRejectsOlderSuccessErrorAndLoadedWritebacks() {
        let first = DeviceRosterRefreshRequest(identityKey: "origin|vault|device", generation: 1, keysUnlocked: true)
        let second = DeviceRosterRefreshRequest(identityKey: "origin|vault|device", generation: 2, keysUnlocked: true)

        #expect(second.accepts(identityKey: "origin|vault|device", generation: 2, keysUnlocked: true))
        #expect(!first.accepts(identityKey: "origin|vault|device", generation: 2, keysUnlocked: true))
        #expect(!first.accepts(identityKey: "origin|vault|device", generation: 2, keysUnlocked: false))
        #expect(!first.accepts(identityKey: "next|vault|device", generation: 2, keysUnlocked: true))
    }

    @Test func deadlineWakeRearmsAfterClockRollbackAndExpiresAtCanonicalDeadline() {
        #expect(GoogleMessagesLinkDeadlineWake.next(deadlineMs: 1_000, nowMs: 900) == .wait(milliseconds: 100))
        #expect(GoogleMessagesLinkDeadlineWake.next(deadlineMs: 1_000, nowMs: 800) == .wait(milliseconds: 200))
        #expect(GoogleMessagesLinkDeadlineWake.next(deadlineMs: 1_000, nowMs: 1_000) == .expire)
        #expect(GoogleMessagesLinkDeadlineWake.next(deadlineMs: nil, nowMs: 900) == .expire)
        #expect(GoogleMessagesLinkDeadlineWake.next(deadlineMs: 1_000, nowMs: -1) == .expire)
        #expect(GoogleMessagesLinkDeadlineWake.taskKey(deadlineMs: 1_000, isForeground: true) != GoogleMessagesLinkDeadlineWake.taskKey(deadlineMs: 1_000, isForeground: false))
        #expect(GoogleMessagesLinkDeadlineWake.taskKey(deadlineMs: 1_000, isForeground: true) != GoogleMessagesLinkDeadlineWake.taskKey(deadlineMs: nil, isForeground: true))
    }

    @Test func forwardWallClockJumpPastDeadlineExpiresPresentationWithoutSleepFinishing() {
        // The sleep armed at nowMs 1_000 would wait 1 ms. A jump to 5_000 must decide to expire
        // immediately, and the cached presentation must then read as unconfirmed.
        let current = GoogleMessagesLinkPresentation.presentation(for: status(.linked, expiresAtMs: 1_001))!
        #expect(GoogleMessagesLinkDeadlineWake.next(deadlineMs: 1_001, nowMs: 1_000) == .wait(milliseconds: 1))
        #expect(GoogleMessagesLinkDeadlineWake.next(deadlineMs: 1_001, nowMs: 5_000) == .expire)
        #expect(current.expired(at: 5_000) == GoogleMessagesLinkPresentation(status: .unconfirmed, expiresAtMs: nil))
    }

    @Test func readOnlyLinkStatusDoesNotCreateCarrierWork() async throws {
        let server = try FakeServer(passphrase: "io synthetic vault passphrase")
        let store = InMemorySecureStore()
        let session = NativeSession(
            secureStore: store,
            transport: DeviceScopedTransport(server: server, deviceId: gatewayID),
            databaseDirectory: temporaryDirectory(),
            allowLoopbackHTTP: false
        )
        _ = try await session.importCredential(server.credential(deviceId: gatewayID))
        _ = try await session.unlock(passphrase: "io synthetic vault passphrase")
        let pathsBeforeRead = server.paths
        let accountsBeforeRead = Dictionary(uniqueKeysWithValues: store.accounts.map { ($0, store.value($0)) })

        let values = await session.googleMessagesLinkStatuses(
            for: [DeviceRosterItem(id: gatewayID, role: "gateway", revoked: false, keyEpoch: 1)],
            currentDeviceID: nil
        )

        #expect(values.isEmpty)
        #expect(server.paths == pathsBeforeRead)
        #expect(Dictionary(uniqueKeysWithValues: store.accounts.map { ($0, store.value($0)) }) == accountsBeforeRead)
        await session.close()
    }
}
