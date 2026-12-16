import Foundation
import Testing
@testable import PeppyNative

@Suite struct DiagnosticsTests {
    @Test func recordingIsAlwaysOnWithoutAnySettingsVisit() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let log = DiagnosticsLog(directory: directory)
        try await log.record(event: 40)
        let lines = await log.retainedLines()
        #expect(lines.contains { $0.hasPrefix("event=31 ") })
        #expect(lines.contains { $0.hasPrefix("event=40 ") })
        #expect(FileManager.default.fileExists(atPath: directory.appendingPathComponent("current.log").path))
    }


    @Test func gzipAndReportIdentifiers() throws {
        let id = DiagnosticsOtlpSerializer.generateReportId()
        #expect(id.range(of: "^PEPPY-[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{8}$", options: .regularExpression) != nil)
        let data = Data("diagnostics".utf8)
        let compressed = try DiagnosticsOtlpSerializer.gzipCompress(data)
        #expect(Array(compressed.prefix(2)) == [0x1f, 0x8b])
        #expect(try DiagnosticsOtlpSerializer.gzipDecompress(compressed) == data)
    }

    @Test func gzipDecompressRejectsPayloadExceedingMaxBytes() throws {
        let payload = Data(repeating: 1, count: 1024)
        let smallCompressed = try DiagnosticsOtlpSerializer.gzipCompress(payload)
        #expect(try DiagnosticsOtlpSerializer.gzipDecompress(smallCompressed, maxBytes: 1024) == payload)
        #expect(throws: DiagnosticsOtlpSerializer.SerializationError.compression) {
            try DiagnosticsOtlpSerializer.gzipDecompress(smallCompressed, maxBytes: 512)
        }
        #expect(throws: DiagnosticsOtlpSerializer.SerializationError.compression) {
            try DiagnosticsOtlpSerializer.gzipDecompress(smallCompressed, maxBytes: -1)
        }
        let oversized = Data(repeating: 0, count: 4 * 1024 * 1024 + 1)
        let compressed = try DiagnosticsOtlpSerializer.gzipCompress(oversized)
        #expect(throws: DiagnosticsOtlpSerializer.SerializationError.compression) {
            try DiagnosticsOtlpSerializer.gzipDecompress(compressed)
        }
    }

    @Test func repairsInvalidLinesAndSpoolIsBounded() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let file = directory.appendingPathComponent("current.log")
        try ("bad\n" + String(repeating: "x", count: 513) + "\n").write(to: file, atomically: true, encoding: .utf8)
        let log = DiagnosticsLog(directory: directory)
        try await log.setEnabled(true)
        #expect(await log.droppedEvents == 2)
        try await log.accept("not a record")
        #expect(await log.droppedEvents == 3)
        await log.setAutoShareActive(true)
        let line = "event=40 session=1 timestamp_ms=1 trace=1" + String(repeating: " 4=123456789", count: 35)
        for _ in 0..<1300 { try await log.accept(line) }
        let batch = await log.peekSpoolBatch()
        #expect(batch.reduce(0) { $0 + $1.utf8.count + 1 } <= 512 * 1024)
        #expect(batch.count < 1300)
        await log.acknowledgeSpoolBatch(count: 2)
        // The next batch starts at the third line and stays within the continuous batch cap.
        let next = await log.peekSpoolBatch()
        #expect(next.first == batch[2])
        #expect(next.reduce(0) { $0 + $1.utf8.count + 1 } <= 512 * 1024)
        await log.clearSpool()
        #expect(await log.peekSpoolBatch().isEmpty)
    }

    @Test func rotationAndExportAreBounded() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let line = "event=40 session=1 timestamp_ms=1 trace=1" + String(repeating: " 4=123456789", count: 35) + "\n"
        let nearlyFull = String(repeating: line, count: (2 * 1024 * 1024) / line.utf8.count)
        try nearlyFull.write(to: directory.appendingPathComponent("current.log"), atomically: true, encoding: .utf8)
        let log = DiagnosticsLog(directory: directory)
        try await log.setEnabled(true)
        try await log.accept(String(line.dropLast()))
        #expect(FileManager.default.fileExists(atPath: directory.appendingPathComponent("previous.log").path))
        #expect(try await log.snapshot().utf8.count <= 4 * 1024 * 1024)
    }

    @Test func otlpResourceAndWallClock() throws {
        let result = try DiagnosticsOtlpSerializer.serializeGzippedOtlp(
            lines: ["event=31 session=123 timestamp_ms=100 trace=0 74=1000", "event=40 session=123 timestamp_ms=120 trace=1 19=3"],
            appVersion: "1.0", environment: "production", kind: .report(id: "PEPPY-23456789", category: .typing), nowEpochNanos: 42)
        #expect(result.eventCount == 2)
        let data = try DiagnosticsOtlpSerializer.gzipDecompress(result.data)
        let json = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let resources = try #require(json["resourceLogs"] as? [[String: Any]])
        let resource = try #require(resources[0]["resource"] as? [String: Any])
        #expect((resource["attributes"] as? [[String: Any]])?.count == 5)
        let scopes = try #require(resources[0]["scopeLogs"] as? [[String: Any]])
        let records = try #require(scopes[0]["logRecords"] as? [[String: Any]])
        #expect((records[1]["body"] as? [String: String])?["stringValue"] == "")
        let attributes = try #require(records[1]["attributes"] as? [[String: Any]])
        let wall = try #require(attributes.first { $0["key"] as? String == "peppy.estimated_wall_clock_ms" })
        #expect((wall["value"] as? [String: String])?["intValue"] == "1020")
    }

    @Test func buildMetadataInAppVersionIsSanitized() throws {
        let line = ["event=40 session=1 timestamp_ms=1 trace=1"]
        let plus = try DiagnosticsOtlpSerializer.serializeGzippedOtlp(
            lines: line, appVersion: "1.2.3+build.4", environment: "production", kind: .continuous(streamId: "stream"), nowEpochNanos: 1)
        let empty = try DiagnosticsOtlpSerializer.serializeGzippedOtlp(
            lines: line, appVersion: "", environment: "production", kind: .continuous(streamId: "stream"), nowEpochNanos: 1)

        #expect(plus.eventCount == 1)
        let json = String(decoding: try DiagnosticsOtlpSerializer.gzipDecompress(plus.data), as: UTF8.self)
        #expect(json.contains("\"stringValue\":\"1.2.3-build.4\""))
        let emptyJson = String(decoding: try DiagnosticsOtlpSerializer.gzipDecompress(empty.data), as: UTF8.self)
        #expect(emptyJson.contains("\"stringValue\":\"unknown\""))
    }

    @Test func unsignedOverflowUsesStringValue() throws {
        let result = try DiagnosticsOtlpSerializer.serializeGzippedOtlp(
            lines: ["event=40 session=1 timestamp_ms=\(UInt64.max) trace=\(UInt64.max)"],
            appVersion: "1", environment: "production", kind: .continuous(streamId: "stream"), nowEpochNanos: 1)
        let json = String(decoding: try DiagnosticsOtlpSerializer.gzipDecompress(result.data), as: UTF8.self)
        #expect(json.contains("\"stringValue\":\"\(UInt64.max)\""))
        #expect(!json.contains("\"intValue\":\"\(UInt64.max)\""))
    }

    @Test func boundedPayloadTrimsReportAndContinuous() throws {
        let anchor = "event=31 session=1 timestamp_ms=1 trace=0 74=1000"
        let dense = "event=40 session=1 timestamp_ms=2 trace=1" + String(repeating: " 4=123456789", count: 35)
        let lines = [anchor] + Array(repeating: dense, count: 2500)
        for kind in [OtlpBatchKind.report(id: "report", category: .other), .continuous(streamId: "stream")] {
            let result = try DiagnosticsOtlpSerializer.serializeBoundedGzipped(
                lines: lines, appVersion: "1", environment: "production", kind: kind, nowEpochNanos: 1)
            let json = try DiagnosticsOtlpSerializer.gzipDecompress(result.gzippedBody)
            #expect(json.count < DiagnosticsOtlpSerializer.maxReportBodyBytes)
            #expect(result.emittedEvents < lines.count)
            switch kind {
            case .report:
                #expect(result.consumedLines == lines.count)
                #expect(String(decoding: json, as: UTF8.self).contains("session_start"))
            case .continuous:
                #expect(result.consumedLines == result.emittedEvents)
                #expect(result.consumedLines < lines.count)
            }
        }
    }

    @Test func spoolEvictionAndAcknowledgementRemainFIFO() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let log = DiagnosticsLog(directory: directory)
        try await log.setEnabled(true)
        await log.setAutoShareActive(true)
        var expected: [String] = []
        var bytes = 0
        for index in 0..<3000 {
            let line = "event=40 session=1 timestamp_ms=1 trace=\(index)" + String(repeating: " 4=123456789", count: 35)
            try await log.accept(line)
            expected.append(line)
            bytes += line.utf8.count + 1
            while bytes > DiagnosticsLog.autoShareSpoolBytes { bytes -= expected.removeFirst().utf8.count + 1 }
            if index == 1600 {
                let batch = await log.peekSpoolBatch()
                #expect(batch == Array(expected.prefix(batch.count)))
                await log.acknowledgeSpoolBatch(count: 100)
                for line in expected.prefix(100) { bytes -= line.utf8.count + 1 }
                expected.removeFirst(100)
            }
        }
        while !expected.isEmpty {
            let batch = await log.peekSpoolBatch()
            #expect(!batch.isEmpty)
            guard !batch.isEmpty else { break }
            #expect(batch == Array(expected.prefix(batch.count)))
            await log.acknowledgeSpoolBatch(count: batch.count)
            expected.removeFirst(batch.count)
        }
        #expect(await log.peekSpoolBatch().isEmpty)
    }

    @Test func clearReapsOnlyDiagnosticsExports() async throws {
        let temporary = FileManager.default.temporaryDirectory
        let directory = temporary.appendingPathComponent(UUID().uuidString)
        let export = temporary.appendingPathComponent("peppy-diagnostics-\(UUID().uuidString).log.txt")
        let unrelated = temporary.appendingPathComponent("unrelated-\(UUID().uuidString).txt")
        defer {
            try? FileManager.default.removeItem(at: directory)
            try? FileManager.default.removeItem(at: export)
            try? FileManager.default.removeItem(at: unrelated)
        }
        try Data().write(to: export)
        try Data().write(to: unrelated)
        try await DiagnosticsLog(directory: directory).clear()
        #expect(!FileManager.default.fileExists(atPath: export.path))
        #expect(FileManager.default.fileExists(atPath: unrelated.path))
    }

    @Test func acknowledgementAccountsForEvictionAfterPeek() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let log = DiagnosticsLog(directory: directory)
        try await log.setEnabled(true)
        await log.setAutoShareActive(true)
        let suffix = String(repeating: " 4=123456789", count: 35)
        for index in 0..<1200 {
            try await log.accept("event=40 session=1 timestamp_ms=1 trace=\(index)" + suffix)
        }
        let batch = await log.peekSpoolBatch()
        for index in 1200..<1300 {
            try await log.accept("event=40 session=1 timestamp_ms=1 trace=\(index)" + suffix)
        }
        await log.acknowledgeSpoolBatch(count: 200)
        let afterAck = await log.peekSpoolBatch()
        #expect(batch.count > 200)
        if batch.count > 200 { #expect(afterAck.first == batch[200]) }
    }

    @Test func recordsAndStateUseElapsedTimeNotBootUptime() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let uptime = UptimeSource(86_400.0)
        let log = DiagnosticsLog(directory: directory, uptime: { uptime.now })
        try await log.setEnabled(true)
        uptime.advance(by: 2.5)
        try await log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])

        let lines = await log.retainedLines()
        #expect(lines.contains { $0.hasPrefix("event=31 ") && $0.contains(" timestamp_ms=0 trace=0 ") })
        #expect(lines.contains { $0.hasPrefix("event=40 ") && $0.contains(" timestamp_ms=2500 trace=0 6=3") })
        #expect(await log.stateLine().contains(" timestamp_ms=2500 trace=0 "))
        #expect(!lines.joined().contains("timestamp_ms=86400"))
    }

    @Test func retainedForeignSessionsAreRebasedAndRepairedOnDisk() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let previous = directory.appendingPathComponent("previous.log")
        let current = directory.appendingPathComponent("current.log")
        try "event=31 session=999 timestamp_ms=86400100 trace=0 74=1700000000100\n".write(to: previous, atomically: true, encoding: .utf8)
        try "event=40 session=999 timestamp_ms=86400350 trace=1\n".write(to: current, atomically: true, encoding: .utf8)
        let log = DiagnosticsLog(directory: directory, uptime: { 86_400.0 })

        #expect(await log.retainedLines() == [
            "event=31 session=999 timestamp_ms=0 trace=0 74=1700000000100",
            "event=40 session=999 timestamp_ms=250 trace=1",
        ])
        // The first accepted write repairs the files, so later launches keep the elapsed values.
        try await log.setEnabled(true)
        #expect(try String(contentsOf: previous, encoding: .utf8).contains("event=31 session=999 timestamp_ms=0 trace=0 74=1700000000100\n"))
        #expect(try String(contentsOf: current, encoding: .utf8).contains("event=40 session=999 timestamp_ms=250 trace=1\n"))
    }

    @Test func staleActivationAndStopAreRefusedByNewerGeneration() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let log = DiagnosticsLog(directory: directory)
        try await log.setEnabled(true)

        // A newer generation has already stopped the spool: an older activation is refused and nothing is spooled.
        await log.deactivateAutoShare(forGenerationAtMost: 5)
        #expect(await log.activateAutoShare(generation: 4) == false)
        try await log.accept("event=40 session=1 timestamp_ms=1 trace=1")
        #expect(await log.peekSpoolBatch().isEmpty)

        // A newer generation armed recording: an older stop is refused and recording stays on.
        try await log.setEnabled(true, generation: 7)
        #expect(await log.deactivateAutoShare(forGenerationAtMost: 6) == false)
        #expect(await log.isEnabled())
    }

    @Test func unreadablePreviousLogDoesNotHideReadableCurrentLog() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let log = DiagnosticsLog(directory: directory)
        // Repair runs on the first accept, so the spool is armed only after the directory is in a clean state.
        try await log.setEnabled(true)
        await log.activateAutoShare(generation: 5)
        try await log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 9])

        // previous.log becomes unreadable (a directory). Repair has already run, so accepts keep working.
        let previous = directory.appendingPathComponent("previous.log")
        try FileManager.default.createDirectory(at: previous, withIntermediateDirectories: true)
        let current = directory.appendingPathComponent("current.log")
        try "# base=elapsed\nevent=40 session=1 timestamp_ms=5 trace=1 6=9\n".write(to: current, atomically: true, encoding: .utf8)

        #expect(await log.retainedLines() == ["event=40 session=1 timestamp_ms=5 trace=1 6=9"])
        #expect(try await log.snapshot().contains("event=40 session=1 timestamp_ms=5 trace=1 6=9\n"))

        // A clear from an older generation is ignored; the newer generation's spool survives.
        await log.clearSpool(forGenerationAtMost: 4)
        #expect(await log.peekSpoolBatch().contains { $0.contains(" 6=9") })
        // An equal generation clears it.
        await log.clearSpool(forGenerationAtMost: 5)
        #expect(await log.peekSpoolBatch().isEmpty)
    }

    @Test func interruptedMigrationKeepsTrueOriginsAndCompletesOnNextEnable() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let previous = directory.appendingPathComponent("previous.log")
        let current = directory.appendingPathComponent("current.log")
        let journal = directory.appendingPathComponent("elapsed-migration")
        try "event=31 session=999 timestamp_ms=86400100 trace=0 74=1700000000100\n".write(to: previous, atomically: true, encoding: .utf8)
        try "event=40 session=999 timestamp_ms=86400350 trace=1\n".write(to: current, atomically: true, encoding: .utf8)

        // Interrupt right after previous.log is rewritten, before current.log is touched.
        let interrupted = DiagnosticsLog(directory: directory, uptime: { 86_400.0 })
        await interrupted.setAfterRepairingFile { name in
            if name == "previous.log" { throw InjectedFault() }
        }
        await #expect(throws: InjectedFault.self) {
            try await interrupted.setEnabled(true)
        }
        #expect(try String(contentsOf: previous, encoding: .utf8) == "# base=elapsed\nevent=31 session=999 timestamp_ms=0 trace=0 74=1700000000100\n")
        #expect(try String(contentsOf: current, encoding: .utf8) == "event=40 session=999 timestamp_ms=86400350 trace=1\n")
        #expect(FileManager.default.fileExists(atPath: journal.path))

        // A fresh recorder rebases the legacy line against the journaled origin, not its own minimum.
        let fresh = DiagnosticsLog(directory: directory, uptime: { 86_400.0 })
        let lines = await fresh.retainedLines()
        #expect(lines == [
            "event=31 session=999 timestamp_ms=0 trace=0 74=1700000000100",
            "event=40 session=999 timestamp_ms=250 trace=1",
        ])
        #expect(try await fresh.snapshot().contains("event=40 session=999 timestamp_ms=250 trace=1\n"))

        try await fresh.setEnabled(true)
        #expect(try String(contentsOf: current, encoding: .utf8).hasPrefix("# base=elapsed\n"))
        #expect(try String(contentsOf: current, encoding: .utf8).contains("event=40 session=999 timestamp_ms=250 trace=1\n"))
        #expect(!FileManager.default.fileExists(atPath: journal.path))
    }

    @Test func reportFeedbackLinkCarriesOnlyWellFormedReference() {
        let linked = DiagnosticsReportOutcome(reportId: "PEPPY-23456789", receivedEvents: 1)
        #expect(linked.feedbackURL.absoluteString == "https://peppy.pro/feedback#report=PEPPY-23456789")
        #expect(URLComponents(url: linked.feedbackURL, resolvingAgainstBaseURL: false)?.query == nil)

        // Anything outside the id alphabet or length falls back to the bare feedback form, with no fragment at all.
        let malformed = [
            "PEPPY-2345678",
            "PEPPY-234567890",
            "PEPPY-0ABCDEFG",
            "PEPPY-IIIIIIII",
            "PEPPY-23456789&category=other",
        ]
        for reportId in malformed {
            let outcome = DiagnosticsReportOutcome(reportId: reportId, receivedEvents: 1)
            #expect(outcome.feedbackURL.absoluteString == "https://peppy.pro/feedback", "\(reportId)")
            #expect(outcome.feedbackURL.fragment == nil, "\(reportId)")
        }
    }
}

private struct InjectedFault: Error {}

/// A boot-uptime stand-in that the test advances explicitly.
private final class UptimeSource: @unchecked Sendable {
    private let lock = NSLock()
    private var seconds: TimeInterval

    init(_ start: TimeInterval) { seconds = start }

    var now: TimeInterval { lock.withLock { seconds } }

    func advance(by delta: TimeInterval) {
        lock.withLock { seconds += delta }
    }
}
