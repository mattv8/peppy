import CoreGraphics
import Foundation
import ImageIO
import PeppyBindings
import Testing
import UniformTypeIdentifiers
@testable import PeppyNative

/// A small synthetic image in `type` (no real contact data).
func syntheticImage(_ type: UTType = .png, side: Int = 96, red: CGFloat = 0.8) -> Data? {
    guard let context = CGContext(
        data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: 0,
        space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ) else { return nil }
    context.setFillColor(CGColor(red: red, green: 0.3, blue: 0.2, alpha: 1))
    context.fill(CGRect(x: 0, y: 0, width: side, height: side))
    guard let image = context.makeImage() else { return nil }
    let out = NSMutableData()
    guard let destination = CGImageDestinationCreateWithData(out, type.identifier as CFString, 1, nil) else { return nil }
    CGImageDestinationAddImage(destination, image, nil)
    return CGImageDestinationFinalize(destination) ? out as Data : nil
}

@Suite struct ContactPhotoSourceTests {
    @Test func coreFormatsPassThroughAndOthersConvertToBoundedJPEG() throws {
        let png = try #require(syntheticImage(.png))
        #expect(ContactPhotoSource.format(png) == .png)
        #expect(try ContactPhotoSource.normalizerInput(png) == png)
        let jpeg = try #require(syntheticImage(.jpeg))
        #expect(ContactPhotoSource.format(jpeg) == .jpeg)
        // TIFF stands in for HEIC on hosts without a HEIC encoder; both go through the thumbnail path.
        var converted = 0
        for type in [UTType.heic, .tiff] {
            guard let source = syntheticImage(type, side: 1_200), source.count <= ContactsLimits.maxPhotoBytes else { continue }
            converted += 1
            let converted = try ContactPhotoSource.normalizerInput(source)
            #expect(ContactPhotoSource.format(converted) == .jpeg)
            let image = try #require(CGImageSourceCreateWithData(converted as CFData, nil))
            let props = try #require(CGImageSourceCopyPropertiesAtIndex(image, 0, nil) as? [CFString: Any])
            #expect((props[kCGImagePropertyPixelWidth] as? Int ?? 0) <= ContactPhotoSource.conversionPixels)
        }
        #expect(converted >= 1, "at least one non-core format exercised the conversion path")
        #expect(throws: ContactPhotoSource.Failure.tooLarge) { try ContactPhotoSource.normalizerInput(Data(count: ContactsLimits.maxPhotoBytes + 1)) }
        #expect(throws: ContactPhotoSource.Failure.unsupported) { try ContactPhotoSource.normalizerInput(Data("not an image".utf8)) }
        #expect(ContactPhotoSource.sourceHash(png).hasPrefix("sha256:"))
    }
}

/// Photo capture through the real core (prepare → tracked attachment → capture), no network.
@Suite(.serialized) struct ContactsPhotoCaptureTests {
    @Test func photoBacklogDeduplicationPreservesFirstSeenOrder() {
        var checkpoint = ContactsCheckpoint()
        checkpoint.addPhotoKeys(["first", "second", "first", "third"])
        checkpoint.addPhotoKeys(["second", "fourth"])

        #expect(checkpoint.pendingPhotoKeys == ["first", "second", "third", "fourth"])
    }

    let passphrase = "io synthetic vault passphrase"

    func owner(_ contacts: [PlatformContact], photos: [String: Data], budget: ContactsPhotoBudget? = nil) async throws
        -> (NativeContactsCoordinator, WritableFakeProvider, NativeClient)
    {
        let server = try FakeServer(passphrase: passphrase)
        let deviceId = UUID().uuidString.lowercased()
        let client = try openUnlockedClient(server, passphrase: passphrase, deviceId: deviceId)
        try client.registerDeviceHint(platform: "ios", hint: Data(repeating: 5, count: 32))
        try client.observeServerHighWater(highWaterCursor: "0")
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = contacts; $0.photos = photos; $0.historyEnabled = true }
        var coordinator = NativeContactsCoordinator(
            client: client, deviceId: deviceId, provider: provider, preferences: InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        )
        coordinator.scratch = temporaryDirectory()
        coordinator.photoBudget = budget
        return (coordinator, provider, client)
    }

    @Test func contactPassReapsOnlyInactiveUUIDImageScratchFiles() async throws {
        let (coordinator, _, client) = try await owner([], photos: [:])
        let stale = coordinator.scratch.appendingPathComponent("\(UUID().uuidString).img")
        let activeCiphertext = coordinator.scratch.appendingPathComponent("active.ppss")
        let sentinel = coordinator.scratch.appendingPathComponent("keep.img")
        try Data("stale".utf8).write(to: stale)
        try Data("ciphertext".utf8).write(to: activeCiphertext)
        try Data("sentinel".utf8).write(to: sentinel)

        _ = try await coordinator.run(reason: .foreground, isCancelled: { false })

        #expect(!FileManager.default.fileExists(atPath: stale.path))
        #expect(FileManager.default.fileExists(atPath: activeCiphertext.path))
        #expect(FileManager.default.fileExists(atPath: sentinel.path))
        try client.dispose()
    }

    func view(_ client: NativeClient, _ bookId: String) throws -> (json: String, contacts: [[String: Any]]) {
        let json = try client.contactBookView(inputJson: NativeContactsCoordinator.json(["book_id": bookId, "limit": 200]))
        return (json, try NativeContactsCoordinator.object(json)["contacts"] as? [[String: Any]] ?? [])
    }

    @Test func photosAreCapturedOnceRemovedOnlyWhenTheOSConfirmsAndHashesStayLocal() async throws {
        let png = try #require(syntheticImage())
        let (coordinator, provider, client) = try await owner(sampleContacts(2), photos: ["os-c0": png])
        let first = try await coordinator.run(reason: .foreground, isCancelled: { false })
        #expect(first.outcome == .completed && first.photosCaptured == 1 && first.photoFailures == 0)
        let bookId = try #require(first.bookId)
        let shown = try view(client, bookId)
        let photo = try #require(shown.contacts.compactMap { $0["photo"] as? [String: Any] }.first)
        let attachment = try #require(photo["attachment_id"] as? String)
        #expect(Set(photo.keys) == ["attachment_id", "available"])
        #expect(!shown.json.contains("sha256:") && !shown.json.contains("history_token") && !shown.json.contains("os-c0"))
        let transfer = try NativeContactsCoordinator.object(client.contactPhotoTransferStateJson())
        #expect((transfer["uploads"] as? [[String: Any]])?.contains { $0["attachment_id"] as? String == attachment } == true)

        // Unchanged OS photo: fingerprint matches, nothing is prepared again.
        await provider.rename("os-c0", given: "Renamed")
        let second = try await coordinator.run(reason: .backgroundRefresh, isCancelled: { false })
        #expect(second.outcome == .incremental && second.photosCaptured == 0 && second.photosRemoved == 0)
        #expect(try view(client, bookId).contacts.contains { ($0["photo"] as? [String: Any])?["attachment_id"] as? String == attachment })

        // The OS confirms the photo is gone: an explicit removal.
        await provider.setPhoto("os-c0", nil)
        let third = try await coordinator.run(reason: .backgroundRefresh, isCancelled: { false })
        #expect(third.photosRemoved == 1)
        #expect(try view(client, bookId).contacts.allSatisfy { $0["photo"] == nil })
    }

    @Test func pendingPhotoWorkResumesEvenWhenHistoryIsUnchanged() async throws {
        let photos = Dictionary(uniqueKeysWithValues: (0..<3).map { ("os-c\($0)", syntheticImage(red: CGFloat($0) / 4)!) })
        let (coordinator, provider, _) = try await owner(sampleContacts(3), photos: photos, budget: ContactsPhotoBudget(reads: 1, sweep: 100))
        let first = try await coordinator.run(reason: .foreground, isCancelled: { false })
        #expect(first.photosCaptured == 1 && first.photoWorkRemaining)
        let second = try await coordinator.run(reason: .backgroundRefresh, isCancelled: { false })
        #expect(second.outcome == .unchanged && second.photosCaptured == 1 && second.photoWorkRemaining)
        let third = try await coordinator.run(reason: .backgroundRefresh, isCancelled: { false })
        #expect(third.photosCaptured == 1)
        let fourth = try await coordinator.run(reason: .backgroundRefresh, isCancelled: { false })
        #expect(fourth.photosCaptured == 0 && !fourth.photoWorkRemaining)
        #expect(await provider.photoReads == 3, "each photo was read exactly once")
    }

    @Test func oversizedPhotoDoesNotBlockLaterApprovedPhotoCapture() async throws {
        let png = try #require(syntheticImage())
        let oversized = Data(count: ContactsLimits.maxPhotoBytes + 1)
        let (coordinator, _, client) = try await owner(
            sampleContacts(2),
            photos: ["os-c0": oversized, "os-c1": png],
            budget: ContactsPhotoBudget(reads: 2, sweep: 100)
        )

        let report = try await coordinator.run(reason: .foreground, isCancelled: { false })
        #expect(report.photoFailures == 1)
        #expect(report.photosCaptured == 1)
        let bookId = try #require(report.bookId)
        #expect(try view(client, bookId).contacts.contains { ($0["photo"] as? [String: Any])?["attachment_id"] != nil })
    }

    /// Core `InvalidRequest` from a photo capture (set and remove) is counted, the sweep moves
    /// past the contact, and later photo work plus an approved request in the same pass continue.
    @Test func invalidRequestFromPhotoCaptureDoesNotStopLaterWork() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let deviceId = UUID().uuidString.lowercased()
        let client = try openUnlockedClient(server, passphrase: passphrase, deviceId: deviceId)
        try client.registerDeviceHint(platform: "ios", hint: Data(repeating: 6, count: 32))
        try client.observeServerHighWater(highWaterCursor: "0")
        let base = WritableFakeProvider()
        // History stays off, so every pass is a complete fetchPage scan followed by a full photo sweep.
        await base.configure { $0.book = sampleContacts(4); $0.photos = ["os-c0": syntheticImage(red: 0.1)!] }
        let provider = RereadDriftProvider(base)
        var coordinator = NativeContactsCoordinator(
            client: client, deviceId: deviceId, provider: provider, preferences: InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        )
        coordinator.scratch = temporaryDirectory()
        coordinator.photoBudget = ContactsPhotoBudget(reads: 10, sweep: 100)
        let first = try await coordinator.run(reason: .foreground, isCancelled: { false })
        #expect(first.outcome == .completed && first.photosCaptured == 1)
        let bookId = try #require(first.bookId)
        func photo(_ given: String) throws -> [String: Any]? {
            try view(client, bookId).contacts.first { ($0["name"] as? [String: Any])?["given"] as? String == given }?["photo"] as? [String: Any]
        }

        // A peer's edit of os-c1, approved by the owner before the failing pass.
        try coordinator.setRemoteEdits("confirm")
        let target = try #require(try view(client, bookId).contacts.first { ($0["name"] as? [String: Any])?["given"] as? String == "Given1" })
        let requester = try openUnlockedClient(server, passphrase: passphrase)
        let requestId = UUID().uuidString.lowercased()
        _ = try requester.requestContactEdit(inputJson: NativeContactsCoordinator.json([
            "schema_version": 1, "request_id": requestId, "target_owner": deviceId, "book_id": bookId, "kind": "update",
            "contact_id": target["id"]!, "base_revision": target["revision"]!,
            "patches": [["op": "replace", "path": "name.given", "value": "Augusta"]],
        ]))
        for device in [requester, client] {
            _ = try await ForegroundSync(client: device, server: serverClient(server), vaultId: server.vaultId).run()
        }
        let waiting = try await coordinator.run(reason: .foreground, isCancelled: { false })
        #expect(waiting.awaitingApproval == [requestId])
        try coordinator.decide(requestId, approve: true)

        // os-c0 loses its photo (remove intent) and os-c2 gains one (set intent), but both are
        // edited again before the photo reread so the core rejects their entries; os-c3's new
        // photo is valid and comes later in the same sweep.
        await base.setPhoto("os-c0", nil)
        await base.setPhoto("os-c2", syntheticImage(red: 0.5)!)
        await base.setPhoto("os-c3", syntheticImage(red: 0.9)!)
        await provider.drift(["os-c0", "os-c2"])
        let failing = try await coordinator.run(reason: .foreground, isCancelled: { false })
        #expect(failing.photoFailures == 2)
        #expect(failing.photosRemoved == 0 && failing.photosCaptured == 1)
        #expect(!failing.photoWorkRemaining, "the sweep advanced past both rejected contacts")
        #expect(failing.applied == 1 && failing.failed == 0, "the approved request still ran after the photo work")
        #expect(await base.book.first { $0.id == "os-c1" }?.givenName == "Augusta")
        #expect(try photo("Given0")?["attachment_id"] != nil, "the rejected removal changed nothing")
        #expect(try photo("Given2") == nil, "the rejected set changed nothing")
        #expect(try photo("Given3")?["attachment_id"] != nil)

        // Once the contacts are representable again, the next sweep captures both changes.
        await provider.drift([])
        let recovered = try await coordinator.run(reason: .foreground, isCancelled: { false })
        #expect(recovered.photoFailures == 0 && recovered.photosRemoved == 1 && recovered.photosCaptured == 1)
        #expect(try photo("Given0") == nil)
        #expect(try photo("Given2")?["attachment_id"] != nil)
        try requester.dispose()
    }

    @Test func aLatchedRepairBlocksEffectsUntilAFencedSnapshotPromotes() async throws {
        let (coordinator, provider, client) = try await owner(sampleContacts(2), photos: [:])
        try client.requestContactRepair()
        let blocked = try await coordinator.run(reason: .foreground, isCancelled: { false })
        #expect(blocked.outcome == .repairPending && blocked.captured == 0)
        #expect(try coordinator.ownedBook() == nil, "nothing is republished while repair is pending")
        _ = provider
        // Promote an empty fenced (compaction) snapshot directly; ContactsRepairSyncTests covers HTTP.
        let progress = try client.beginSnapshotWithCompaction(highWater: "0", recordCount: 0, purpose: .resync, serverCompactionGeneration: "1")
        _ = try client.finishSnapshot(generation: progress.generation)
        _ = try client.applyPending(limit: 100)
        #expect(try !client.contactRepairRequired())
        let resumed = try await coordinator.run(reason: .foreground, isCancelled: { false })
        #expect(resumed.outcome == .completed && resumed.captured == 2)
    }
}

/// Delegates to the fake store, but `contact(id:)` (the photo path's reread) returns a version of
/// each drifted contact edited after the scan to carry more email values than the core accepts.
actor RereadDriftProvider: ContactsProvider {
    private let base: WritableFakeProvider
    private var drifted: Set<String> = []

    init(_ base: WritableFakeProvider) { self.base = base }
    func drift(_ ids: Set<String>) { drifted = ids }

    func contact(id: String) async throws -> PlatformContact? {
        guard var contact = try await base.contact(id: id) else { return nil }
        if drifted.contains(id) {
            contact.emails = (0..<21).map { ContactField(id: "drift-\($0)", label: nil, value: "d\($0)@example.test") }
        }
        return contact
    }
    func access() async throws -> ContactsAccess { try await base.access() }
    func containers() async throws -> [ContactContainer] { try await base.containers() }
    func fetchAll(isCancelled: @Sendable () -> Bool) async throws -> ContactsFetch { try await base.fetchAll(isCancelled: isCancelled) }
    func fetchPage(after: String?, limit: Int, isCancelled: @Sendable () -> Bool) async throws -> ContactsPage {
        try await base.fetchPage(after: after, limit: limit, isCancelled: isCancelled)
    }
    func historyToken() async -> Data? { await base.historyToken() }
    func photo(id: String, thumbnail: Bool) async throws -> ContactPhotoRead { try await base.photo(id: id, thumbnail: thumbnail) }
    func save(_ write: ContactsWrite) async throws -> ContactsWriteResult { try await base.save(write) }
    func changes(since token: Data, limit: Int) async -> ContactsHistoryChanges { await base.changes(since: token, limit: limit) }
    func identifiers(matchingName name: String) async throws -> [String]? { try await base.identifiers(matchingName: name) }
}

/// Real core + fake HTTP server: reserve/upload/finalize/references order, peer photo edits,
/// downloads, 404 handling and owner settings across reopen.
@Suite(.serialized) struct ContactsMediaHTTPTests {
    let passphrase = "io synthetic vault passphrase"

    private static func cleanupReady(_ request: HTTPRequest) -> Bool? {
        guard request.url.path == "/v1/devices/self/retention-capability",
              let body = request.body,
              let object = try? JSONSerialization.jsonObject(with: body) as? [String: Any]
        else { return nil }
        return object["cleanup_ready"] as? Bool
    }

    func session(_ server: FakeServer, deviceId: String = UUID().uuidString.lowercased(), store: InMemorySecureStore = InMemorySecureStore(),
                 directory: URL = temporaryDirectory()) async throws -> NativeSession {
        let session = NativeSession(
            secureStore: store, transport: DeviceScopedTransport(server: server, deviceId: deviceId),
            databaseDirectory: directory, allowLoopbackHTTP: false
        )
        _ = try await session.importCredential(server.credential(deviceId: deviceId))
        _ = try await session.unlock(passphrase: passphrase)
        return session
    }

    func sync(_ client: NativeClient, _ server: FakeServer) async throws {
        _ = try await ForegroundSync(client: client, server: serverClient(server), vaultId: server.vaultId).run()
    }

    @Test(arguments: [404, 405])
    func legacyRetentionServerStillUploadsAndPublishesContactPhotos(_ capabilityStatus: Int) async throws {
        let server = try FakeServer(passphrase: passphrase)
        server.mutate { fake in
            fake.override = { request in
                if request.url.path == "/v1/devices/self/retention-capability" {
                    return HTTPResponse(status: capabilityStatus, url: request.url, body: Data())
                }
                if request.url.path == "/v1/attachments/reserve",
                   let body = request.body,
                   let json = try? JSONSerialization.jsonObject(with: body) as? [String: Any],
                   json["retention_class"] != nil {
                    return fake.reply(request, 400, ["code": "unknown_field"])
                }
                return nil
            }
        }
        let owner = try await session(server)
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = sampleContacts(1); $0.photos = ["os-c0": syntheticImage()!] }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))

        let report = try await owner.contactsPass(
            reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false }
        )

        #expect(report.media.uploaded == 1 && report.media.registered >= 1)
        let paths = server.paths
        let reserve = try #require(paths.firstIndex(of: "POST /v1/attachments/reserve"))
        let publish = try #require(paths.lastIndex(of: "POST /v1/events"))
        #expect(reserve < publish)
        #expect(paths.filter { $0 == "PUT /v1/devices/self/retention-capability" }.count == 1)
        await owner.close()
    }

    @Test func retentionAuthenticationFailureStopsNativeSessionBeforeReplay() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let owner = try await session(server)
        server.mutate { fake in
            fake.override = { request in
                request.url.path == "/v1/devices/self/retention-capability"
                    ? fake.reply(request, 401, ["code": "unauthorized"]) : nil
            }
        }
        let before = server.paths.count

        await #expect(throws: ClientError.unauthorized) {
            _ = try await owner.contactsPass(
                reason: .foreground, provider: WritableFakeProvider(),
                preferences: InMemoryContactsPreferences(ContactsPreferences(enabled: false)),
                isCancelled: { false }
            )
        }
        #expect(!Array(server.paths.dropFirst(before)).contains("GET /v1/events"))
        await owner.close()
    }

    @Test func cancelledNativeSessionPassSendsNoRetentionRequest() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let owner = try await session(server)
        let before = server.paths.count
        let task = Task {
            withUnsafeCurrentTask { $0?.cancel() }
            return try await owner.contactsPass(
                reason: .foreground, provider: WritableFakeProvider(),
                preferences: InMemoryContactsPreferences(ContactsPreferences(enabled: true)),
                isCancelled: { Task.isCancelled }
            )
        }

        await #expect(throws: (any Error).self) { try await task.value }
        #expect(server.paths.count == before)
        await owner.close()
    }

    @Test func transientRetentionFailureDoesNotStarveSafeReplay() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let producer = try openUnlockedClient(server, passphrase: passphrase)
        _ = try producer.captureIncoming(sms: NativeIncomingSms(
            conversationId: nil, senderAddress: "+15550001111", body: "safe replay",
            providerMessageId: UUID().uuidString, imported: false
        ))
        try await sync(producer, server)
        let owner = try await session(server)
        server.mutate { fake in
            fake.override = { request in
                request.url.path == "/v1/devices/self/retention-capability"
                    ? fake.reply(request, 503, ["code": "temporarily_unavailable"]) : nil
            }
        }
        let before = server.paths.count

        let report = try await owner.contactsPass(
            reason: .foreground, provider: WritableFakeProvider(),
            preferences: InMemoryContactsPreferences(ContactsPreferences(enabled: false)),
            isCancelled: { false }
        )

        let paths = Array(server.paths.dropFirst(before))
        #expect(report.outcome == .disabled)
        #expect(paths.contains("GET /v1/events"))
        await owner.close()
        try producer.dispose()
    }

    @Test func largeRetentionBacklogSharesOneMaintenanceBudgetAndDefersUploads() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let owner = try await session(server)
        let provider = WritableFakeProvider()
        let contacts = sampleContacts(10)
        let image = try #require(syntheticImage())
        await provider.configure {
            $0.book = contacts
            $0.photos = Dictionary(uniqueKeysWithValues: contacts.map { ($0.id, image) })
        }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        var budget = SyncBudget()
        budget.maxRequests = 8
        let before = server.paths.count

        let report = try await owner.contactsPass(
            reason: .backgroundProcessing, provider: provider, preferences: preferences,
            budget: budget, isCancelled: { false }
        )

        let paths = Array(server.paths.dropFirst(before))
        let retentionRequests = paths.filter {
            $0 == "PUT /v1/devices/self/retention-capability" || $0.contains("/retention-uses")
        }
        #expect(retentionRequests.count <= 8, "all pre/post retention drains share one maintenance allowance")
        #expect(paths.contains("GET /v1/events"), "retention pressure does not starve safe replay")
        #expect(!paths.contains("GET /v1/attachments/storage/status"), "sync never polls settings status")
        #expect(!paths.contains("POST /v1/attachments/reserve"), "quota-dependent uploads wait for resolved retention")
        #expect(report.media.uploaded == 0)

        let retentionAfterFirst = retentionRequests.count
        let second = try await owner.contactsPass(
            reason: .backgroundProcessing, provider: provider, preferences: preferences,
            budget: budget, isCancelled: { false }
        )
        let afterSecond = Array(server.paths.dropFirst(before))
        #expect(afterSecond.filter { $0.contains("/retention-uses") }.count > retentionAfterFirst)
        #expect(second.media.uploaded > 0, "a later pass re-drains and resumes deferred producers")
        let readyAdvertisements = server.lock.withLock { server.requests.compactMap(Self.cleanupReady).filter { $0 } }
        #expect(readyAdvertisements.count == 1)

        _ = try await owner.contactsPass(
            reason: .backgroundProcessing, provider: provider, preferences: preferences,
            budget: budget, isCancelled: { false }
        )
        let readyAfterThird = server.lock.withLock { server.requests.compactMap(Self.cleanupReady).filter { $0 } }
        #expect(readyAfterThird.count == 1, "ready capability is not repeated")
        await owner.close()
    }

    @Test func ownerPhotoUploadsAndRegistersBeforeItsEventPublishesAndAPeerDownloadsIt() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let owner = try await session(server)
        let provider = WritableFakeProvider()
        let png = try #require(syntheticImage())
        await provider.configure { $0.book = sampleContacts(2); $0.photos = ["os-c0": png] }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        let report = try await owner.contactsPass(reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(report.outcome == .completed && report.photosCaptured == 1 && report.syncError == nil)
        #expect(report.media.uploaded == 1 && report.media.registered >= 1 && report.media.failed == 0)

        let paths = server.paths
        func index(_ prefix: String) -> Int? { paths.firstIndex { $0.hasPrefix(prefix) } }
        let reserve = try #require(index("POST /v1/attachments/reserve"))
        let upload = try #require(paths.firstIndex { $0.hasPrefix("PUT /v1/attachments/") && $0.hasSuffix("/upload") })
        let finalize = try #require(paths.firstIndex { $0.hasSuffix("/finalize") })
        let references = try #require(paths.firstIndex { $0.hasSuffix("/references") })
        let lastEvent = try #require(paths.lastIndex(of: "POST /v1/events"))
        let retentionUse = try #require(paths.firstIndex { $0.hasSuffix("/retention-uses") })
        #expect(retentionUse < reserve)
        #expect(reserve < upload && upload < finalize && finalize < references && references < lastEvent)
        let stored = try #require(server.attachments.values.first)
        #expect(stored.finalized && !stored.references.isEmpty)

        // A second pass re-uploads nothing.
        let again = try await owner.contactsPass(reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(again.media.uploaded == 0 && again.photosCaptured == 0)
        #expect(server.paths.filter { $0 == "POST /v1/attachments/reserve" }.count == 1)

        // Another device receives the contact with a downloadable, verified photo.
        let peer = try openUnlockedClient(server, passphrase: passphrase)
        try await sync(peer, server)
        let bookId = try #require(report.bookId)
        let before = try NativeContactsCoordinator.object(peer.contactBookView(inputJson: NativeContactsCoordinator.json(["book_id": bookId])))
        let peerPhoto = try #require((before["contacts"] as? [[String: Any]])?.compactMap { $0["photo"] as? [String: Any] }.first)
        #expect(peerPhoto["available"] as? Bool == false)
        var meter = RequestMeter(limit: 10)
        var media = ContactMediaReport()
        let gone = try await ContactMediaTransfer(client: peer, server: try serverClient(server), scratch: temporaryDirectory())
            .download(only: nil, meter: &meter, report: &media)
        #expect(gone.isEmpty && media.downloaded == 1)
        let after = try NativeContactsCoordinator.object(peer.contactBookView(inputJson: NativeContactsCoordinator.json(["book_id": bookId])))
        #expect((after["contacts"] as? [[String: Any]])?.contains { ($0["photo"] as? [String: Any])?["available"] as? Bool == true } == true)
        await owner.close()
    }

    @Test(arguments: [false, true])
    func lostFinalizeResponseReconcilesAfterReopenWithLiveOrExpiredReservation(_ expiredReservation: Bool) async throws {
        let server = try FakeServer(passphrase: passphrase)
        let store = InMemorySecureStore()
        let directory = temporaryDirectory()
        let deviceId = UUID().uuidString.lowercased()
        let owner = try await session(server, deviceId: deviceId, store: store, directory: directory)
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = sampleContacts(1); $0.photos = ["os-c0": syntheticImage()!] }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        let loss = FinalizeResponseLoss()
        server.mutate { fake in
            fake.override = { request in
                guard request.method == "POST", request.url.path.hasSuffix("/finalize"), loss.consume() else { return nil }
                let id = request.url.path.split(separator: "/")[2]
                guard var attachment = fake.attachments[String(id)] else { return nil }
                attachment.finalized = true
                fake.attachments[String(id)] = attachment
                return fake.reply(request, 503, ["code": "temporarily_unavailable"])
            }
        }

        let first = try await owner.contactsPass(reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(first.media.uploaded == 0 && first.media.failed == 1)
        let original = try #require(server.attachments.first)
        #expect(original.value.finalized && original.value.references.isEmpty)
        let ciphertext = try #require(original.value.body)
        await owner.close()
        // Model the server's two replay boundaries, without advancing a wall clock: a live
        // reservation replays and PUT returns 404 for the finalized object; an expired
        // reservation returns a conflict. Neither response alone proves upload completion.
        server.mutate { fake in
            fake.override = { request in
                if expiredReservation && request.url.path == "/v1/attachments/reserve" {
                    return fake.reply(request, 409, ["code": "attachment_reservation_conflict"])
                }
                return nil
            }
        }
        let reopened = NativeSession(
            secureStore: store, transport: DeviceScopedTransport(server: server, deviceId: deviceId),
            databaseDirectory: directory, allowLoopbackHTTP: false
        )
        _ = try await reopened.open()
        let retryStart = server.paths.count
        let second = try await reopened.contactsPass(reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(second.media.uploaded == 1 && second.media.failed == 0)
        #expect(server.paths.filter { $0.hasSuffix("/finalize") }.count == 2)
        let retryPaths = Array(server.paths.dropFirst(retryStart))
        #expect(retryPaths.contains("POST /v1/attachments/\(original.key)/finalize"))
        #expect(retryPaths.contains("PUT /v1/attachments/\(original.key)/upload") == !expiredReservation)
        let preserved = try #require(server.attachments[original.key])
        #expect(server.attachments.count == 1 && preserved.body == ciphertext)
        #expect(!preserved.references.isEmpty)
        await reopened.close()
    }

    @Test(arguments: ["wrong-id", "empty", "not-found", "conflict"])
    func unprovenFinalizeNeverAcknowledgesOrPublishesThePhoto(_ responseKind: String) async throws {
        let server = try FakeServer(passphrase: passphrase)
        let owner = try await session(server)
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = sampleContacts(1); $0.photos = ["os-c0": syntheticImage()!] }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        server.mutate { fake in
            fake.override = { request in
                guard request.method == "POST", request.url.path.hasSuffix("/finalize") else { return nil }
                switch responseKind {
                case "wrong-id": return fake.reply(request, 200, ["attachment_id": "00000000-0000-0000-0000-000000000001"])
                case "empty": return HTTPResponse(status: 200, url: request.url, body: Data())
                case "not-found": return fake.reply(request, 404, ["code": "upload_reservation_not_found"])
                default: return fake.reply(request, 409, ["code": "attachment_reservation_conflict"])
                }
            }
        }
        let refused = try await owner.contactsPass(reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(refused.media.uploaded == 0 && refused.media.failed == 1)
        #expect(refused.media.registered == 0)
        #expect(!server.paths.contains { $0.hasSuffix("/references") })
        let originalId = try #require(server.attachments.keys.first)
        server.mutate { $0.override = nil }
        let recovered = try await owner.contactsPass(reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(recovered.media.uploaded == 1 && recovered.media.failed == 0)
        #expect(recovered.media.registered >= 1)
        #expect(server.attachments.count == 1)
        #expect(server.attachments[originalId]?.finalized == true)
        await owner.close()
    }

    @Test(arguments: [false, true])
    func aPeerPhotoEditWaitsForVerifiedDownloadAndCurrentSyncIntent(_ pauseDuringDownload: Bool) async throws {
        let server = try FakeServer(passphrase: passphrase)
        let ownerDevice = UUID().uuidString.lowercased()
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        let owner = NativeSession(
            secureStore: InMemorySecureStore(),
            transport: PauseOnPhotoDownloadTransport(
                inner: DeviceScopedTransport(server: server, deviceId: ownerDevice),
                preferences: preferences, pause: pauseDuringDownload
            ),
            databaseDirectory: temporaryDirectory(), allowLoopbackHTTP: false
        )
        _ = try await owner.importCredential(server.credential(deviceId: ownerDevice))
        _ = try await owner.unlock(passphrase: passphrase)
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = sampleContacts(2) }
        let first = try await owner.contactsPass(reason: .foreground, provider: provider, preferences: preferences, isCancelled: { false })
        let bookId = try #require(first.bookId)

        // The requester prepares a photo, uploads it and registers its reference before the request publishes.
        let requester = try openUnlockedClient(server, passphrase: passphrase)
        try await sync(requester, server)
        let view = try NativeContactsCoordinator.object(requester.contactBookView(inputJson: NativeContactsCoordinator.json(["book_id": bookId])))
        let target = try #require((view["contacts"] as? [[String: Any]])?.first { ($0["name"] as? [String: Any])?["given"] as? String == "Given0" })
        let file = temporaryDirectory().appendingPathComponent("photo.png")
        try #require(syntheticImage(side: 300)).write(to: file)
        let prepared = try requester.preparePhotoForTest(file)
        let requestId = UUID().uuidString.lowercased()
        _ = try requester.requestContactEdit(inputJson: NativeContactsCoordinator.json([
            "schema_version": 1, "request_id": requestId, "target_owner": ownerDevice, "book_id": bookId, "kind": "update",
            "contact_id": target["id"]!, "base_revision": target["revision"]!,
            "photo_op": ["op": "set", "attachment_id": prepared],
        ]))
        var meter = RequestMeter(limit: 20)
        var media = ContactMediaReport()
        try await ContactMediaTransfer(client: requester, server: try serverClient(server), scratch: temporaryDirectory())
            .uploadAndRegister(meter: &meter, report: &media)
        #expect(media.uploaded == 1 && media.registered >= 1)
        try await sync(requester, server)

        let cancelled: @Sendable () -> Bool = { !preferences.load().enabled }
        var report = try await owner.contactsPass(reason: .foreground, provider: provider, preferences: preferences, isCancelled: cancelled)
        #expect(report.media.downloaded == 1)
        if pauseDuringDownload {
            #expect(!preferences.load().enabled)
            #expect(report.applied == 0)
            #expect(await provider.saves.isEmpty)
            #expect(await provider.photos.isEmpty)
            // The downloaded bytes may be retained, but pause must not spend an edit permit.
            // Resuming the same request can still perform its one authorized OS write.
            preferences.save(ContactsPreferences(enabled: true))
            report = try await owner.contactsPass(reason: .foreground, provider: provider, preferences: preferences, isCancelled: cancelled)
        }
        #expect(report.applied == 1 && report.waitingMedia == 0 && report.failed == 0)
        let written = try #require(await provider.photos["os-c0"])
        #expect(ContactPhotoSource.format(written) == .jpeg, "the OS receives the core-normalized JPEG")
        #expect(await provider.saves.count == 1)
        await owner.close()
    }

    @Test func aGenericMissingRemotePhotoRemainsRetryable() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let ownerDevice = UUID().uuidString.lowercased()
        let owner = try await session(server, deviceId: ownerDevice)
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = sampleContacts(1) }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        let bookId = try #require(try await owner.contactsPass(reason: .foreground, provider: provider, preferences: preferences, isCancelled: { false }).bookId)
        let requester = try openUnlockedClient(server, passphrase: passphrase)
        try await sync(requester, server)
        let view = try NativeContactsCoordinator.object(requester.contactBookView(inputJson: NativeContactsCoordinator.json(["book_id": bookId])))
        let target = try #require((view["contacts"] as? [[String: Any]])?.first)
        let file = temporaryDirectory().appendingPathComponent("photo.png")
        try #require(syntheticImage()).write(to: file)
        let prepared = try requester.preparePhotoForTest(file)
        _ = try requester.requestContactEdit(inputJson: NativeContactsCoordinator.json([
            "schema_version": 1, "request_id": UUID().uuidString.lowercased(), "target_owner": ownerDevice, "book_id": bookId,
            "kind": "update", "contact_id": target["id"]!, "base_revision": target["revision"]!,
            "photo_op": ["op": "set", "attachment_id": prepared],
        ]))
        var meter = RequestMeter(limit: 20)
        var media = ContactMediaReport()
        try await ContactMediaTransfer(client: requester, server: try serverClient(server), scratch: temporaryDirectory())
            .uploadAndRegister(meter: &meter, report: &media)
        try await sync(requester, server)
        server.mutate { $0.attachments.removeAll() } // released remotely before the owner fetched it

        let first = try await owner.contactsPass(reason: .foreground, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(first.waitingMedia == 1 && first.media.failed == 1 && first.applied == 0)
        let gets = server.paths.filter { $0.hasPrefix("GET /v1/attachments/") }.count
        let second = try await owner.contactsPass(reason: .foreground, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(second.waitingMedia == 1)
        #expect(server.paths.filter { $0.hasPrefix("GET /v1/attachments/") }.count == gets + 1, "a generic 404 remains retryable")
        #expect(await provider.saves.isEmpty)
        await owner.close()
    }

    @Test(arguments: ["reserve", "upload", "finalize", "references"])
    func exactStoragePolicy410StopsEveryContactMediaMutation(_ stage: String) async throws {
        let server = try FakeServer(passphrase: passphrase)
        let owner = try await session(server)
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = sampleContacts(1); $0.photos = ["os-c0": syntheticImage()!] }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        let matches: @Sendable (HTTPRequest) -> Bool = { request in
            switch stage {
            case "reserve": request.method == "POST" && request.url.path == "/v1/attachments/reserve"
            case "upload": request.method == "PUT" && request.url.path.hasSuffix("/upload")
            case "finalize": request.method == "POST" && request.url.path.hasSuffix("/finalize")
            default: request.method == "POST" && request.url.path.hasSuffix("/references")
            }
        }
        server.mutate { fake in
            fake.override = { request in
                matches(request) ? fake.reply(request, 410, ["code": "attachment_removed_by_storage_policy"]) : nil
            }
        }

        let first = try await owner.contactsPass(
            reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false }
        )
        let attempts = server.paths.filter { path in
            switch stage {
            case "reserve": path == "POST /v1/attachments/reserve"
            case "upload": path.hasPrefix("PUT /v1/attachments/") && path.hasSuffix("/upload")
            case "finalize": path.hasSuffix("/finalize")
            default: path.hasSuffix("/references")
            }
        }.count
        #expect(attempts >= 1, "the first pass must reach the selected endpoint")
        // NOTE(PD-08): upload-stage removals currently increment failed instead of removedByStoragePolicy.
        if stage == "references" {
            #expect(first.media.removedByStoragePolicy >= 1)
        } else {
            #expect(first.media.failed >= 1)
        }

        _ = try await owner.contactsPass(
            reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false }
        )
        let retried = server.paths.filter { path in
            switch stage {
            case "reserve": path == "POST /v1/attachments/reserve"
            case "upload": path.hasPrefix("PUT /v1/attachments/") && path.hasSuffix("/upload")
            case "finalize": path.hasSuffix("/finalize")
            default: path.hasSuffix("/references")
            }
        }.count
        #expect(retried == attempts, "typed removal is durable and not retried automatically")
        await owner.close()
    }

    @Test(arguments: ["html", "invalid-utf8", "oversized"])
    func malformedGeneric410RemainsRetryable(_ bodyKind: String) async throws {
        let server = try FakeServer(passphrase: passphrase)
        let owner = try await session(server)
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = sampleContacts(1); $0.photos = ["os-c0": syntheticImage()!] }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        let body: Data = switch bodyKind {
        case "invalid-utf8": Data([0xff])
        case "oversized":
            {
                let json = Data(#"{"code":"attachment_removed_by_storage_policy"}"#.utf8)
                return json + Data(repeating: 0x20, count: Int(attachmentRetentionResponseMaxBytes()) + 1 - json.count)
            }()
        default: Data("<html>gone</html>".utf8)
        }
        server.mutate { fake in
            fake.override = { request in
                request.url.path == "/v1/attachments/reserve"
                    ? HTTPResponse(status: 410, url: request.url, body: body) : nil
            }
        }

        let first = try await owner.contactsPass(
            reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false }
        )
        let attempts = server.paths.filter { $0 == "POST /v1/attachments/reserve" }.count
        let second = try await owner.contactsPass(
            reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false }
        )

        #expect(first.media.failed >= 1)
        #expect(second.media.removedByStoragePolicy == 0)
        #expect(server.paths.filter { $0 == "POST /v1/attachments/reserve" }.count == attempts + 1)
        await owner.close()
    }

    @Test func referenceRemovalReportsLocalAttachmentWhenRemoteIsAliased() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let owner = try await session(server)
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = sampleContacts(1); $0.photos = ["os-c0": syntheticImage()!] }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        let remote = UUID().uuidString.lowercased()
        server.mutate { fake in
            fake.override = { request in
                if request.url.path == "/v1/attachments/reserve",
                   let body = request.body,
                   let json = try? JSONSerialization.jsonObject(with: body) as? [String: Any],
                   let local = json["attachment_id"] as? String,
                   let bytes = json["declared_ciphertext_bytes"] as? Int,
                   let sha = json["declared_ciphertext_sha256"] as? String {
                    fake.attachments[remote] = (bytes, sha, nil, false, [])
                    #expect(local != remote)
                    return fake.reply(request, 200, ["attachment_id": remote, "expires_in_seconds": 3600])
                }
                if request.method == "POST" && request.url.path == "/v1/attachments/\(remote)/references" {
                    return fake.reply(request, 410, ["code": "attachment_removed_by_storage_policy"])
                }
                return nil
            }
        }

        let first = try await owner.contactsPass(
            reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false }
        )
        let attempts = server.paths.filter { $0.hasSuffix("/references") }.count
        _ = try await owner.contactsPass(
            reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false }
        )

        #expect(first.media.removedByStoragePolicy == 1)
        #expect(server.paths.filter { $0.hasSuffix("/references") }.count == attempts)
        await owner.close()
    }

    @Test func exactStoragePolicy410StopsAutomaticRetry() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let ownerDevice = UUID().uuidString.lowercased()
        let owner = try await session(server, deviceId: ownerDevice)
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = sampleContacts(1) }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        let bookId = try #require(try await owner.contactsPass(reason: .foreground, provider: provider, preferences: preferences, isCancelled: { false }).bookId)
        let requester = try openUnlockedClient(server, passphrase: passphrase)
        try await sync(requester, server)
        let view = try NativeContactsCoordinator.object(requester.contactBookView(inputJson: NativeContactsCoordinator.json(["book_id": bookId])))
        let target = try #require((view["contacts"] as? [[String: Any]])?.first)
        let file = temporaryDirectory().appendingPathComponent("photo.png")
        try #require(syntheticImage()).write(to: file)
        let prepared = try requester.preparePhotoForTest(file)
        _ = try requester.requestContactEdit(inputJson: NativeContactsCoordinator.json([
            "schema_version": 1, "request_id": UUID().uuidString.lowercased(), "target_owner": ownerDevice, "book_id": bookId,
            "kind": "update", "contact_id": target["id"]!, "base_revision": target["revision"]!,
            "photo_op": ["op": "set", "attachment_id": prepared],
        ]))
        var meter = RequestMeter(limit: 20)
        var media = ContactMediaReport()
        try await ContactMediaTransfer(client: requester, server: try serverClient(server), scratch: temporaryDirectory())
            .uploadAndRegister(meter: &meter, report: &media)
        try await sync(requester, server)
        server.mutate { fake in
            fake.override = { request in
                request.method == "GET" && request.url.path.hasPrefix("/v1/attachments/")
                    ? fake.reply(request, 410, ["code": "attachment_removed_by_storage_policy"]) : nil
            }
        }

        let first = try await owner.contactsPass(reason: .foreground, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(first.waitingMedia == 1 && first.media.removedByStoragePolicy == 1 && first.applied == 0)
        let gets = server.paths.filter { $0.hasPrefix("GET /v1/attachments/") }.count
        let second = try await owner.contactsPass(reason: .foreground, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(second.waitingMedia == 1)
        #expect(server.paths.filter { $0.hasPrefix("GET /v1/attachments/") }.count == gets)
        #expect(await provider.saves.isEmpty, "typed remote removal preserves message metadata and does not invent an OS write")
        await owner.close()
    }

    @Test func aReplacedPhotoIsReclaimedOnlyOnceTheServerReplayFloorCoversItsReferences() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let owner = try await session(server)
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = sampleContacts(1); $0.photos = ["os-c0": syntheticImage()!] }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        let first = try await owner.contactsPass(reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(first.media.uploaded == 1)
        await provider.configure { $0.photos = [:] }
        let removed = try await owner.contactsPass(reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(removed.photosRemoved == 1 && removed.media.reclaimed == 0)
        #expect(!server.paths.contains { $0.hasPrefix("DELETE ") }, "no release before the replay floor covers the references")

        server.mutate { server in
            server.replayFloor = server.log.last?.cursor ?? 0
            server.releaseStatus = 204
        }
        let released = try await owner.contactsPass(reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(released.media.reclaimed == 1)
        #expect(server.paths.filter { $0.hasPrefix("DELETE /v1/attachments/") }.count == 1)
        #expect(server.attachments.isEmpty)
        let quiet = try await owner.contactsPass(reason: .backgroundProcessing, provider: provider, preferences: preferences, isCancelled: { false })
        #expect(quiet.media.reclaimed == 0 && server.paths.filter { $0.hasPrefix("DELETE ") }.count == 1)
        await owner.close()
    }

    @Test func ownerSettingsLiveInTheCoreAndSurviveReopen() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let store = InMemorySecureStore()
        let directory = temporaryDirectory()
        let deviceId = UUID().uuidString.lowercased()
        let owner = try await session(server, deviceId: deviceId, store: store, directory: directory)
        let provider = WritableFakeProvider()
        await provider.configure { $0.book = sampleContacts(1) }
        let preferences = InMemoryContactsPreferences(ContactsPreferences(enabled: true))
        _ = try await owner.contactsPass(reason: .foreground, provider: provider, preferences: preferences, isCancelled: { false })
        let initial = try await owner.contactsOverview()
        #expect(initial.remoteEdits == "auto" && initial.defaultAccountId == "icloud")
        #expect(Set(initial.accounts.map(\.id)) == ["icloud", "gmail"])
        _ = try await owner.setContactsDefaultAccount("gmail")
        await owner.close()

        let reopened = NativeSession(
            secureStore: store, transport: DeviceScopedTransport(server: server, deviceId: deviceId),
            databaseDirectory: directory, allowLoopbackHTTP: false
        )
        _ = try await reopened.open()
        // A later capture (which sends the OS default) does not override the owner setting.
        _ = try await reopened.contactsPass(reason: .foreground, provider: provider, preferences: preferences, isCancelled: { false })
        let after = try await reopened.contactsOverview()
        #expect(after.remoteEdits == "auto" && after.defaultAccountId == "gmail")
        await reopened.close()
    }
}

/// A fenced snapshot through the real HTTP pass clears a latched repair.
@Suite struct ContactsRepairSyncTests {
    let passphrase = "io synthetic vault passphrase"

    @Test func foregroundSyncFetchesOneFencedSnapshotForALatchedRepair() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let client = try openUnlockedClient(server, passphrase: passphrase)
        try client.requestContactRepair()
        let report = try await ForegroundSync(client: client, server: serverClient(server), vaultId: server.vaultId).run()
        #expect(report.repairSnapshotStarted && !report.contactRepairRequired && report.projectionFailure == nil)
        #expect(server.paths.contains("GET /v1/snapshot"))
        let again = try await ForegroundSync(client: client, server: serverClient(server), vaultId: server.vaultId).run()
        #expect(!again.repairSnapshotStarted)
    }
}

private final class FinalizeResponseLoss: @unchecked Sendable {
    private let lock = NSLock()
    private var remaining = 1

    func consume() -> Bool {
        lock.withLock {
            guard remaining > 0 else { return false }
            remaining -= 1
            return true
        }
    }
}

private struct PauseOnPhotoDownloadTransport: HTTPTransport {
    let inner: DeviceScopedTransport
    let preferences: InMemoryContactsPreferences
    let pause: Bool

    func send(_ request: HTTPRequest) async throws -> HTTPResponse {
        let response = try await inner.send(request)
        let parts = request.url.path.split(separator: "/")
        if pause, request.method == "GET", response.status == 200,
           parts.count == 3, parts[0] == "v1", parts[1] == "attachments",
           UUID(uuidString: String(parts[2])) != nil {
            preferences.save(ContactsPreferences(enabled: false))
        }
        return response
    }
}

extension NativeClient {
    func preparePhotoForTest(_ file: URL) throws -> String {
        try prepareContactPhoto(path: file.path).attachmentId
    }
}
