import Foundation
#if canImport(PeppyBindings)
import PeppyBindings
#endif

extension NativeContactsCoordinator {
    // MARK: Photos

    /// Bounded photo work: the history backlog first, then the sweep. The checkpoint is saved
    /// as it advances, so an expired task resumes where it stopped.
    func photoWork(
        book: [String: Any], bookId: String, budget: ContactsPhotoBudget, checkpoint: inout ContactsCheckpoint,
        report: inout ContactsSyncReport, isCancelled: @escaping @Sendable () -> Bool
    ) async throws {
        var reads = 0
        var examined = 0
        var consumed = 0
        do {
            while consumed < checkpoint.pendingPhotoKeys.count, reads < budget.reads, !isCancelled() {
                let key = checkpoint.pendingPhotoKeys[consumed]
                guard try await checkPhoto(sourceKey: key, core: nil, book: book, bookId: bookId, reads: &reads, report: &report, isCancelled: isCancelled) else { break }
                consumed += 1
                if examined % 20 == 0 {
                    checkpoint.pendingPhotoKeys.removeFirst(consumed)
                    consumed = 0
                    try writeCheckpoint(bookId, checkpoint)
                }
                examined += 1
            }
        } catch {
            if consumed > 0 { checkpoint.pendingPhotoKeys.removeFirst(consumed) }
            throw error
        }
        if consumed > 0 { checkpoint.pendingPhotoKeys.removeFirst(consumed) }
        while checkpoint.sweepActive, reads < budget.reads, examined < budget.sweep, !isCancelled() {
            let page = try Self.object(client.contactBookView(inputJson: Self.json([
                "book_id": bookId, "offset": checkpoint.sweepOffset, "limit": 50,
            ])))
            let contacts = page["contacts"] as? [[String: Any]] ?? []
            if contacts.isEmpty {
                checkpoint.sweepActive = false
                break
            }
            for item in contacts {
                guard reads < budget.reads, examined < budget.sweep, !isCancelled() else { break }
                if let contactId = item["id"] as? String,
                   let context = try? sourceContext(bookId: bookId, contactId: contactId) {
                    guard try await checkPhoto(sourceKey: context.sourceKey, core: context, book: book, bookId: bookId,
                                               reads: &reads, report: &report, isCancelled: isCancelled) else { break }
                }
                checkpoint.sweepOffset += 1
                examined += 1
            }
            try writeCheckpoint(bookId, checkpoint)
        }
    }

    /// Compares the OS photo with the owner-local fingerprint and captures a change. An explicit
    /// `null` photo is sent only when the OS confirms the contact has none.
    func checkPhoto(
        sourceKey: String, core: SourceContext?, book: [String: Any], bookId: String, reads: inout Int,
        report: inout ContactsSyncReport, isCancelled: @escaping @Sendable () -> Bool
    ) async throws -> Bool {
        let contact = try await provider.contact(id: sourceKey)
        guard !isCancelled() else { return false }
        guard let contact else { return true }
        let context: SourceContext
        if let core {
            context = core
        } else if let found = try? sourceContext(bookId: bookId, sourceKey: sourceKey) {
            context = found
        } else {
            return true
        }
        let storedHash = context.provenance["photo_source_hash"] as? String
        let corePhoto = context.observed["photo"] != nil && !(context.observed["photo"] is NSNull)
        var observed: ContactPhotoRead = .none
        if contact.hasImage {
            reads += 1
            observed = try await provider.photo(id: sourceKey, thumbnail: false)
            guard !isCancelled() else { return false }
        }
        switch observed {
        case .none:
            guard corePhoto || storedHash != nil else { return true }
            do {
                _ = try capture(book: book, entries: [Self.entry(contact, photo: .remove, hash: nil)])
                report.photosRemoved += 1
            } catch MobileBindingsError.InvalidRequest {
                report.photoFailures += 1
            }
        case .tooLarge:
            report.photoFailures += 1
        case let .data(data):
            let hash = ContactPhotoSource.sourceHash(data)
            if hash == storedHash && corePhoto { return true }
            guard let attachmentId = prepare(data) else { report.photoFailures += 1; return true }
            do {
                _ = try capture(book: book, entries: [Self.entry(contact, photo: .set(attachmentId), hash: hash)])
                report.photosCaptured += 1
            } catch MobileBindingsError.InvalidRequest {
                // One malformed provider image must not keep the bounded photo sweep at this key.
                report.photoFailures += 1
            }
        }
        return true
    }

    /// OS bytes → core normalizer (bounded, encrypted, tracked). Nil when the image is unusable.
    func prepare(_ data: Data) -> String? {
        guard let input = try? ContactPhotoSource.normalizerInput(data) else { return nil }
        let file = scratch.appendingPathComponent("\(UUID().uuidString).img")
        defer { try? FileManager.default.removeItem(at: file) }
        do {
            try FileManager.default.createDirectory(at: scratch, withIntermediateDirectories: true)
            try input.write(to: file, options: [.atomic])
            return try client.prepareContactPhoto(path: file.path).attachmentId
        } catch {
            return nil
        }
    }

    func removeInactivePhotoScratch() throws {
        guard FileManager.default.fileExists(atPath: scratch.path) else { return }
        for file in try FileManager.default.contentsOfDirectory(at: scratch, includingPropertiesForKeys: nil) {
            guard file.pathExtension == "img", UUID(uuidString: file.deletingPathExtension().lastPathComponent) != nil else { continue }
            try FileManager.default.removeItem(at: file)
        }
    }

    enum EntryPhoto { case keep, set(String), remove }

    /// A platform entry: text fields, optional photo intent and owner-local provenance.
    static func entry(_ contact: PlatformContact, photo: EntryPhoto, hash: String?) -> [String: Any] {
        var fields = ContactsCoreMapping.fields(contact)
        var provenance: [String: Any] = [:]
        if let container = contact.containerId { provenance["account_id"] = container }
        switch photo {
        case .keep: break
        case let .set(id):
            fields["photo"] = ["attachment_id": id]
            provenance["photo_source_hash"] = hash ?? NSNull()
        case .remove:
            fields["photo"] = NSNull()
            provenance["photo_source_hash"] = NSNull()
        }
        var entry: [String: Any] = ["source_key": contact.id, "fields": fields]
        if !provenance.isEmpty { entry["provenance"] = provenance }
        return entry
    }

    static func textEntry(_ contact: PlatformContact) -> [String: Any] { entry(contact, photo: .keep, hash: nil) }
}
