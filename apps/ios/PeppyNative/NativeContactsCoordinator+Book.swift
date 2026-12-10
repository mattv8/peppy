import Foundation
#if canImport(PeppyBindings)
import PeppyBindings
#endif

extension NativeContactsCoordinator {
    // MARK: Book

    struct OwnedBook: Equatable { let id: String; let generation: String }

    enum ResolvedSelection {
        case selected(book: OwnedBook?, id: String, inherited: Bool)
        case wait
        case unavailable
    }

    /// The pass's book from the core selection. An owned book that is gone when read (retired since
    /// the selection) is reselected once and never replaced by a new id.
    static func resolveSelection(
        select: () throws -> NativeContactBookSelection, book: (String) throws -> OwnedBook?
    ) throws -> ResolvedSelection {
        for _ in 0..<2 {
            switch try select() {
            case let .owned(bookId):
                if let existing = try book(bookId) { return .selected(book: existing, id: bookId, inherited: false) }
            case let .inherited(bookId, _):
                return .selected(book: try book(bookId), id: bookId, inherited: true)
            case .wait: return .wait
            case .mint: return .selected(book: nil, id: UUID().uuidString.lowercased(), inherited: false)
            }
        }
        return .unavailable
    }

    func ownedBook() throws -> OwnedBook? {
        let books = try Self.object(client.listContactBooksJson())["books"] as? [[String: Any]] ?? []
        return books.lazy.filter { $0["owner_device_id"] as? String == deviceId && $0["state"] as? String != "retired" }
            .compactMap { book -> OwnedBook? in
                guard let id = book["id"] as? String, let generation = book["generation"] as? String else { return nil }
                return OwnedBook(id: id, generation: generation)
            }
            .first
    }

    func book(_ id: String) throws -> OwnedBook? {
        let books = try Self.object(client.listContactBooksJson())["books"] as? [[String: Any]] ?? []
        guard let book = books.first(where: { $0["id"] as? String == id && $0["state"] as? String != "retired" }),
              let generation = book["generation"] as? String else { return nil }
        return OwnedBook(id: id, generation: generation)
    }

    /// The raw native book. No policy is sent (the core default is Auto and owner settings win);
    /// `default_account_id` is the OS default, which an owner setting overrides while listed.
    func bookBody(
        id: String, generation: String, access: ContactsAccess, containers: [ContactContainer], state: String? = nil
    ) -> [String: Any] {
        var book: [String: Any] = [
            "id": id, "owner_device_id": deviceId, "generation": generation,
            "state": state ?? Self.bookState(access),
            // Notes need an entitlement this app does not hold.
            "capabilities": ["read": access.mayRead, "write": access.mayRead, "photo": true, "notes": false, "birthday": true, "scan_request": true],
            "accounts": containers.map { ["id": $0.id, "name": $0.name, "writable": true] as [String: Any] },
        ]
        if let fallback = containers.first(where: \.isDefault)?.id { book["default_account_id"] = fallback }
        return book
    }

    static func bookState(_ access: ContactsAccess) -> String {
        switch access {
        case .full: "active"
        case .limited: "limited"
        case .denied, .restricted, .notDetermined: "unavailable"
        }
    }

    /// Captures one bounded batch of platform entries; returns core contact IDs in input order.
    @discardableResult
    func capture(book: [String: Any], entries: [[String: Any]]) throws -> [String] {
        precondition(entries.count <= Self.batchSize)
        let out = try call(client.capturePlatformContactsJson, ["schema_version": 1, "book": book, "contacts": entries])
        let ids = (out["contacts"] as? [[String: Any]] ?? []).compactMap { $0["id"] as? String }
        guard ids.count == entries.count else { throw ContactsCoordinatorError.invalidCoreResponse("capture") }
        return ids
    }

    struct SourceContext {
        let sourceKey: String
        let observed: [String: Any]
        let fieldSources: [[String: Any]]
        let provenance: [String: Any]
    }

    func sourceContext(bookId: String, contactId: String) throws -> SourceContext {
        try sourceContext(["schema_version": 1, "book_id": bookId, "contact_id": contactId])
    }

    func sourceContext(bookId: String, sourceKey: String) throws -> SourceContext {
        try sourceContext(["schema_version": 1, "book_id": bookId, "source_key": sourceKey])
    }

    func sourceContext(_ input: [String: Any]) throws -> SourceContext {
        let out = try call(client.contactSourceContextJson, input)
        guard let key = out["source_key"] as? String, let observed = out["observed"] as? [String: Any] else {
            throw ContactsCoordinatorError.invalidCoreResponse("source context")
        }
        return SourceContext(
            sourceKey: key, observed: observed, fieldSources: out["field_sources"] as? [[String: Any]] ?? [],
            provenance: out["provenance"] as? [String: Any] ?? [:]
        )
    }
}
