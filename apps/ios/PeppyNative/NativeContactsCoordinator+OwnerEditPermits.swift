import Foundation
#if canImport(PeppyBindings)
import PeppyBindings
#endif

extension NativeContactsCoordinator {
    // MARK: Owner edit permits

    func processRequests(
        book: [String: Any], bookId: String, access: ContactsAccess, checkpoint: inout ContactsCheckpoint,
        report: inout ContactsSyncReport, isCancelled: @escaping @Sendable () -> Bool
    ) async throws {
        let listed = try Self.object(client.listContactRequestsJson(input: Self.json(["book_id": bookId])))
        let open: Set<String> = ["requested", "approved", "applying", "outcome_unknown", "awaiting_approval"]
        let now = Int(Date().timeIntervalSince1970)
        checkpoint.pruneDead(now: now)
        for row in listed["requests"] as? [[String: Any]] ?? [] {
            guard !isCancelled() else { return }
            guard row["kind"] as? String != "scan_deletions", let id = row["request_id"] as? String,
                  let state = row["state"] as? String, open.contains(state) else { continue }
            var permit = try call(client.nextContactApplyPermit, ["schema_version": 1, "request_id": id])
            if permit["status"] as? String == "waiting_media", let attachment = permit["attachment_id"] as? String {
                // The photo must be downloaded and verified locally before the core issues a permit.
                guard let media, !checkpoint.isDead(attachment, now: now) else { report.waitingMedia += 1; continue }
                let gone = try await media.transfer.download(only: [attachment], meter: &media.meter, report: &media.report)
                if gone.contains(attachment) { checkpoint.deadDownloads[attachment] = now }
                guard !isCancelled() else { return }
                permit = try call(client.nextContactApplyPermit, ["schema_version": 1, "request_id": id])
            }
            switch permit["status"] as? String {
            case "permit":
                guard let request = permit["request"] as? [String: Any] else { throw ContactsCoordinatorError.invalidCoreResponse("permit") }
                let outcome = await apply(request: request, current: permit["current"] as? [String: Any], requestId: id, book: book, bookId: bookId, access: access, isCancelled: isCancelled)
                try record(outcome, requestId: id, report: &report)
            case "outcome_unknown":
                try await settleUnknown(permit, requestId: id, book: book, bookId: bookId, access: access, report: &report, isCancelled: isCancelled)
            case "awaiting_approval":
                report.awaitingApproval.append(id)
            case "waiting_media":
                report.waitingMedia += 1
            default:
                break
            }
        }
    }

    /// Never re-issues a write. Settles only with OS evidence: a delete whose contact is gone, or a
    /// create whose recorded pre-write evidence identifies exactly one new contact (or none).
    private func settleUnknown(
        _ permit: [String: Any], requestId: String, book: [String: Any], bookId: String, access: ContactsAccess,
        report: inout ContactsSyncReport, isCancelled: @escaping @Sendable () -> Bool
    ) async throws {
        guard access == .full, let request = permit["request"] as? [String: Any] else { report.outcomeUnknown += 1; return }
        switch request["kind"] as? String {
        case "delete":
            if let key = (permit["source"] as? [String: Any])?["source_key"] as? String,
               try await provider.contact(id: key) == nil,
               try await provider.access() == .full {
                try record(.applied(source: nil), requestId: requestId, report: &report)
                return
            }
        case "create":
            if let before = ((permit["evidence"] as? [String: Any])?["before_source_ids"] as? [String]).map(Set.init),
               let now = try? await createMatches(request, isCancelled: isCancelled), now.complete {
                let created = Set(now.contacts.map(\.id)).subtracting(before)
                if created.count == 1, let id = created.first, let contact = try await provider.contact(id: id) {
                    try record(.applied(source: try await observedEntry(contact, photo: Self.photoAttachment(request).map(EntryPhoto.set) ?? .keep)),
                               requestId: requestId, report: &report)
                    return
                }
            }
        default:
            break
        }
        report.outcomeUnknown += 1
    }

    enum ApplyOutcome {
        case applied(source: [String: Any]?)
        case unknown
        case failed(String)
    }

    static func photoAttachment(_ request: [String: Any]) -> String? {
        let value = (request["photo_op"] as? [String: Any])?["attachment_id"] ?? request["photo"]
        if let id = value as? String { return id }
        return (value as? [String: Any])?["attachment_id"] as? String
    }

    /// Plaintext of a locally verified contact photo for an OS write.
    func photoBytes(_ attachmentId: String) throws -> Data {
        let handle = try client.openNativePlaintextFile(attachmentId: attachmentId)
        defer { try? handle.dispose() }
        let data = try Data(contentsOf: URL(fileURLWithPath: try handle.nativePlaintextPath()))
        guard data.count <= ContactsLimits.maxPhotoBytes else { throw ContactsAdapterError.photoTooLarge(byteCount: data.count) }
        return data
    }

    /// Performs one permitted platform write and gathers post-write OS evidence.
    func apply(request: [String: Any], current: [String: Any]? = nil, requestId: String, book: [String: Any], bookId: String, access: ContactsAccess, isCancelled: @escaping @Sendable () -> Bool = { Task.isCancelled }) async -> ApplyOutcome {
        guard !isCancelled() else { return .failed("canceled") }
        do {
            let kind = request["kind"] as? String
            let photoOp = (request["photo_op"] as? [String: Any])?["op"] as? String
            var photoId: String?
            let photo: ContactPhotoChange
            switch photoOp {
            case "remove": photo = .remove
            case "set":
                guard let id = Self.photoAttachment(request) else { return .failed("invalid_request") }
                photoId = id
                guard let bytes = try? photoBytes(id) else { return .failed("photo_unavailable") }
                photo = .set(bytes)
            case nil:
                if kind == "create", let id = Self.photoAttachment(request) {
                    photoId = id
                    guard let bytes = try? photoBytes(id) else { return .failed("photo_unavailable") }
                    photo = .set(bytes)
                } else {
                    photo = .keep
                }
            default: return .failed("invalid_request")
            }
            let result: ContactsWriteResult
            var sourceKey: String?
            switch kind {
            case "create":
                var fields = request
                for key in ["schema_version", "request_id", "target_owner", "book_id", "kind", "contact_id", "base_revision",
                            "expected_old", "patches", "photo_op", "expires_at", "provenance", "photo"] { fields.removeValue(forKey: key) }
                if let notes = fields["notes"] as? String, !notes.isEmpty { return .failed("unsupported_field") }
                let contact = ContactsCoreMapping.platform(fields, id: "", knownItemIds: [:], useDisplayNameFallback: true)
                // Pre-write evidence lets an interrupted create be settled later without a retry.
                if access == .full, let before = try? await createMatches(request, verifyPhoto: false, isCancelled: isCancelled), before.complete, before.contacts.count <= 200 {
                    guard !isCancelled() else { return .failed("canceled") }
                    // Best effort: without evidence an interrupted create simply stays outcome-unknown.
                    _ = try? call(client.contactApplyEvidenceJson, [
                        "schema_version": 1, "request_id": requestId, "before_source_ids": before.contacts.map(\.id),
                    ])
                }
                let container = try settings(bookId: bookId)["default_account_id"] as? String ?? book["default_account_id"] as? String
                guard !isCancelled() else { return .failed("canceled") }
                result = try await provider.save(.create(contact: contact, containerId: container, photo: photo))
            case "update":
                guard let contactId = request["contact_id"] as? String else { return .failed("invalid_request") }
                let context = try sourceContext(bookId: bookId, contactId: contactId)
                sourceKey = context.sourceKey
                guard let fresh = try await provider.contact(id: context.sourceKey) else { return .failed(access == .limited ? "out_of_grant" : "not_found") }
                guard !isCancelled() else { return .failed("canceled") }
                guard currentMatches(fresh, current: current, context: context) else {
                    _ = try? capture(book: book, entries: [Self.textEntry(fresh)])
                    return .failed("stale_item")
                }
                if photoOp != nil, !(await photoMatches(fresh, current: current, context: context)) {
                    var reads = 0
                    var report = ContactsSyncReport(outcome: .partial)
                    if !isCancelled() { _ = try? await checkPhoto(sourceKey: context.sourceKey, core: context, book: book, bookId: bookId, reads: &reads, report: &report, isCancelled: isCancelled) }
                    return .failed("stale_item")
                }
                let desired = try ContactsCoreMapping.applying(
                    request["patches"] as? [[String: Any]] ?? [], to: ContactsCoreMapping.fields(fresh), fieldSources: context.fieldSources
                )
                var contact = ContactsCoreMapping.platform(
                    desired, id: context.sourceKey, knownItemIds: ContactsCoreMapping.nativeIds(context.fieldSources)
                )
                ContactsCoreMapping.preserveUnrepresentedNativeValues(from: fresh, in: &contact, patches: request["patches"] as? [[String: Any]] ?? [])
                guard !isCancelled() else { return .failed("canceled") }
                result = try await provider.save(.update(id: context.sourceKey, contact: contact, photo: photo))
            case "delete":
                guard let contactId = request["contact_id"] as? String else { return .failed("invalid_request") }
                let context = try sourceContext(bookId: bookId, contactId: contactId)
                guard let fresh = try await provider.contact(id: context.sourceKey) else { return .failed(access == .limited ? "out_of_grant" : "not_found") }
                guard !isCancelled() else { return .failed("canceled") }
                guard currentMatches(fresh, current: current, context: context) else {
                    _ = try? capture(book: book, entries: [Self.textEntry(fresh)])
                    return .failed("stale_item")
                }
                guard await photoMatches(fresh, current: current, context: context) else { return .failed("stale_item") }
                guard !isCancelled() else { return .failed("canceled") }
                result = try await provider.save(.delete(id: context.sourceKey))
                switch result {
                case .applied, .notFound: return .applied(source: nil)
                default: break
                }
            default:
                return .failed("invalid_request")
            }
            switch result {
            case let .applied(id):
                guard let written = try? await provider.contact(id: sourceKey ?? id) else { return .unknown }
                let photoState: EntryPhoto = switch photo {
                case .keep: .keep
                case .remove: .remove
                case .set: photoId.map(EntryPhoto.set) ?? .keep
                }
                do { return .applied(source: try await observedEntry(written, photo: photoState)) }
                catch { return .unknown }
            case .outcomeUnknown: return .unknown
            case .outOfGrant: return .failed("out_of_grant")
            case .readOnly: return .failed("read_only_account")
            case .notFound: return .failed("not_found")
            }
        } catch ContactsCoreMapping.PatchError.unsupported {
            return .failed("unsupported_field")
        } catch ContactsCoreMapping.PatchError.missingItem {
            return .failed("stale_item")
        } catch ContactsAdapterError.photoTooLarge {
            return .failed("photo_too_large")
        } catch {
            // Contacts framework save requests are atomic: a thrown save did not write. Errors after a
            // write are reported as `.applied`/`.unknown` above, never as failures.
            return .failed("platform_error")
        }
    }

    func createMatches(_ request: [String: Any], verifyPhoto: Bool = true, isCancelled: @escaping @Sendable () -> Bool) async throws -> ContactsFetch {
        let all = try await provider.fetchAll(isCancelled: isCancelled)
        let expected = ContactsCoreMapping.platform(request, id: "", knownItemIds: [:], useDisplayNameFallback: true)
        let expectedPhoto = try (verifyPhoto ? Self.photoAttachment(request) : nil).map {
            ContactPhotoSource.sourceHash(try photoBytes($0))
        }
        var matches: [PlatformContact] = []
        for candidate in all.contacts where ContactsCoreMapping.createContentMatches(candidate, expected) {
            if isCancelled() { return ContactsFetch(contacts: matches, complete: false) }
            if let expectedPhoto {
                guard case let .data(bytes) = try await provider.photo(id: candidate.id, thumbnail: false),
                      ContactPhotoSource.sourceHash(bytes) == expectedPhoto else { continue }
            }
            matches.append(candidate)
            if matches.count > 200 { return ContactsFetch(contacts: matches, complete: false, limitExceeded: true) }
        }
        // Before-write evidence intentionally includes all text matches, even with a different
        // photo, so changing an existing contact's image cannot make it look newly created.
        return ContactsFetch(contacts: matches, complete: all.complete && !all.limitExceeded, limitExceeded: all.limitExceeded)
    }

    private func currentMatches(_ fresh: PlatformContact, current: [String: Any]?, context: SourceContext) -> Bool {
        guard let current else { return false }
        let mapped = ContactsCoreMapping.coreBody(observed: ContactsCoreMapping.fields(fresh), fieldSources: context.fieldSources)
        return ContactsCoreMapping.modeledBody(mapped) == ContactsCoreMapping.modeledBody(current)
    }

    private func photoMatches(_ fresh: PlatformContact, current: [String: Any]?, context: SourceContext) async -> Bool {
        let stored = context.provenance["photo_source_hash"] as? String
        let hasStoredPhoto = current?["photo"] != nil && !(current?["photo"] is NSNull)
        guard fresh.hasImage else { return stored == nil && !hasStoredPhoto }
        guard let observed = try? await provider.photo(id: fresh.id, thumbnail: false),
              case let .data(bytes) = observed else { return false }
        return stored == ContactPhotoSource.sourceHash(bytes)
    }

    /// The post-write platform entry for `observed_source`: OS text plus the photo intent, with the
    /// fingerprint of the bytes the OS now holds.
    func observedEntry(_ contact: PlatformContact, photo: EntryPhoto) async throws -> [String: Any] {
        switch photo {
        case .keep:
            return Self.entry(contact, photo: photo, hash: nil)
        case .remove:
            guard !contact.hasImage else { throw ContactsCoordinatorError.invalidCoreResponse("photo removal not observed") }
            return Self.entry(contact, photo: .remove, hash: nil)
        case let .set(requested):
            guard case let .data(bytes) = try await provider.photo(id: contact.id, thumbnail: false) else {
                throw ContactsCoordinatorError.invalidCoreResponse("saved photo unavailable")
            }
            let hash = ContactPhotoSource.sourceHash(bytes)
            let reference: String
            if hash == ContactPhotoSource.sourceHash(try photoBytes(requested)) {
                reference = requested
            } else {
                // The OS may re-encode or replace the image. Publish what was actually read,
                // never pair the requested attachment with a different provider fingerprint.
                guard let actual = prepare(bytes) else { throw ContactsCoordinatorError.invalidCoreResponse("saved photo invalid") }
                reference = actual
            }
            return Self.entry(contact, photo: .set(reference), hash: hash)
        }
    }

    func record(_ outcome: ApplyOutcome, requestId: String, report: inout ContactsSyncReport) throws {
        var input: [String: Any] = ["schema_version": 1, "request_id": requestId]
        switch outcome {
        case let .applied(source):
            input["outcome"] = "applied"
            if let source { input["observed_source"] = source }
            report.applied += 1
        case .unknown:
            input["outcome"] = "unknown"
            report.outcomeUnknown += 1
        case let .failed(reason):
            input["outcome"] = "failed"
            input["reason"] = reason
            report.failed += 1
        }
        _ = try call(client.reconcileContactApply, input)
    }
}
