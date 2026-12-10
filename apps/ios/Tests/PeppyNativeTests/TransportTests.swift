import Foundation
import Testing
#if canImport(XCTest)
import XCTest
#endif
@testable import PeppyNative

/// Serves canned responses to `URLSessionTransport` without a network.
final class StubProtocol: URLProtocol, @unchecked Sendable {
    struct Reply: Sendable {
        let status: Int
        let headers: [String: String]
        let body: Data
        let hang: Bool
        var started: (@Sendable () -> Void)? = nil
    }
    private static let lock = NSLock()
    nonisolated(unsafe) private static var replies: [String: Reply] = [:]

    static func set(_ reply: Reply?, for host: String) {
        lock.withLock { replies[host] = reply }
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        guard let host = request.url?.host, let reply = Self.lock.withLock({ Self.replies[host] }) else {
            client?.urlProtocol(self, didFailWithError: URLError(.resourceUnavailable))
            return
        }
        reply.started?()
        if reply.hang { return }
        let http = HTTPURLResponse(url: request.url!, statusCode: reply.status, httpVersion: "HTTP/1.1", headerFields: reply.headers)!
        client?.urlProtocol(self, didReceive: http, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: reply.body)
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

@Suite struct TransportTests {
    func transport() -> URLSessionTransport {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [StubProtocol.self]
        return URLSessionTransport(configuration: configuration)
    }

    func request(host: String, limit: Int = 1024) -> HTTPRequest {
        HTTPRequest(method: "GET", url: URL(string: "https://\(host)/v1/vault")!, headers: [:], body: nil, maxResponseBytes: limit)
    }

    @Test func boundedBodiesAreReturned() async throws {
        let host = UUID().uuidString.lowercased() + ".example.test"
        defer { StubProtocol.set(nil, for: host) }
        StubProtocol.set(.init(status: 200, headers: [:], body: Data("{\"ok\":true}".utf8), hang: false), for: host)
        let response = try await transport().send(request(host: host))
        #expect(response.status == 200 && response.body == Data("{\"ok\":true}".utf8))
    }

    @Test func oversizedBodiesAreDiscarded() async throws {
        let host = UUID().uuidString.lowercased() + ".example.test"
        defer { StubProtocol.set(nil, for: host) }
        StubProtocol.set(.init(status: 200, headers: [:], body: Data(repeating: 0x41, count: 2048), hang: false), for: host)
        await #expect(throws: ClientError.responseTooLarge(limit: 1024)) { try await transport().send(request(host: host)) }
        StubProtocol.set(.init(status: 200, headers: ["Content-Length": "4096"], body: Data(repeating: 0x41, count: 4096), hang: false), for: host)
        await #expect(throws: ClientError.responseTooLarge(limit: 1024)) { try await transport().send(request(host: host)) }
    }

    @Test func redirectResponsesAreRefused() async throws {
        let host = UUID().uuidString.lowercased() + ".example.test"
        defer { StubProtocol.set(nil, for: host) }
        StubProtocol.set(.init(status: 302, headers: ["Location": "https://evil.example.test/"], body: Data(), hang: false), for: host)
        await #expect(throws: ClientError.redirectRefused) { try await transport().send(request(host: host)) }
        let followed = await RedirectRefusal().urlSession(
            URLSession.shared,
            task: URLSession.shared.dataTask(with: URL(string: "https://push.example.test")!),
            willPerformHTTPRedirection: HTTPURLResponse(url: URL(string: "https://push.example.test")!, statusCode: 302, httpVersion: nil, headerFields: nil)!,
            newRequest: URLRequest(url: URL(string: "https://evil.example.test")!)
        )
        #expect(followed == nil)
    }

    @Test func cancellingTheTaskCancelsTheRequest() async throws {
        let host = UUID().uuidString.lowercased() + ".example.test"
        defer { StubProtocol.set(nil, for: host) }
        let transport = transport()
        let started = AsyncStream<Void>.makeStream()
        StubProtocol.set(.init(status: 200, headers: [:], body: Data(), hang: true, started: { started.continuation.yield(()) }), for: host)
        let task = Task { try await transport.send(request(host: host)) }
        defer { task.cancel(); started.continuation.finish() }
        var iterator = started.stream.makeAsyncIterator()
        _ = await iterator.next()
        task.cancel()
        await #expect(throws: ClientError.canceled) { try await task.value }
    }
}

#if canImport(XCTest)
final class RequestDiagnosticsTests: XCTestCase {
    func testEnrollmentAuthoritiesAreRedactedWithoutChangingWireHeaders() {
        let (headers, request, diagnostics) = requestDiagnosticsFixture()
        for secret in headers.values {
            for diagnostic in diagnostics { XCTAssertFalse(diagnostic.contains(secret)) }
        }
        XCTAssertEqual(request.headers, headers)
    }
}
#else
@Suite struct RequestDiagnosticsTests {
    @Test func enrollmentAuthoritiesAreRedactedWithoutChangingWireHeaders() {
        let (headers, request, diagnostics) = requestDiagnosticsFixture()
        for secret in headers.values {
            for diagnostic in diagnostics { #expect(!diagnostic.contains(secret)) }
        }
        #expect(request.headers == headers)
    }
}
#endif

private func requestDiagnosticsFixture() -> ([String: String], HTTPRequest, [String]) {
        let headers = [
            "Authorization": "bearer-secret",
            "pEpPy-Account-Session": "account-secret",
            "Peppy-Instance-Session": "instance-secret",
            "Peppy-Claim-Secret": "claim-secret",
            "Peppy-Vault-Request": "request-secret",
        ]
        let request = HTTPRequest(method: "GET", url: URL(string: "https://example.test")!,
                                  headers: headers, body: nil, maxResponseBytes: 1024)
        let diagnostics = [String(describing: request), String(reflecting: request),
                           String(describing: Mirror(reflecting: request).children.map { $0.value })]
        return (headers, request, diagnostics)
}
