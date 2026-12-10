import Foundation
#if canImport(PeppyBindings)
import PeppyBindings
#endif

extension NativeContactsCoordinator {
    // MARK: Checkpoint

    func readCheckpoint(_ bookId: String) throws -> ContactsCheckpoint {
        let out = try call(client.contactScanStateJson, ["schema_version": 1, "book_id": bookId])
        return ContactsCheckpoint(json: out["checkpoint"] as? [String: Any])
    }

    func writeCheckpoint(_ bookId: String, _ checkpoint: ContactsCheckpoint) throws {
        _ = try call(client.contactScanStateJson, ["schema_version": 1, "book_id": bookId, "checkpoint": checkpoint.json])
    }

    // MARK: Remote scan requests

    /// The core owns request identity and durable state. Native passes only report provider facts.
    func setScanRequestCapability(bookId: String, enabled: Bool) throws {
        _ = try call(client.setContactScanRequestCapability, ["book_id": bookId, "enabled": enabled])
    }

    func hasPendingRemoteScan(bookId: String) throws -> Bool {
        let pending = try call(client.pendingContactSyncScans, ["book_id": bookId])
        return !(pending["requests"] as? [[String: Any]] ?? []).isEmpty
    }

    func reportPendingScanBlocked(bookId: String, reason: String) throws {
        guard try hasPendingRemoteScan(bookId: bookId) else { return }
        _ = try call(client.reportContactSyncBlocked, ["book_id": bookId, "reason": reason])
    }

    // MARK: Settings and approvals (core-only, never an OS write)

    func overview() throws -> ContactsOverview {
        var overview = ContactsOverview()
        let books = try Self.object(client.listContactBooksJson())["books"] as? [[String: Any]] ?? []
        guard let book = books.first(where: { $0["owner_device_id"] as? String == deviceId && $0["state"] as? String != "retired" }),
              let id = book["id"] as? String
        else { return overview }
        overview.bookId = id
        overview.state = book["state"] as? String
        overview.contactCount = book["contact_count"] as? Int
        let settings = try settings(bookId: id)
        overview.remoteEdits = settings["effective_remote_edits"] as? String
            ?? book["effective_remote_edits"] as? String ?? "auto"
        overview.defaultAccountId = settings["default_account_id"] as? String
        overview.accounts = (settings["accounts"] as? [[String: Any]] ?? []).compactMap { account in
            guard let id = account["id"] as? String else { return nil }
            return ContactsAccount(id: id, name: account["name"] as? String ?? id, writable: account["writable"] as? Bool ?? true)
        }
        let listed = try Self.object(client.listContactRequestsJson(input: Self.json(["book_id": id])))
        let open: Set<String> = ["requested", "approved", "applying", "outcome_unknown", "awaiting_approval"]
        overview.pending = (listed["requests"] as? [[String: Any]] ?? []).compactMap { row in
            guard let state = row["state"] as? String, open.contains(state) else { return nil }
            let kind = row["kind"] as? String ?? "update"
            let isScan = kind == "scan_deletions"
            guard let id = (isScan ? row["scan_id"] : row["request_id"]) as? String else { return nil }
            let expires = (row["expires_at"] as? NSNumber).map { Date(timeIntervalSince1970: $0.doubleValue) }
            return ContactsPendingRequest(
                id: id, state: state, requester: row["requester"] as? String ?? "", expiresAt: expires, kind: kind,
                displayName: row["display_name"] as? String, fieldPaths: row["field_paths"] as? [String] ?? [],
                isScanHold: isScan, count: row["count"] as? Int, sampleNames: row["sample_names"] as? [String] ?? []
            )
        }
        return overview
    }

    func settings(bookId: String) throws -> [String: Any] {
        try Self.object(client.contactSettingsJson(input: Self.json(["book_id": bookId])))
    }

    func setRemoteEdits(_ mode: String) throws {
        guard ["auto", "confirm", "off"].contains(mode), let book = try ownedBook() else {
            throw ContactsCoordinatorError.invalidCoreResponse("no owned contact book")
        }
        _ = try Self.object(client.contactSettingsJson(input: Self.json(["book_id": book.id, "policy": ["remote_edits": mode]])))
    }

    /// The account for new contacts is an owner setting in the core (a listed, writable account).
    func setDefaultAccount(_ accountId: String) throws {
        guard let book = try ownedBook() else { throw ContactsCoordinatorError.invalidCoreResponse("no owned contact book") }
        _ = try Self.object(client.contactSettingsJson(input: Self.json(["book_id": book.id, "default_account_id": accountId])))
    }

    /// Edit requests are decided by `request_id`; mass-disappearance holds by `scan_id`.
    func decide(_ id: String, approve: Bool, scanHold: Bool = false) throws {
        _ = try Self.object(client.contactApprovalJson(input: Self.json([scanHold ? "scan_id" : "request_id": id, "approve": approve])))
    }

    func retire() throws {
        guard let book = try ownedBook() else { return }
        try retire(book)
    }

    func retire(_ book: OwnedBook) throws {
        let body = bookBody(id: book.id, generation: book.generation, access: .denied, containers: [], state: "retired")
        _ = try capture(book: body, entries: [])
    }

    func retireSupersededBooks() {
        do { _ = try client.retireSupersededContactBooks() }
        catch { NSLog("Peppy contact book retirement failed") }
    }
}
