import Foundation
import Security
import zlib

public enum DiagnosticReportCategory: String, CaseIterable, Sendable, Codable {
    case sending, receiving, rcs_link, typing, contacts, notifications, sync_performance, other
}

public enum OtlpBatchKind: Sendable {
    case report(id: String, category: DiagnosticReportCategory)
    case continuous(streamId: String)
}

public struct BoundedOtlpPayload: Sendable {
    public let gzippedBody: Data
    public let emittedEvents: Int
    public let consumedLines: Int
}

public enum DiagnosticsOtlpSerializer {
    public enum SerializationError: Error { case compression, invalidIdentifier }
    public static let maxReportBodyBytes = 4 * 1024 * 1024
    private static let alphabet = Array("23456789ABCDEFGHJKLMNPQRSTUVWXYZ")
    private static let events = [24: "diagnostic_state", 29: "live_typing", 31: "session_start", 40: "foreground_sync", 41: "wake_hint", 42: "contact_pass", 43: "hosted_auth"]
    private static let fields = [4: "delay_ms", 5: "attempt", 6: "duration_ms", 19: "count", 23: "status", 28: "outcome", 29: "reason", 34: "dropped", 35: "enabled", 74: "wall_clock_ms"]

    public static func generateReportId() -> String {
        var bytes = [UInt8](repeating: 0, count: 8)
        if SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes) != errSecSuccess {
            var rng = SystemRandomNumberGenerator()
            for index in bytes.indices { bytes[index] = UInt8.random(in: .min ... .max, using: &rng) }
        }
        return "PEPPY-" + String(bytes.map { alphabet[Int($0) & 31] })
    }

    public static func gzipCompress(_ data: Data) throws -> Data { try gzip(data, compress: true) }
    public static func gzipDecompress(_ data: Data, maxBytes: Int = maxReportBodyBytes) throws -> Data {
        try gzip(data, compress: false, maxOutputBytes: maxBytes)
    }

    private static func gzip(_ data: Data, compress: Bool, maxOutputBytes: Int? = nil) throws -> Data {
        if let maxOutputBytes, maxOutputBytes < 0 { throw SerializationError.compression }
        var stream = z_stream()
        let result = compress
            ? deflateInit2_(&stream, Z_DEFAULT_COMPRESSION, Z_DEFLATED, MAX_WBITS + 16, 8, Z_DEFAULT_STRATEGY, ZLIB_VERSION, Int32(MemoryLayout<z_stream>.size))
            : inflateInit2_(&stream, MAX_WBITS + 16, ZLIB_VERSION, Int32(MemoryLayout<z_stream>.size))
        guard result == Z_OK else { throw SerializationError.compression }
        defer { if compress { deflateEnd(&stream) } else { inflateEnd(&stream) } }
        var output = Data()
        try data.withUnsafeBytes { input in
            guard data.count <= Int(UInt32.max) else { throw SerializationError.compression }
            stream.next_in = UnsafeMutablePointer(mutating: input.bindMemory(to: Bytef.self).baseAddress)
            stream.avail_in = uInt(data.count)
            var chunk = [UInt8](repeating: 0, count: 16384)
            var status: Int32 = Z_OK
            repeat {
                let produced = chunk.withUnsafeMutableBytes { buffer in
                    stream.next_out = buffer.bindMemory(to: Bytef.self).baseAddress
                    stream.avail_out = uInt(buffer.count)
                    status = compress ? deflate(&stream, Z_FINISH) : inflate(&stream, Z_NO_FLUSH)
                    return buffer.count - Int(stream.avail_out)
                }
                guard status == Z_OK || status == Z_STREAM_END else { throw SerializationError.compression }
                if let maxOutputBytes, maxOutputBytes - output.count < produced { throw SerializationError.compression }
                output.append(contentsOf: chunk.prefix(produced))
            } while status != Z_STREAM_END
        }
        return output
    }

    public static func serializeGzippedOtlp(lines: [String], appVersion: String, environment: String, kind: OtlpBatchKind, nowEpochNanos: UInt64) throws -> (data: Data, eventCount: Int) {
        let payload = try serializeBoundedGzipped(lines: lines, appVersion: appVersion, environment: environment, kind: kind, nowEpochNanos: nowEpochNanos)
        return (payload.gzippedBody, payload.emittedEvents)
    }

    public static func serializeBoundedGzipped(lines: [String], appVersion: String, environment: String, kind: OtlpBatchKind, nowEpochNanos: UInt64) throws -> BoundedOtlpPayload {
        func encode(_ selected: [String]) throws -> (Data, Int) {
            try serializeOtlp(lines: selected, appVersion: appVersion, environment: environment, kind: kind, nowEpochNanos: nowEpochNanos)
        }
        var (data, count) = try encode(lines)
        if data.count < maxReportBodyBytes {
            return BoundedOtlpPayload(gzippedBody: try gzipCompress(data), emittedEvents: count, consumedLines: lines.count)
        }
        var low = 0
        var high = lines.count
        switch kind {
        case .continuous:
            while low < high {
                let mid = (low + high + 1) / 2
                if try encode(Array(lines.prefix(mid))).0.count < maxReportBodyBytes { low = mid } else { high = mid - 1 }
            }
            guard low > 0 else { return BoundedOtlpPayload(gzippedBody: Data(), emittedEvents: 0, consumedLines: min(1, lines.count)) }
            (data, count) = try encode(Array(lines.prefix(low)))
            return BoundedOtlpPayload(gzippedBody: try gzipCompress(data), emittedEvents: count, consumedLines: low)
        case .report:
            let removalOrder = lines.indices.filter { !lines[$0].hasPrefix("event=31 ") } + lines.indices.filter { lines[$0].hasPrefix("event=31 ") }
            func remaining(_ removed: Int) -> [String] {
                let excluded = Set(removalOrder.prefix(removed))
                return lines.enumerated().compactMap { excluded.contains($0.offset) ? nil : $0.element }
            }
            while low < high {
                let mid = (low + high) / 2
                if try encode(remaining(mid)).0.count < maxReportBodyBytes { high = mid } else { low = mid + 1 }
            }
            (data, count) = try encode(remaining(low))
            return BoundedOtlpPayload(gzippedBody: try gzipCompress(data), emittedEvents: count, consumedLines: lines.count)
        }
    }

    private static let versionCharacters: Set<Character> = Set("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_.:/-")

    /// Keeps the value to plain token characters. SemVer build metadata such as `+` becomes `-`, so `1.2.3+build.4` serializes as `1.2.3-build.4`.
    private static func sanitizedAppVersion(_ value: String) -> String {
        let sanitized = String(value.map { versionCharacters.contains($0) ? $0 : "-" }.prefix(64))
        return sanitized.isEmpty ? "unknown" : sanitized
    }

    /// Splits a valid record into its space-separated `key=value` parts. Returns nil for lines the serializer must skip.
    private static func recordParts(_ line: String) -> [[String]]? {
        guard line.utf8.count <= 512, line.range(of: #"^event=[0-9]+ session=[0-9]+ timestamp_ms=[0-9]+ trace=[0-9]+(?: [0-9]+=-?[0-9]+)*\z"#, options: .regularExpression) != nil else { return nil }
        return line.split(separator: " ").map { $0.split(separator: "=", maxSplits: 1).map(String.init) }
    }

    private static func serializeOtlp(lines: [String], appVersion: String, environment: String, kind: OtlpBatchKind, nowEpochNanos: UInt64) throws -> (Data, Int) {
        func stringAttribute(_ key: String, _ value: String) -> [String: Any] {
            ["key": key, "value": ["stringValue": value]]
        }
        func intAttribute(_ key: String, _ value: String) -> [String: Any] {
            ["key": key, "value": ["intValue": value]]
        }
        func unsignedAttribute(_ key: String, _ value: UInt64) -> [String: Any] {
            value > UInt64(Int64.max) ? stringAttribute(key, String(value)) : intAttribute(key, String(value))
        }
        func token(_ value: String) -> Bool {
            value.range(of: #"^[A-Za-z0-9_.:/-]{1,64}$"#, options: .regularExpression) != nil
        }
        guard environment == "production" || environment == "development" else { throw SerializationError.invalidIdentifier }
        var base = [stringAttribute("peppy.app_version", sanitizedAppVersion(appVersion))]
        let ingest: String
        switch kind {
        case let .report(id, category):
            guard token(id) else { throw SerializationError.invalidIdentifier }
            ingest = "report"
            base += [stringAttribute("peppy.report_id", id), stringAttribute("peppy.category", category.rawValue)]
        case let .continuous(streamId):
            guard token(streamId) else { throw SerializationError.invalidIdentifier }
            ingest = "continuous"
            base.append(stringAttribute("peppy.stream_id", streamId))
        }
        // Report batches may hold lines from several launches. Each session is rebased to its earliest line in the batch,
        // so the client timestamp reads as elapsed time. Continuous lines are already elapsed since launch.
        var sessionOrigins: [String: UInt64] = [:]
        if case .report = kind {
            for parts in lines.compactMap(recordParts) where parts.count >= 4 {
                guard let timestamp = UInt64(parts[2][1]) else { continue }
                let session = parts[1][1]
                sessionOrigins[session] = min(sessionOrigins[session] ?? .max, timestamp)
            }
        }
        var anchors: [String: (Int64, Int64)] = [:]
        var records: [[String: Any]] = []
        for line in lines {
            guard let parts = recordParts(line), parts.count >= 4, let event = Int(parts[0][1]), let name = events[event], let timestamp = UInt64(parts[2][1]), let trace = UInt64(parts[3][1]) else { continue }
            let session = parts[1][1]
            var attributes = base + [
                stringAttribute("peppy.session_token", session),
                unsignedAttribute("peppy.client_timestamp_ms", timestamp - (sessionOrigins[session] ?? 0)),
                intAttribute("peppy.event_code", parts[0][1]),
                stringAttribute("peppy.event_name", name),
                unsignedAttribute("peppy.trace_seq", trace)
            ]
            for pair in parts.dropFirst(4) {
                guard let code = Int(pair[0]), let name = fields[code], Int64(pair[1]) != nil else { continue }
                attributes.append(intAttribute("peppy.field.\(name)", pair[1]))
                if event == 31, code == 74, let wall = Int64(pair[1]), let signedTimestamp = Int64(exactly: timestamp) { anchors[session] = (signedTimestamp, wall) }
            }
            if let anchor = anchors[session], let signedTimestamp = Int64(exactly: timestamp) {
                let (delta, overflow1) = signedTimestamp.subtractingReportingOverflow(anchor.0)
                let (wall, overflow2) = anchor.1.addingReportingOverflow(delta)
                if !overflow1 && !overflow2 { attributes.append(intAttribute("peppy.estimated_wall_clock_ms", String(wall))) }
            }
            records.append(["timeUnixNano": String(nowEpochNanos), "body": ["stringValue": ""], "attributes": attributes])
        }
        let resource = [
            stringAttribute("service.namespace", "peppy"),
            stringAttribute("service.name", "peppy-client-diagnostics"),
            stringAttribute("deployment.environment", environment),
            stringAttribute("client.platform", "ios"),
            stringAttribute("diagnostics.ingest_kind", ingest)
        ]
        let payload: [String: Any] = ["resourceLogs": [["resource": ["attributes": resource], "scopeLogs": [["scope": ["name": "peppy.diagnostics", "version": "1"], "logRecords": records]]]]]
        return (try JSONSerialization.data(withJSONObject: payload), records.count)
    }
}
