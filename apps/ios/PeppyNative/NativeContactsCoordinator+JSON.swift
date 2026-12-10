import Foundation
#if canImport(PeppyBindings)
import PeppyBindings
#endif

extension NativeContactsCoordinator {
    // MARK: JSON

    func call(_ method: (String) throws -> String, _ input: [String: Any]) throws -> [String: Any] {
        try Self.object(method(Self.json(input)))
    }

    static func json(_ value: [String: Any]) throws -> String {
        try ContactsJSON.encode(value)
    }

    static func object(_ text: String) throws -> [String: Any] {
        try ContactsJSON.object(text)
    }
}
