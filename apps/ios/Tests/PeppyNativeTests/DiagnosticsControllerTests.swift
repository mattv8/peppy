import Foundation
import Testing
@testable import PeppyNative

@Suite struct DiagnosticsControllerTests {
    private let grantAccount = "diagnostics-auto-share-v1"

    @Test func stoppedDuringFinalEnrollmentLookupDoesNotFlush() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: 40)
        let gate = EnrollmentLookupGate()
        let clock = harness.clock
        let controller = DiagnosticsController(
            directory: harness.directory, log: harness.log, transport: harness.transport,
            secureStore: harness.store, configuredIngestUrl: "https://ingest.example.org",
            enrolledContextProvider: { await gate.context() }, now: { clock.now }
        )
        await controller.setTestHooks(afterFlushPeek: { gate.arm() })
        let flush = Task { await controller.flushSpoolIfDue() }
        for await _ in gate.pause.paused { break }
        _ = try await harness.controller.setAutoShare(false)
        gate.pause.release()
        await flush.value
        #expect(harness.transport.requests.filter { $0.url.path == "/v1/logs" }.isEmpty)
    }

    @Test func removalDuringReportPreparationDoesNotUpload() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await harness.log.record(event: 40)
        let pause = PauseOnce()
        let controller = harness.controller
        await controller.setTestHooks(afterReportRead: { await pause.pauseIfArmed() })
        let report = Task { try await controller.sendReport(category: .other) }
        for await _ in pause.paused { break }
        await controller.wipeOnDeviceRemoval()
        pause.release()
        await #expect(throws: DiagnosticsControllerError.self) { try await report.value }
        #expect(harness.transport.requests.filter { $0.url.path == "/report/v1/logs" }.isEmpty)
    }

    @Test func failedWipeMarkerStillDeletesRecordsAndRevokesGrant() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: 40)
        let marker = harness.root.appendingPathComponent("diagnostics-wipe-pending")
        try FileManager.default.createDirectory(at: marker, withIntermediateDirectories: false)

        await harness.controller.wipeOnDeviceRemoval()

        #expect(harness.store.value(grantAccount) == nil)
        #expect(!(FileManager.default.fileExists(atPath: harness.directory.appendingPathComponent("current.log").path)))
        #expect(await harness.log.peekSpoolBatch().isEmpty)
        #expect((await harness.controller.state()).storageError)
        try await harness.log.record(event: 40)
        #expect(await harness.log.retainedLines().isEmpty)
    }

    @Test func pendingDeviceWipeSurvivesRestartWithoutGrant() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await harness.log.record(event: 40)
        let marker = harness.root.appendingPathComponent("diagnostics-wipe-pending")
        try Data("pending".utf8).write(to: marker)
        let blocked = DiagnosticsLog(directory: harness.directory)
        try await blocked.record(event: 40, fields: [.durationMs: 99])
        #expect(await blocked.retainedLines().isEmpty)
        #expect(await blocked.retainedBytes() == 0)
        let restarted = restartedController(harness)
        let state = await restarted.state()
        #expect(!state.storageError)
        #expect(state.retainedBytes == 0)
        #expect(!FileManager.default.fileExists(atPath: marker.path))
    }

    @Test func failedDeviceWipeBlocksRestartUntilDeletionSucceedsWithoutGrant() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await harness.log.record(event: 40)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: harness.directory.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: harness.directory.path) }
        await harness.controller.wipeOnDeviceRemoval()
        #expect((await harness.controller.state()).storageError)
        let restarted = restartedController(harness)
        let blocked = await restarted.state()
        #expect(blocked.storageError)
        #expect(blocked.retainedBytes == 0)
        await #expect(throws: DiagnosticsControllerError.storageFailed) { try await restarted.exportFile() }
        await #expect(throws: DiagnosticsControllerError.storageFailed) { try await restarted.sendReport(category: .other) }
        try await restarted.recorder.record(event: 40)
        #expect(await restarted.recorder.retainedLines().isEmpty)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: harness.directory.path)
        #expect(!(await restarted.state()).storageError)
        try await restarted.recorder.record(event: 40)
        #expect(!(await restarted.recorder.retainedLines()).isEmpty)
    }

    @Test func restoredGrantRequiresHostedEnrollment() async throws {
        for context in [DiagnosticsEnrolledContext?.none, DiagnosticsEnrolledContext(origin: "https://community.example", deviceBearer: "device")] {
            let harness = makeHarness(hosted: true)
            defer { try? FileManager.default.removeItem(at: harness.root) }
            try await enableAutoShare(harness)
            let clock = harness.clock
            let controller = DiagnosticsController(
                directory: harness.directory, log: harness.log, transport: harness.transport,
                secureStore: harness.store, configuredIngestUrl: "https://ingest.example.org",
                enrolledContextProvider: { context }, now: { clock.now }
            )
            let state = await controller.state()
            #expect(!state.autoShareEnabled)
            #expect(harness.store.value(grantAccount) == nil)
        }
    }

    @Test func recordingIsAlwaysOnAndClearKeepsItRunning() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }

        let initial = await harness.controller.state()
        #expect(initial.retainedBytes == 0)
        #expect(initial.oldestEventAtMs == nil)
        #expect(initial.newestEventAtMs == nil)

        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 4])
        #expect((await harness.controller.state()).retainedBytes > 0)

        let cleared = try await harness.controller.clearLogs()
        #expect(cleared.retainedBytes == 0)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 5])
        #expect((await harness.controller.state()).retainedBytes > 0)
    }

    @Test func timingBoundsAreAnchoredToTheSessionClock() async throws {
        let uptime = UptimeClock(86_400.0)
        let harness = makeHarness(uptime: { uptime.now })
        defer { try? FileManager.default.removeItem(at: harness.root) }

        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 1])
        uptime.advance(by: 2)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 2])

        let state = await harness.controller.state()
        let oldest = try #require(state.oldestEventAtMs)
        let newest = try #require(state.newestEventAtMs)
        // Both bounds come from the same launch anchor, so the span is exactly the elapsed time between the records.
        #expect(newest - oldest == 2_000)
        #expect(oldest <= Int64(Date().timeIntervalSince1970 * 1000))
    }

    @Test func deviceRemovalWipesRecordsConsentAndBroadcastsRevocation() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        let recorder = SnapshotRecorder()
        await harness.controller.setStateObserver { recorder.record($0) }

        await harness.controller.wipeOnDeviceRemoval()

        #expect(harness.store.value(grantAccount) == nil)
        #expect(await harness.log.retainedLines().isEmpty)
        #expect(!FileManager.default.fileExists(atPath: harness.directory.appendingPathComponent("enabled").path))
        #expect(recorder.snapshots.contains { !$0.autoShareEnabled && $0.retainedBytes == 0 })
        #expect(!(await harness.controller.state()).storageError)
    }

    @Test func deviceRemovalFailureIsReportedWithoutThrowingAndStillBroadcastsRevocation() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        let recorder = SnapshotRecorder()
        await harness.controller.setStateObserver { recorder.record($0) }
        harness.store.failDelete = true

        // Must not throw: enrollment callers await it without `try`.
        await harness.controller.wipeOnDeviceRemoval()

        #expect(recorder.snapshots.contains { !$0.autoShareEnabled })
        #expect((await harness.controller.state()).storageError)
        harness.store.failDelete = false
        await harness.controller.wipeOnDeviceRemoval()
        #expect(harness.store.value(grantAccount) == nil)
        #expect(!(await harness.controller.state()).storageError)
    }

    @Test func communityAndHostedCapabilities() async throws {
        let community = makeHarness()
        defer { try? FileManager.default.removeItem(at: community.root) }
        let communityState = await community.controller.state()
        #expect(communityState.canSendReport)
        #expect(!communityState.canAutoShare)
        #expect(communityState.ingestHost == "ingest.example.org")

        let offline = makeHarness(configuredIngestUrl: nil)
        defer { try? FileManager.default.removeItem(at: offline.root) }
        #expect(!(await offline.controller.state()).canSendReport)

        let insecure = makeHarness(configuredIngestUrl: "http://ingest.example.org")
        defer { try? FileManager.default.removeItem(at: insecure.root) }
        #expect(!(await insecure.controller.state()).canSendReport)

        let hosted = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: hosted.root) }
        let hostedState = await hosted.controller.state()
        #expect(hostedState.canSendReport)
        #expect(hostedState.canAutoShare)
    }

    @Test func sendReportPostsGzippedOtlpWithoutAuthorization() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await harness.log.setEnabled(true)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 12])
        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data("{}".utf8)) }

        let outcome = try await harness.controller.sendReport(category: .sending)

        let request = try #require(harness.transport.requests.last)
        #expect(request.method == "POST")
        #expect(request.url.absoluteString == "https://ingest.example.org/report/v1/logs")
        #expect(request.headers["Content-Type"] == "application/json")
        #expect(request.headers["Content-Encoding"] == "gzip")
        #expect(request.headers["Authorization"] == nil)
        #expect(request.maxResponseBytes == 64 * 1024)
        #expect(outcome.reportId.hasPrefix("PEPPY-"))
        // session_start + foreground_sync + the state line
        #expect(outcome.receivedEvents == 3)

        let json = String(decoding: try DiagnosticsOtlpSerializer.gzipDecompress(request.body ?? Data()), as: UTF8.self)
        #expect(json.contains("\"resourceLogs\""))
        #expect(json.contains(outcome.reportId))
        #expect(json.contains("\"peppy.category\""))
        #expect(json.contains("diagnostic_state"))
    }

    @Test func sendReportWithoutRetainedLogsIsRejected() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        await #expect(throws: DiagnosticsControllerError.emptyLog) {
            try await harness.controller.sendReport(category: .other)
        }
        #expect(harness.transport.requests.isEmpty)
    }

    @Test func autoShareMintsGrant() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800) }

        let state = try await harness.controller.setAutoShare(true)

        #expect(state.autoShareEnabled)
        #expect(state.autoShareExpiresAtMs == (Self.clockStart + 604_800) * 1000)
        let grantRequest = try #require(harness.transport.requests.first)
        #expect(grantRequest.url.absoluteString == "https://peppy.pro/hosted/v1/diagnostics/grant")
        #expect(grantRequest.headers["Authorization"] == "Bearer pst_test")
        #expect(harness.store.value(grantAccount) != nil)
    }

    @Test func autoShareRequiresHostedEnrollment() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        await #expect(throws: DiagnosticsControllerError.notHosted) {
            try await harness.controller.setAutoShare(true)
        }
        #expect(harness.transport.requests.isEmpty)
    }

    @Test func autoShareOffWipesGrantAndSpoolButKeepsRetainedLogs() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        let retainedBefore = await harness.log.retainedBytes()
        #expect(retainedBefore > 0)

        let state = try await harness.controller.setAutoShare(false)

        #expect(!state.autoShareEnabled)
        #expect(harness.store.value(grantAccount) == nil)
        let spool = await harness.log.peekSpoolBatch()
        #expect(spool.isEmpty)
        #expect(state.retainedBytes == retainedBefore)
    }

    @Test func unauthorizedFlushWipesGrantSpool() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        harness.transport.respond { _ in HTTPResponse(status: 401, url: nil, body: Data()) }

        await harness.controller.flushSpoolIfDue()

        let flush = try #require(harness.transport.requests.last)
        #expect(flush.url.absoluteString == "https://ingest.example.org/v1/logs")
        #expect(flush.headers["Authorization"] == "Bearer grant-token")
        let state = await harness.controller.state()
        #expect(!state.autoShareEnabled)
        #expect(harness.store.value(grantAccount) == nil)
        let spool = await harness.log.peekSpoolBatch()
        #expect(spool.isEmpty)
    }

    @Test func clientErrorDropsBatchWithoutLoopingAndKeepsGrant() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        harness.transport.respond { _ in HTTPResponse(status: 400, url: nil, body: Data()) }

        await harness.controller.flushSpoolIfDue()

        let state = await harness.controller.state()
        #expect(state.autoShareEnabled)
        let spool = await harness.log.peekSpoolBatch()
        #expect(spool.isEmpty)
    }

    @Test func serverErrorKeepsBatchAndBacksOffExponentially() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        harness.transport.respond { _ in HTTPResponse(status: 500, url: nil, body: Data()) }
        let requestsAfterGrant = harness.transport.requests.count

        await harness.controller.flushSpoolIfDue()
        #expect(harness.transport.requests.count == requestsAfterGrant + 1)
        let spool = await harness.log.peekSpoolBatch()
        #expect(!spool.isEmpty)

        // Still inside the first 60-second backoff window: no new request.
        await harness.controller.flushSpoolIfDue()
        #expect(harness.transport.requests.count == requestsAfterGrant + 1)

        harness.clock.advance(by: 61)
        await harness.controller.flushSpoolIfDue()
        #expect(harness.transport.requests.count == requestsAfterGrant + 2)
    }

    @Test func clearLogsWipesGrantSpool() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])

        let state = try await harness.controller.clearLogs()

        #expect(!state.autoShareEnabled)
        #expect(state.retainedBytes == 0)
        #expect(harness.store.value(grantAccount) == nil)
        let spool = await harness.log.peekSpoolBatch()
        #expect(spool.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: harness.directory.appendingPathComponent("enabled").path))
    }

    @Test func lifecycleEndWipesGrantSpool() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])

        await harness.controller.wipeOnLifecycleEnd()

        let state = await harness.controller.state()
        #expect(!state.autoShareEnabled)
        #expect(harness.store.value(grantAccount) == nil)
        let spool = await harness.log.peekSpoolBatch()
        #expect(spool.isEmpty)
    }

    @Test func expiredGrantIsWipedOnNextRead() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)

        harness.clock.advance(by: 604_800 + 1)
        let state = await harness.controller.state()

        #expect(!state.autoShareEnabled)
        #expect(harness.store.value(grantAccount) == nil)
    }

    @Test func largeLogReportIsBoundedAndKeepsWallClockAnchor() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        // The enabling write is the session_start anchor, which is the oldest retained line.
        try await harness.log.setEnabled(true)
        for index in 0..<12_000 {
            try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: Int64(index % 97)])
        }
        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data("{}".utf8)) }

        let outcome = try await harness.controller.sendReport(category: .sync_performance)

        #expect(outcome.receivedEvents <= 3_500)
        let request = try #require(harness.transport.requests.last)
        let json = try DiagnosticsOtlpSerializer.gzipDecompress(request.body ?? Data())
        #expect(json.count < 4 * 1024 * 1024)
        let text = String(decoding: json, as: UTF8.self)
        #expect(text.contains("\"session_start\""))
        #expect(text.contains("\"peppy.estimated_wall_clock_ms\""))
    }

    @Test func fullSpoolDrainsInBoundedContinuousBatches() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        // Long lines so the byte cap, not the record cap, bounds each batch.
        let fields = Dictionary(uniqueKeysWithValues: [
            DiagnosticField.delayMs, .attempt, .durationMs, .count, .status,
            .outcome, .reason, .dropped, .enabled, .wallClockMs,
        ].map { ($0, Int64.min) })
        for _ in 0..<1_700 {
            try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: fields, trace: UInt64.max)
        }
        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }

        // A full 512 KiB spool at 256 KiB per batch needs at most three passes.
        for _ in 0..<3 {
            await harness.controller.flushSpoolIfDue()
        }

        let posts = harness.transport.requests.filter { $0.url.path == "/v1/logs" }
        #expect(posts.count >= 2)
        for post in posts {
            let json = try DiagnosticsOtlpSerializer.gzipDecompress(post.body ?? Data())
            #expect(json.count < 4 * 1024 * 1024)
            let root = try #require(try JSONSerialization.jsonObject(with: json) as? [String: Any])
            let resourceLogs = try #require(root["resourceLogs"] as? [[String: Any]])
            let scopeLogs = try #require(resourceLogs.first?["scopeLogs"] as? [[String: Any]])
            let records = scopeLogs.reduce(0) { $0 + (($1["logRecords"] as? [Any])?.count ?? 0) }
            #expect(records <= 2_000)
        }
        #expect(await harness.log.peekSpoolBatch().isEmpty)
    }

    @Test func recorderIsTheSharedLogForHookEvents() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await harness.log.setEnabled(true)

        #expect(harness.controller.recorder === harness.log)
        try await harness.controller.recorder.record(event: DiagnosticEvent.contactPass.rawValue, fields: [.outcome: 1])

        let lines = await harness.log.retainedLines()
        #expect(lines.contains { $0.hasPrefix("event=42 ") && $0.hasSuffix(" 28=1") })
    }

    @Test func keychainDeleteFailureBlocksRefreshRehydration() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        harness.store.failDelete = true

        await #expect(throws: DiagnosticsControllerError.storageFailed) {
            try await harness.controller.setAutoShare(false)
        }
        // The Keychain still holds the grant, but the preference is off and the pending cleanup blocks restoring it.
        let blocked = await harness.controller.state()
        #expect(!blocked.autoShareEnabled)
        #expect(harness.store.value(grantAccount) != nil)

        harness.store.failDelete = false
        let recovered = await harness.controller.state()
        #expect(!recovered.autoShareEnabled)
        #expect(harness.store.value(grantAccount) == nil)
    }

    @Test func leftoverGrantIsNeverRestoredAfterRestartWithoutConsentPreference() async throws {
        for preference in [String?.none, "0"] {
            let harness = makeHarness(hosted: true)
            defer { try? FileManager.default.removeItem(at: harness.root) }
            try await enableAutoShare(harness)
            let preferenceURL = harness.directory.appendingPathComponent("enabled")
            if let preference {
                try Data(preference.utf8).write(to: preferenceURL, options: .atomic)
            } else {
                try FileManager.default.removeItem(at: preferenceURL)
            }

            let state = await restartedController(harness).state()

            #expect(!state.autoShareEnabled, "preference \(preference ?? "missing")")
            #expect(harness.store.value(grantAccount) == nil)
        }
    }

    @Test func revokingWhenNeverActiveMakesNoKeychainDelete() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }

        _ = try await harness.controller.setAutoShare(false)

        let deletes = harness.store.writeLog.filter { entry in
            if case .delete = entry { return true }
            return false
        }
        #expect(deletes.isEmpty)
    }

    @Test func ingestValidatorRejectsSmugglingAndMalformedVectors() async {
        let vectors = [
            "https://ingest.example.org/%0a",
            "https://ingest.example.org/%7F",
            "https://ingest.example.org/%C2%80",
            "https://ingest.example.org/%c2%9f",
            "https://ingest.example.org/%FF",
            "https://ingest.example.org/%2",
            "https://ingest.example.org/%GG",
            "https://ingest.example.org/\u{009F}",
            "https://ingest.example.org:0",
            "https://ingest.example.org:70000",
            "https://ingest.example.org:",
            "https://999.1.1.1",
            "https://ingest.example.org/?x=1",
            "https://ingest.example.org/#fragment",
            "https://ingest.example.org/a b",
            "",
        ]
        for vector in vectors {
            let harness = makeHarness(configuredIngestUrl: vector)
            defer { try? FileManager.default.removeItem(at: harness.root) }
            #expect(!(await harness.controller.state()).canSendReport, "rejected \(vector)")
        }

        let accepted = makeHarness(configuredIngestUrl: "https://ingest.example.org:8443/base/")
        defer { try? FileManager.default.removeItem(at: accepted.root) }
        let state = await accepted.controller.state()
        #expect(state.canSendReport)
        #expect(state.ingestHost == "ingest.example.org:8443")

        let numeric = makeHarness(configuredIngestUrl: "https://10.0.0.1")
        defer { try? FileManager.default.removeItem(at: numeric.root) }
        #expect((await numeric.controller.state()).ingestHost == "10.0.0.1")
    }

    @Test func autoShareMintRejectsOriginMismatchAndOverlongGrants() async throws {
        let rejected: [(ingest: String, expiresAtSeconds: Int64)] = [
            ("https://other.example.org", Self.clockStart + 604_800),
            ("https://ingest.example.org:8443", Self.clockStart + 604_800),
            ("https://ingest.example.org", Self.clockStart + 604_800 + 3_600),
        ]
        for entry in rejected {
            let harness = makeHarness(hosted: true)
            defer { try? FileManager.default.removeItem(at: harness.root) }
            harness.transport.respond { _ in grantResponse(expiresAtSeconds: entry.expiresAtSeconds, ingestUrl: entry.ingest) }

            await #expect(throws: DiagnosticsControllerError.autoShareFailed) {
                try await harness.controller.setAutoShare(true)
            }
            #expect(harness.store.value(grantAccount) == nil)
            #expect(!(await harness.controller.state()).autoShareEnabled)
        }
    }

    @Test func hydrateRevokesStoredGrantsForAnotherOriginOrOverlongLifetime() async throws {
        let stored: [(ingest: String, expiresAtSeconds: Int64)] = [
            ("https://other.example.org", Self.clockStart + 604_800),
            ("https://ingest.example.org", Self.clockStart + 604_800 + 3_600),
        ]
        for entry in stored {
            let harness = makeHarness(hosted: true)
            defer { try? FileManager.default.removeItem(at: harness.root) }
            try FileManager.default.createDirectory(at: harness.directory, withIntermediateDirectories: true)
            try Data("1".utf8).write(to: harness.directory.appendingPathComponent("enabled"), options: .atomic)
            try harness.store.upsert(grantAccount, storedGrantJSON(expiresAtMs: entry.expiresAtSeconds * 1000, ingestUrl: entry.ingest))

            let state = await harness.controller.state()

            #expect(!state.autoShareEnabled)
            #expect(harness.store.value(grantAccount) == nil)
        }
    }

    @Test func reportsAlwaysUseTheConfiguredIngestEvenWithAMatchingGrant() async throws {
        // Case differs only, so the grant matches the configured origin but the report must use the configured URL.
        let harness = makeHarness(hosted: true, configuredIngestUrl: "https://Ingest.Example.org")
        defer { try? FileManager.default.removeItem(at: harness.root) }
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800) }
        _ = try await harness.controller.setAutoShare(true)
        #expect((await harness.controller.state()).autoShareEnabled)
        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data("{}".utf8)) }

        _ = try await harness.controller.sendReport(category: .other)

        let report = try #require(harness.transport.requests.last)
        #expect(report.url.absoluteString == "https://Ingest.Example.org/report/v1/logs")
        #expect(report.headers["Authorization"] == nil)
    }

    @Test func denseReportKeepsOlderSessionStartAnchorWithinBudgets() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        // Enabling writes the session_start anchor, which ends up older than the retained tail.
        try await harness.log.setEnabled(true)
        let fields = Dictionary(uniqueKeysWithValues: [
            DiagnosticField.delayMs, .attempt, .durationMs, .count, .status,
            .outcome, .reason, .dropped, .enabled, .wallClockMs,
        ].map { ($0, Int64.min) })
        for _ in 0..<6_000 {
            try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: fields, trace: UInt64.max)
        }
        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data("{}".utf8)) }

        let outcome = try await harness.controller.sendReport(category: .sync_performance)

        #expect(outcome.receivedEvents <= 3_500)
        let request = try #require(harness.transport.requests.last)
        let json = try DiagnosticsOtlpSerializer.gzipDecompress(request.body ?? Data())
        #expect(json.count < 4 * 1024 * 1024)
        let text = String(decoding: json, as: UTF8.self)
        #expect(text.contains("\"session_start\""))
        #expect(text.contains("\"peppy.estimated_wall_clock_ms\""))
    }

    @Test func failedKeychainDeleteThenRecordingDoesNotResurrectAfterRestart() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        harness.store.failDelete = true
        await #expect(throws: DiagnosticsControllerError.storageFailed) {
            try await harness.controller.setAutoShare(false)
        }

        try await harness.log.setEnabled(true)
        let state = await restartedController(harness).state()

        #expect(!state.autoShareEnabled)
    }

    @Test func doubleRevokeFailureFailsClosedOnRestart() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        let streamId = try storedStreamId(harness)
        let revokedFile = harness.root.appendingPathComponent("diagnostics-revoked-streams")

        // Keychain delete fails and the diagnostics directory is read-only, so the sentinel and preference cannot be changed.
        harness.store.failDelete = true
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: harness.directory.path)
        await #expect(throws: DiagnosticsControllerError.storageFailed) {
            try await harness.controller.setAutoShare(false)
        }
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: harness.directory.path)

        #expect(try String(contentsOf: revokedFile, encoding: .utf8).contains(streamId))
        let restarted = await restartedController(harness).state()
        #expect(!restarted.autoShareEnabled)
        // The leftover "auto" preference grants no recording consent.
    }

    @Test func unreadableSentinelFailsClosedOnRestart() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        let sentinel = harness.directory.appendingPathComponent("auto_share_stream")
        try FileManager.default.removeItem(at: sentinel)
        try FileManager.default.createDirectory(at: sentinel, withIntermediateDirectories: false)

        let state = await restartedController(harness).state()

        #expect(!state.autoShareEnabled)
        #expect(harness.store.value(grantAccount) == nil)
    }

    @Test func recordingSurvivesLifecycleEndWithoutGrant() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 1])

        await harness.controller.wipeOnLifecycleEnd()

        #expect((await harness.controller.state()).retainedBytes > 0)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 2])
        #expect(await harness.log.retainedLines().contains { $0.hasSuffix(" 6=2") })
    }

    @Test func remintClearsLeftoverSpoolBeforeActivating() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        #expect(!(await harness.log.peekSpoolBatch()).isEmpty)

        try await enableAutoShare(harness)

        #expect(await harness.log.peekSpoolBatch().isEmpty)
        #expect((await harness.controller.state()).autoShareEnabled)
    }

    @Test func sameOriginPathPrefixGrantUploadsToItsOwnBase() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, ingestUrl: "https://ingest.example.org/ingest") }
        let state = try await harness.controller.setAutoShare(true)
        #expect(state.autoShareEnabled)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }

        await harness.controller.flushSpoolIfDue()

        let flush = try #require(harness.transport.requests.last)
        #expect(flush.url.absoluteString == "https://ingest.example.org/ingest/v1/logs")
    }

    @Test func offlineExpiryRevokesWithoutAnyRequest() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        let requestsBefore = harness.transport.requests.count

        harness.clock.advance(by: 604_800 + 1)
        let expired = await harness.controller.enforceExpiryIfDue()

        #expect(expired)
        #expect(harness.transport.requests.count == requestsBefore)
        #expect(harness.store.value(grantAccount) == nil)
        #expect((await harness.log.peekSpoolBatch()).isEmpty)
    }

    @Test func expiredGrantMakesNoUploadRequest() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        let requestsBefore = harness.transport.requests.count

        harness.clock.advance(by: 604_800 + 1)
        await harness.controller.flushSpoolIfDue()

        #expect(harness.transport.requests.count == requestsBefore)
        #expect(!(await harness.controller.state()).autoShareEnabled)
    }

    @Test func interruptedMigrationEgressesElapsedTime() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try FileManager.default.createDirectory(at: harness.directory, withIntermediateDirectories: true)
        try "# base=elapsed\nevent=31 session=999 timestamp_ms=0 trace=0 74=1700000000100\n"
            .write(to: harness.directory.appendingPathComponent("previous.log"), atomically: true, encoding: .utf8)
        try "event=40 session=999 timestamp_ms=86400350 trace=1\n"
            .write(to: harness.directory.appendingPathComponent("current.log"), atomically: true, encoding: .utf8)
        try "999=86400100\n"
            .write(to: harness.directory.appendingPathComponent("elapsed-migration"), atomically: true, encoding: .utf8)

        let export = try await harness.controller.exportFile()
        defer { try? FileManager.default.removeItem(at: export) }
        let text = try String(contentsOf: export, encoding: .utf8)
        #expect(text.contains("event=31 session=999 timestamp_ms=0 trace=0 74=1700000000100\n"))
        #expect(text.contains("event=40 session=999 timestamp_ms=250 trace=1\n"))
        #expect(!text.contains("86400350"))

        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data("{}".utf8)) }
        _ = try await harness.controller.sendReport(category: .other)
        let report = try #require(harness.transport.requests.last)
        #expect(Set(try clientTimestamps(report.body)).isSuperset(of: ["0", "250"]))
        #expect(try attributeValues("peppy.estimated_wall_clock_ms", in: report.body).contains("1700000000350"))
    }

    @Test func journalLessMixedFilesNeverEgressRawUptime() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try FileManager.default.createDirectory(at: harness.directory, withIntermediateDirectories: true)
        try "# base=elapsed\nevent=31 session=999 timestamp_ms=0 trace=0 74=1700000000100\n"
            .write(to: harness.directory.appendingPathComponent("previous.log"), atomically: true, encoding: .utf8)
        try "event=40 session=999 timestamp_ms=86400350 trace=1\nevent=40 session=999 timestamp_ms=86400600 trace=2\n"
            .write(to: harness.directory.appendingPathComponent("current.log"), atomically: true, encoding: .utf8)

        let export = try await harness.controller.exportFile()
        defer { try? FileManager.default.removeItem(at: export) }
        let text = try String(contentsOf: export, encoding: .utf8)
        #expect(!text.contains("86400350"))
        #expect(!text.contains("86400600"))

        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data("{}".utf8)) }
        _ = try await harness.controller.sendReport(category: .other)
        let report = try #require(harness.transport.requests.last)
        let json = String(decoding: try DiagnosticsOtlpSerializer.gzipDecompress(report.body ?? Data()), as: UTF8.self)
        #expect(!json.contains("86400350"))
        #expect(!json.contains("86400600"))
    }

    @Test func egressCarriesElapsedTimeNotBootUptime() async throws {
        let uptime = UptimeClock(86_400.0)
        let harness = makeHarness(hosted: true, uptime: { uptime.now })
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await harness.log.setEnabled(true)
        uptime.advance(by: 2.5)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])

        let export = try await harness.controller.exportFile()
        defer { try? FileManager.default.removeItem(at: export) }
        let text = try String(contentsOf: export, encoding: .utf8)
        #expect(text.contains("timestamp_ms=0 trace=0 74="))
        #expect(text.contains("timestamp_ms=2500 trace=0 6=3"))
        #expect(!text.contains("timestamp_ms=86400"))

        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data("{}".utf8)) }
        _ = try await harness.controller.sendReport(category: .other)
        let report = try #require(harness.transport.requests.last)
        #expect(Set(try clientTimestamps(report.body)) == ["0", "2500"])

        try await enableAutoShare(harness)
        uptime.advance(by: 2.5)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }
        await harness.controller.flushSpoolIfDue()
        let flush = try #require(harness.transport.requests.last)
        let flushed = try clientTimestamps(flush.body)
        #expect(flushed.contains("5000"))
        #expect(Set(flushed).isSubset(of: ["0", "2500", "5000"]))
        #expect(!flushed.contains { $0.count > 6 })
    }

    @Test func retainedForeignSessionsEgressAsElapsedTime() async throws {
        let harness = makeHarness()
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try FileManager.default.createDirectory(at: harness.directory, withIntermediateDirectories: true)
        try "event=31 session=999 timestamp_ms=86400100 trace=0 74=1700000000100\n"
            .write(to: harness.directory.appendingPathComponent("previous.log"), atomically: true, encoding: .utf8)
        try "event=40 session=999 timestamp_ms=86400350 trace=1\n"
            .write(to: harness.directory.appendingPathComponent("current.log"), atomically: true, encoding: .utf8)

        let export = try await harness.controller.exportFile()
        defer { try? FileManager.default.removeItem(at: export) }
        let text = try String(contentsOf: export, encoding: .utf8)
        #expect(text.contains("event=31 session=999 timestamp_ms=0 trace=0 74=1700000000100\n"))
        #expect(text.contains("event=40 session=999 timestamp_ms=250 trace=1\n"))
        #expect(!text.contains("timestamp_ms=86400"))

        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data("{}".utf8)) }
        _ = try await harness.controller.sendReport(category: .other)
        let report = try #require(harness.transport.requests.last)
        #expect(Set(try clientTimestamps(report.body)).isSuperset(of: ["0", "250"]))
        #expect(try attributeValues("peppy.estimated_wall_clock_ms", in: report.body).contains("1700000000350"))
    }

    @Test func recordingSurvivesLifecycleEndAfterFailedAutoShareRevoke() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        harness.store.failDelete = true
        await #expect(throws: DiagnosticsControllerError.storageFailed) {
            try await harness.controller.setAutoShare(false)
        }

        try await harness.log.setEnabled(true)

        await harness.controller.wipeOnLifecycleEnd()

        // Restart while the Keychain grant still exists: the stale grant must not turn Auto-share back on.
        let restarted = await restartedController(harness).state()
        #expect(!restarted.autoShareEnabled)
    }

    @Test func leadingZeroIPv4IngestIsRejected() async {
        let harness = makeHarness(configuredIngestUrl: "https://010.0.0.1")
        defer { try? FileManager.default.removeItem(at: harness.root) }
        #expect(!(await harness.controller.state()).canSendReport)
    }

    @Test func revocationStoreFailsClosedOnMalformedOrUnreadableState() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("revocation-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        let file = root.appendingPathComponent("diagnostics-revoked-streams")
        let store = FileDiagnosticsRevocationStore(diagnosticsDirectory: root.appendingPathComponent("diagnostics", isDirectory: true))

        #expect(!store.isRevoked("stream-a"))
        #expect(store.markRevoked("stream-a"))
        #expect(store.markRevoked("stream-a"))
        #expect(store.isRevoked("stream-a"))
        #expect(try String(contentsOf: file, encoding: .utf8) == "stream-a\n")
        #expect(!store.markRevoked("not a stream id"))

        let malformed: [Data] = [
            Data("stream-a\nnot valid!\n".utf8),
            Data("stream-a".utf8),
            Data("stream-a\n\n".utf8),
            Data([0x73, 0xFF, 0x0A]),
        ]
        for contents in malformed {
            try contents.write(to: file, options: .atomic)
            #expect(store.isRevoked("stream-b"))
            #expect(!store.markRevoked("stream-c"))
            #expect(try Data(contentsOf: file) == contents)
        }

        try FileManager.default.removeItem(at: file)
        try FileManager.default.createDirectory(at: file, withIntermediateDirectories: false)
        #expect(store.isRevoked("stream-b"))
        #expect(!store.markRevoked("stream-c"))
        try FileManager.default.removeItem(at: file)

        try Data("stream-a\n".utf8).write(to: file, options: .atomic)
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: file.path)
        #expect(store.isRevoked("stream-b"))
        #expect(!store.markRevoked("stream-c"))
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)

        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: root.path)
        #expect(store.isRevoked("stream-b"))
        #expect(!store.markRevoked("stream-c"))
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: root.path)
    }

    @Test func revocationStoreKeepsTargetAndTemporaryFileWhenAtomicRenameFails() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("revocation-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        let file = root.appendingPathComponent("diagnostics-revoked-streams")
        try Data("stream-a\n".utf8).write(to: file, options: .atomic)
        let store = FileDiagnosticsRevocationStore(
            diagnosticsDirectory: root.appendingPathComponent("diagnostics", isDirectory: true),
            renameAtomically: { _, _ in throw POSIXError(.EIO) }
        )

        #expect(!store.markRevoked("stream-b"))
        #expect(try String(contentsOf: file, encoding: .utf8) == "stream-a\n")
        #expect(!FileManager.default.fileExists(atPath: file.appendingPathExtension("tmp").path))
    }

    @Test func mintOvertakenBeforeItsWritesWritesNothing() async throws {
        for overtakeWithWipe in [true, false] {
            let harness = makeHarness(hosted: true)
            defer { try? FileManager.default.removeItem(at: harness.root) }
            let controller = harness.controller
            await controller.setTestHooks(afterMintClearSpool: {
                if overtakeWithWipe {
                    await controller.wipeOnLifecycleEnd()
                } else {
                    _ = try? await controller.setAutoShare(false)
                }
            })
            harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800) }

            let state = try await controller.setAutoShare(true)

            #expect(!state.autoShareEnabled)
            #expect(harness.store.value(grantAccount) == nil)
            #expect(!FileManager.default.fileExists(atPath: harness.directory.appendingPathComponent("auto_share_stream").path))
        }
    }

    @Test func mintRollsBackWhenRevokedDuringCommitAndStaysOffAfterRestart() async throws {
        let harness = makeHarness(hosted: true)
        let directory = harness.directory
        defer {
            try? FileManager.default.removeItem(at: harness.root)
        }
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: directory.path) }
        let controller = harness.controller
        let store = harness.store
        await controller.setTestHooks(afterMintCommit: {
            // The Keychain delete and every write under diagnostics/ fail, so the overtaking revoke removes nothing.
            store.failDelete = true
            try? FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: directory.path)
            await controller.wipeOnLifecycleEnd()
        })
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800) }

        let state = try await controller.setAutoShare(true)

        #expect(!state.autoShareEnabled)
        let streamId = try storedStreamId(harness)
        let revoked = try String(contentsOf: harness.root.appendingPathComponent("diagnostics-revoked-streams"), encoding: .utf8)
        #expect(revoked.contains(streamId))

        let restarted = await restartedController(harness).state()
        #expect(!restarted.autoShareEnabled)
    }

    @Test func flushOvertakenByRevokeSendsNothingAndDoesNotAck() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        let controller = harness.controller
        await controller.setTestHooks(afterFlushPeek: { await controller.wipeOnLifecycleEnd() })
        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }

        await controller.flushSpoolIfDue()

        #expect(harness.transport.requests.filter { $0.url.path == "/v1/logs" }.isEmpty)
        #expect(!(await controller.state()).autoShareEnabled)

        // A revoke that lands while the upload is in flight: the 200 that comes back afterwards must not be acknowledged.
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }
        let gated = GatedTransport(inner: harness.transport)
        let gatedController = controllerWithTransport(harness, transport: gated)
        gated.beforeReturn = { _ in await gatedController.wipeOnLifecycleEnd() }

        await gatedController.flushSpoolIfDue()

        #expect(harness.transport.requests.filter { $0.url.path == "/v1/logs" }.count == 1)
        #expect(!(await gatedController.state()).autoShareEnabled)
        #expect(harness.store.value(grantAccount) == nil)
    }

    @Test func stateObserverSeesWatcherExpiryAsOff() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 2) }
        _ = try await harness.controller.setAutoShare(true)
        let controller = harness.controller
        let (snapshots, continuation) = AsyncStream<DiagnosticsStateSnapshot>.makeStream()
        await controller.setStateObserver { continuation.yield($0) }

        // The expiry watcher sleeps about two real seconds, then checks the fake clock, which is already past expiry.
        harness.clock.advance(by: 3)
        let expired = try await withThrowingTaskGroup(of: DiagnosticsStateSnapshot?.self) { group in
            group.addTask { await snapshots.first { !$0.autoShareEnabled } }
            group.addTask {
                try? await Task.sleep(nanoseconds: 10_000_000_000)
                return nil
            }
            let first = try await group.next()
            group.cancelAll()
            return first ?? nil
        }

        #expect(expired?.autoShareEnabled == false)
        #expect(harness.store.value(grantAccount) == nil)
    }

    /// A second controller over the same directory, log and Keychain, with its own transport.
    private func controllerWithTransport(_ harness: Harness, transport: any HTTPTransport) -> DiagnosticsController {
        let clock = harness.clock
        return DiagnosticsController(
            directory: harness.directory,
            log: harness.log,
            transport: transport,
            secureStore: harness.store,
            appVersion: "0.1",
            configuredIngestUrl: "https://ingest.example.org",
            enrolledContextProvider: { DiagnosticsEnrolledContext(origin: HostedAccountClient.productionOrigin, deviceBearer: "pst_test") },
            now: { clock.now }
        )
    }

    @Test func enableOvertakenDuringHydrationDoesNotMint() async throws {
        for overtakeWithWipe in [true, false] {
            let harness = makeHarness(hosted: true)
            defer { try? FileManager.default.removeItem(at: harness.root) }
            let controller = harness.controller
            let transport = harness.transport
            await controller.setTestHooks(afterHydrate: {
                if overtakeWithWipe {
                    await controller.wipeOnLifecycleEnd()
                } else {
                    _ = try? await controller.setAutoShare(false)
                }
            })
            transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800) }

            let state = try await controller.setAutoShare(true)

            #expect(transport.requests.isEmpty)
            #expect(!state.autoShareEnabled)
            #expect(harness.store.value(grantAccount) == nil)
        }
    }

    @Test func staleMintRollbackDoesNotUndoNewerEnable() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        let controller = harness.controller
        let transport = harness.transport
        transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800) }
        // Mint 1 pauses after its commit. While it is paused, Auto-share is turned off and on again (Mint 2).
        await controller.setTestHooks(afterMintCommit: {
            _ = try? await controller.setAutoShare(false)
            transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-2") }
            _ = try? await controller.setAutoShare(true)
        })

        let state = try await controller.setAutoShare(true)

        #expect(state.autoShareEnabled)
        let streamId = try storedStreamId(harness)
        #expect(try storedGrantField("grantToken", harness) == "grant-token-2")
        #expect(try String(contentsOf: harness.directory.appendingPathComponent("auto_share_stream"), encoding: .utf8) == streamId)
        let restarted = await restartedController(harness).state()
        #expect(restarted.autoShareEnabled)
    }

    @Test func emptyRevocationLedgerFailsClosedAndNeverRestoresGrant() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        let ledger = harness.root.appendingPathComponent("diagnostics-revoked-streams")
        try Data().write(to: ledger)
        let store = FileDiagnosticsRevocationStore(diagnosticsDirectory: harness.directory)

        #expect(store.isRevoked(try storedStreamId(harness)))
        #expect(!store.markRevoked("stream-z"))
        #expect(try Data(contentsOf: ledger).isEmpty)

        // A valid grant, matching sentinel and "auto" preference: only the truncated ledger stands between it and restore.
        let restarted = await restartedController(harness).state()
        #expect(!restarted.autoShareEnabled)
    }

    @Test func flushResponseArrivingAfterExpiryExpiresWithoutAcking() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        let gated = GatedTransport(inner: harness.transport)
        let controller = controllerWithTransport(harness, transport: gated)
        let recorder = SnapshotRecorder()
        await controller.setStateObserver { recorder.record($0) }
        let clock = harness.clock
        // The 200 comes back only after the grant has expired.
        gated.beforeReturn = { _ in clock.advance(by: 604_801) }
        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }

        await controller.flushSpoolIfDue()

        #expect(recorder.snapshots.contains { !$0.autoShareEnabled })
        #expect(harness.store.value(grantAccount) == nil)
        #expect(!(await controller.state()).autoShareEnabled)
    }

    @Test func staleInFlightMintDoesNotEraseNewerStreamSpool() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-a") }
        let pause = PauseOnce()
        let gated = GatedTransport(inner: harness.transport)
        gated.beforeReturn = { request in
            if request.url.path == "/hosted/v1/diagnostics/grant" { await pause.pauseIfArmed() }
        }
        let controller = controllerWithTransport(harness, transport: gated)

        // Mint A's grant response is in flight and paused with token A.
        let mintA = Task { try await controller.setAutoShare(true) }
        for await _ in pause.paused { break }

        _ = try await controller.setAutoShare(false)
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-b") }
        _ = try await controller.setAutoShare(true)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 77])

        pause.release()
        _ = try await mintA.value

        let state = await controller.state()
        #expect(state.autoShareEnabled)
        let batch = await harness.log.peekSpoolBatch()
        #expect(batch.contains { $0.contains(" 6=77") })

        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }
        await controller.flushSpoolIfDue()
        let flush = harness.transport.requests.last(where: { $0.url.path == "/v1/logs" })
        #expect(flush?.headers["Authorization"] == "Bearer grant-token-b")
    }

    @Test func hydrateExpiredGrantCleanupDoesNotClobberNewerEnable() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        let controller = harness.controller
        let log = harness.log
        // An expired grant with its matching sentinel and an "auto" preference: hydrate must discard it.
        try FileManager.default.createDirectory(at: harness.directory, withIntermediateDirectories: true)
        try harness.store.upsert(grantAccount, storedGrantJSON(expiresAtMs: (Self.clockStart - 10) * 1_000, ingestUrl: "https://ingest.example.org"))
        try Data("stream-id".utf8).write(to: harness.directory.appendingPathComponent("auto_share_stream"))
        try Data("auto".utf8).write(to: harness.directory.appendingPathComponent("enabled"))
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-b") }
        // Paused right after the discard's synchronous cleanup: a newer enable runs and records during the pause.
        await controller.setTestHooks(afterRevokeDurableWrites: {
            _ = try? await controller.setAutoShare(true)
            try? await log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 77])
        })

        let state = await controller.state()

        #expect(state.autoShareEnabled)
        let batch = await log.peekSpoolBatch()
        #expect(batch.contains { $0.contains(" 6=77") })
        let restarted = await restartedController(harness).state()
        #expect(restarted.autoShareEnabled)
    }

    @Test func laterControllerOnSharedLogOutranksEarlierGeneration() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        // Controller 1 arms Auto-share on the shared log, raising its generation, and records into it.
        try await enableAutoShare(harness)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 3])
        #expect(!(await harness.log.peekSpoolBatch()).isEmpty)

        // Controller 2 shares the same log. Its epoch outranks controller 1's generation, so turning Auto-share off deactivates the log.
        let second = controllerWithTransport(harness, transport: harness.transport)
        let state = try await second.setAutoShare(false)

        #expect(!state.autoShareEnabled)
        #expect(await harness.log.peekSpoolBatch().isEmpty)
    }

    @Test func staleMintOnFirstControllerDoesNotUndoOffFromSecondController() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-a") }
        let pause = PauseOnce()
        let gated = GatedTransport(inner: harness.transport)
        gated.beforeReturn = { request in
            if request.url.path == "/hosted/v1/diagnostics/grant" { await pause.pauseIfArmed() }
        }
        let first = controllerWithTransport(harness, transport: gated)
        let second = controllerWithTransport(harness, transport: harness.transport)

        // The first controller's mint is paused in its grant POST, with the grant response already in hand.
        let mint = Task { try await first.setAutoShare(true) }
        for await _ in pause.paused { break }

        // The second controller turns Auto-share off while that mint is in flight.
        _ = try await second.setAutoShare(false)
        pause.release()
        _ = try await mint.value

        #expect(harness.store.value(grantAccount) == nil)
        let secondState = await second.state()
        #expect(!secondState.autoShareEnabled)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 5])
        #expect(await harness.log.peekSpoolBatch().isEmpty)

        let fresh = await restartedController(harness).state()
        #expect(!fresh.autoShareEnabled)
    }

    @Test func olderControllerExpiredCleanupDoesNotStopNewerControllerRecording() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        // An expired grant with its matching sentinel and an "auto" preference: the first controller's hydrate discards it.
        try FileManager.default.createDirectory(at: harness.directory, withIntermediateDirectories: true)
        try harness.store.upsert(grantAccount, storedGrantJSON(expiresAtMs: (Self.clockStart - 10) * 1_000, ingestUrl: "https://ingest.example.org"))
        try Data("stream-id".utf8).write(to: harness.directory.appendingPathComponent("auto_share_stream"))
        try Data("auto".utf8).write(to: harness.directory.appendingPathComponent("enabled"))
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-b") }
        let pause = PauseOnce()
        let first = harness.controller
        await first.setTestHooks(afterRevokeDurableWrites: { await pause.pauseIfArmed() })
        let second = controllerWithTransport(harness, transport: harness.transport)

        // The first controller pauses right after its discard's durable cleanup.
        let firstState = Task { await first.state() }
        for await _ in pause.paused { break }

        // While it is paused, the second controller arms Auto-share with token B and records into the shared log.
        _ = try await second.setAutoShare(true)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 77])

        pause.release()
        _ = await firstState.value

        #expect(await harness.log.isEnabled())
        let secondState = await second.state()
        #expect(secondState.autoShareEnabled)
        #expect(await harness.log.peekSpoolBatch().contains { $0.contains(" 6=77") })

        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }
        await second.flushSpoolIfDue()
        let flush = harness.transport.requests.last(where: { $0.url.path == "/v1/logs" })
        #expect(flush?.headers["Authorization"] == "Bearer grant-token-b")

        let fresh = await restartedController(harness).state()
        #expect(fresh.autoShareEnabled)
    }

    @Test func olderControllerExpiryWatcherDoesNotRevokeNewerControllerGrant() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        // 0.7 s in, so grant A's watcher first sleeps about 300 ms, until A expires at +1 s.
        harness.clock.advance(by: 0.7)
        let first = harness.controller
        let second = controllerWithTransport(harness, transport: harness.transport)
        let firstRecorder = SnapshotRecorder()
        await first.setStateObserver { firstRecorder.record($0) }
        let (woken, wakeSignal) = AsyncStream<Void>.makeStream()
        // Only a check that finds grant A past expiry counts as the wake the test waits for.
        await first.setTestHooks(onExpiryWatchCheck: { checkedExpired in
            if checkedExpired { wakeSignal.yield(()) }
        })

        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 1, grantToken: "grant-token-a") }
        _ = try await first.setAutoShare(true)

        // Before grant A's watcher wakes, the second controller mints its own grant on the shared log and records into it.
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-b") }
        _ = try await second.setAutoShare(true)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 88])
        harness.clock.advance(by: 2)

        // Wait for the watcher to wake, with a timeout. The test neither sleeps blindly nor calls enforceExpiryIfDue itself.
        let didWake = await withTaskGroup(of: Bool.self) { group in
            group.addTask {
                for await _ in woken { return true }
                return false
            }
            group.addTask {
                try? await Task.sleep(nanoseconds: 5_000_000_000)
                return false
            }
            let result = await group.next() ?? false
            group.cancelAll()
            return result
        }
        #expect(didWake)
        #expect(!firstRecorder.snapshots.contains { !$0.autoShareEnabled })
        #expect(await harness.log.isEnabled())
        let secondState = await second.state()
        #expect(secondState.autoShareEnabled)
        #expect(await harness.log.peekSpoolBatch().contains { $0.contains(" 6=88") })

        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }
        await second.flushSpoolIfDue()
        let flush = harness.transport.requests.last(where: { $0.url.path == "/v1/logs" })
        #expect(flush?.headers["Authorization"] == "Bearer grant-token-b")

        let restarted = await restartedController(harness).state()
        #expect(restarted.autoShareEnabled)
    }

    @Test func olderControllerDirectExpiryEnforcementDoesNotRevokeNewerControllerGrant() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        let first = harness.controller
        let second = controllerWithTransport(harness, transport: harness.transport)
        let firstRecorder = SnapshotRecorder()
        await first.setStateObserver { firstRecorder.record($0) }

        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 10, grantToken: "grant-token-a") }
        _ = try await first.setAutoShare(true)
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-b") }
        _ = try await second.setAutoShare(true)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 89])

        // Grant A has expired, and the first controller enforces it directly. Grant B owns the storage, so nothing is revoked.
        harness.clock.advance(by: 20)
        #expect(!(await first.enforceExpiryIfDue()))
        #expect(!firstRecorder.snapshots.contains { !$0.autoShareEnabled })
        #expect(await harness.log.isEnabled())
        let secondState = await second.state()
        #expect(secondState.autoShareEnabled)
        #expect(await harness.log.peekSpoolBatch().contains { $0.contains(" 6=89") })

        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }
        await second.flushSpoolIfDue()
        let flush = harness.transport.requests.last(where: { $0.url.path == "/v1/logs" })
        #expect(flush?.headers["Authorization"] == "Bearer grant-token-b")

        let restarted = await restartedController(harness).state()
        #expect(restarted.autoShareEnabled)
    }

    @Test func failedRevokePendingCleanupOnFirstControllerDoesNotDeleteNewerControllerGrant() async throws {
        let harness = makeHarness(hosted: true)
        defer { try? FileManager.default.removeItem(at: harness.root) }
        let first = harness.controller
        let second = controllerWithTransport(harness, transport: harness.transport)

        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-a") }
        _ = try await first.setAutoShare(true)

        // The first controller's revoke cannot delete the Keychain grant, so its cleanup stays pending.
        harness.store.failDelete = true
        await #expect(throws: DiagnosticsControllerError.storageFailed) {
            try await first.setAutoShare(false)
        }

        // A second controller replaces the grant with token B.
        harness.store.failDelete = false
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-b") }
        _ = try await second.setAutoShare(true)
        try await harness.log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 91])

        // The first controller hydrates and retries its pending cleanup. It must not delete grant B.
        let firstState = await first.state()

        #expect(try storedGrantField("grantToken", harness) == "grant-token-b")
        #expect(firstState.autoShareEnabled)
        #expect((await second.state()).autoShareEnabled)
        #expect(await harness.log.isEnabled())
        #expect(await harness.log.peekSpoolBatch().contains { $0.contains(" 6=91") })

        harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }
        await second.flushSpoolIfDue()
        let flush = harness.transport.requests.last(where: { $0.url.path == "/v1/logs" })
        #expect(flush?.headers["Authorization"] == "Bearer grant-token-b")

        let restarted = await restartedController(harness).state()
        #expect(restarted.autoShareEnabled)
    }

    @Test func hydrationOverlappingInFlightMintCommitPreservesCommittedGrant() async throws {
        // Window 1: B's mint commits before A's reconcile takes the generation lock, so A restores B's grant.
        do {
            let harness = makeHarness(hosted: true)
            defer { try? FileManager.default.removeItem(at: harness.root) }
            let pause = PauseOnce()
            let gated = GatedTransport(inner: harness.transport)
            gated.beforeReturn = { request in
                if request.url.path == "/hosted/v1/diagnostics/grant" { await pause.pauseIfArmed() }
            }
            harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-b") }
            let first = harness.controller
            let second = controllerWithTransport(harness, transport: gated)
            let log = harness.log

            let mintB = Task { try await second.setAutoShare(true) }
            for await _ in pause.paused { break }
            await first.setTestHooks(beforeReconcileLock: {
                pause.release()
                _ = try? await mintB.value
                try? await log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 94])
            })

            let firstState = await first.state()

            #expect(try storedGrantField("grantToken", harness) == "grant-token-b")
            #expect(firstState.autoShareEnabled)
            #expect(await harness.log.isEnabled())
            #expect(await harness.log.peekSpoolBatch().contains { $0.contains(" 6=94") })
        }

        // Window 2: A decides on empty storage, then B commits before A's switch runs. A's stale decision must not stop B.
        do {
            let harness = makeHarness(hosted: true)
            defer { try? FileManager.default.removeItem(at: harness.root) }
            let pause = PauseOnce()
            let gated = GatedTransport(inner: harness.transport)
            gated.beforeReturn = { request in
                if request.url.path == "/hosted/v1/diagnostics/grant" { await pause.pauseIfArmed() }
            }
            harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800, grantToken: "grant-token-b") }
            let first = harness.controller
            let second = controllerWithTransport(harness, transport: gated)
            let log = harness.log

            let mintB = Task { try await second.setAutoShare(true) }
            for await _ in pause.paused { break }
            await first.setTestHooks(afterReconcileLock: {
                // Storage was empty when first decided. B commits only after that decision, and the test releases it here.
                pause.release()
                _ = try? await mintB.value
                try? await log.record(event: DiagnosticEvent.foregroundSync.rawValue, fields: [.durationMs: 95])
            })

            _ = await first.state()

            #expect(try storedGrantField("grantToken", harness) == "grant-token-b")
            #expect(await harness.log.isEnabled())
            let secondState = await second.state()
            #expect(secondState.autoShareEnabled)
            let firstState = await first.state()
            #expect(firstState.autoShareEnabled)
            #expect(await harness.log.peekSpoolBatch().contains { $0.contains(" 6=95") })

            harness.transport.respond { _ in HTTPResponse(status: 200, url: nil, body: Data()) }
            await second.flushSpoolIfDue()
            let flush = harness.transport.requests.last(where: { $0.url.path == "/v1/logs" })
            #expect(flush?.headers["Authorization"] == "Bearer grant-token-b")

            let restarted = await restartedController(harness).state()
            #expect(restarted.autoShareEnabled)
        }
    }

    // MARK: - Fixtures

    private static let clockStart: Int64 = 1_800_000_000

    private func clientTimestamps(_ gzipped: Data?) throws -> [String] {
        try attributeValues("peppy.client_timestamp_ms", in: gzipped)
    }

    /// The intValue of every log record's attribute with `key`, across the decompressed OTLP body.
    private func attributeValues(_ key: String, in gzipped: Data?) throws -> [String] {
        let json = try DiagnosticsOtlpSerializer.gzipDecompress(gzipped ?? Data())
        let root = try #require(try JSONSerialization.jsonObject(with: json) as? [String: Any])
        let resources = try #require(root["resourceLogs"] as? [[String: Any]])
        let scopes = try #require(resources.first?["scopeLogs"] as? [[String: Any]])
        let records = scopes.flatMap { $0["logRecords"] as? [[String: Any]] ?? [] }
        return records.compactMap { record in
            let attributes = record["attributes"] as? [[String: Any]] ?? []
            let value = attributes.first { $0["key"] as? String == key }?["value"] as? [String: String]
            return value?["intValue"]
        }
    }

    private func storedStreamId(_ harness: Harness) throws -> String {
        let data = try #require(harness.store.value(grantAccount))
        let object = try #require(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        return try #require(object["streamId"] as? String)
    }

    private func storedGrantField(_ key: String, _ harness: Harness) throws -> String {
        let data = try #require(harness.store.value(grantAccountName))
        let object = try #require(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        return try #require(object[key] as? String)
    }

    private struct Harness {
        let root: URL
        let directory: URL
        let transport: DiagnosticsTransport
        let store: FaultingSecureStore
        let clock: DiagnosticsClock
        let log: DiagnosticsLog
        let controller: DiagnosticsController
    }

    private func makeHarness(hosted: Bool = false, configuredIngestUrl: String? = "https://ingest.example.org", uptime: (@Sendable () -> TimeInterval)? = nil) -> Harness {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("diagnostics-controller-\(UUID().uuidString)", isDirectory: true)
        let directory = root.appendingPathComponent("diagnostics", isDirectory: true)
        let transport = DiagnosticsTransport()
        let store = FaultingSecureStore()
        let clock = DiagnosticsClock(Date(timeIntervalSince1970: TimeInterval(Self.clockStart)))
        let log = DiagnosticsLog(directory: directory, appVersion: "0.1", uptime: uptime ?? { ProcessInfo.processInfo.systemUptime })
        var provider: (@Sendable () async -> DiagnosticsEnrolledContext?)?
        if hosted {
            provider = { DiagnosticsEnrolledContext(origin: HostedAccountClient.productionOrigin, deviceBearer: "pst_test") }
        }
        let controller = DiagnosticsController(
            directory: directory,
            log: log,
            transport: transport,
            secureStore: store,
            appVersion: "0.1",
            configuredIngestUrl: configuredIngestUrl,
            enrolledContextProvider: provider,
            now: { clock.now }
        )
        return Harness(root: root, directory: directory, transport: transport, store: store, clock: clock, log: log, controller: controller)
    }

    private func enableAutoShare(_ harness: Harness) async throws {
        harness.transport.respond { _ in grantResponse(expiresAtSeconds: Self.clockStart + 604_800) }
        _ = try await harness.controller.setAutoShare(true)
    }

    /// A fresh controller over the same directory and Keychain, as after an app relaunch.
    private func restartedController(_ harness: Harness) -> DiagnosticsController {
        let clock = harness.clock
        return DiagnosticsController(
            directory: harness.directory,
            transport: harness.transport,
            secureStore: harness.store,
            appVersion: "0.1",
            configuredIngestUrl: "https://ingest.example.org",
            enrolledContextProvider: { DiagnosticsEnrolledContext(origin: HostedAccountClient.productionOrigin, deviceBearer: "pst_test") },
            now: { clock.now }
        )
    }
}

/// Session-level wipes: the Keychain grant must not survive a locked-probe 401 or self-revocation.
@Suite struct NativeSessionDiagnosticsWipeTests {
    private let passphrase = "io synthetic vault passphrase"

    @Test func lockedProbeUnauthorizedWipesAutoShare() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let deviceId = UUID().uuidString.lowercased()
        server.mutate { server in
            server.override = { request in
                guard request.url.path == "/v1/capabilities" else { return nil }
                return server.reply(request, 401, [:])
            }
        }
        let (diagnostics, store) = try await hostedAutoShareController()
        let session = NativeSession(
            secureStore: InMemorySecureStore(),
            transport: DeviceScopedTransport(server: server, deviceId: deviceId),
            databaseDirectory: temporaryDirectory(), allowLoopbackHTTP: false
        )
        await session.setDiagnosticsController(diagnostics)
        _ = try await session.importCredential(server.credential(deviceId: deviceId))

        do {
            try await session.probeServerReachability()
            Issue.record("a rejected locked probe must surface as unauthorized")
        } catch {
            #expect(ClientError.wrap(error) == .unauthorized)
        }
        #expect(!(await diagnostics.state()).autoShareEnabled)
        #expect(store.value(grantAccountName) == nil)
    }

    @Test func selfRevocationWipesAutoShare() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let deviceId = UUID().uuidString.lowercased()
        server.mutate { server in
            server.override = { request in
                guard request.url.path == "/v1/devices/\(deviceId)/revoke" else { return nil }
                return server.reply(request, 200, [:])
            }
        }
        let (diagnostics, store) = try await hostedAutoShareController()
        let session = NativeSession(
            secureStore: InMemorySecureStore(),
            transport: DeviceScopedTransport(server: server, deviceId: deviceId),
            databaseDirectory: temporaryDirectory(), allowLoopbackHTTP: false
        )
        await session.setDiagnosticsController(diagnostics)
        _ = try await session.importCredential(server.credential(deviceId: deviceId))
        _ = try await session.unlock(passphrase: passphrase)

        _ = try await session.revokeDevice(deviceId)

        #expect(!(await diagnostics.state()).autoShareEnabled)
        #expect(store.value(grantAccountName) == nil)
    }

    @Test func selfRevocationWipesAutoShareEvenWhenLocalDeactivationFails() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let deviceId = UUID().uuidString.lowercased()
        server.mutate { server in
            server.override = { request in
                guard request.url.path == "/v1/devices/\(deviceId)/revoke" else { return nil }
                return server.reply(request, 200, [:])
            }
        }
        let (diagnostics, store) = try await hostedAutoShareController()
        let secure = FaultingSecureStore()
        let session = NativeSession(
            secureStore: secure,
            transport: DeviceScopedTransport(server: server, deviceId: deviceId),
            databaseDirectory: temporaryDirectory(), allowLoopbackHTTP: false
        )
        await session.setDiagnosticsController(diagnostics)
        _ = try await session.importCredential(server.credential(deviceId: deviceId))
        _ = try await session.unlock(passphrase: passphrase)
        secure.failDeletes(of: EnrollmentStore.activeAccount)

        do {
            _ = try await session.revokeDevice(deviceId)
            Issue.record("a failed local deactivation must surface after the confirmed revocation")
        } catch {
            #expect(ClientError.wrap(error) == FaultingSecureStore.failure)
        }
        #expect(!(await diagnostics.state()).autoShareEnabled)
        #expect(store.value(grantAccountName) == nil)
    }

    @Test func rejectedRefreshWipesAutoShareEvenWhenPointerDeletionFails() async throws {
        let server = try FakeServer(passphrase: passphrase)
        let deviceId = UUID().uuidString.lowercased()
        let (diagnostics, store) = try await hostedAutoShareController()
        let secure = FaultingSecureStore()
        let session = NativeSession(
            secureStore: secure,
            transport: DeviceScopedTransport(server: server, deviceId: deviceId),
            databaseDirectory: temporaryDirectory(), allowLoopbackHTTP: false
        )
        await session.setDiagnosticsController(diagnostics)
        _ = try await session.importCredential(server.credential(deviceId: deviceId))
        server.mutate { server in
            server.override = { request in server.reply(request, 401, [:]) }
        }
        secure.failDeletes(of: EnrollmentStore.activeAccount)

        do {
            _ = try await session.refreshEnrollment()
            Issue.record("a rejected credential must surface as unauthorized")
        } catch {
            #expect(ClientError.wrap(error) == .unauthorized)
        }
        #expect(!(await diagnostics.state()).autoShareEnabled)
        #expect(store.value(grantAccountName) == nil)
    }

    private func hostedAutoShareController() async throws -> (DiagnosticsController, FaultingSecureStore) {
        let root = temporaryDirectory()
        let store = FaultingSecureStore()
        let transport = DiagnosticsTransport()
        let clockStart = Date(timeIntervalSince1970: 1_800_000_000)
        let controller = DiagnosticsController(
            directory: root.appendingPathComponent("diagnostics"),
            transport: transport,
            secureStore: store,
            configuredIngestUrl: "https://ingest.example.org",
            enrolledContextProvider: { DiagnosticsEnrolledContext(origin: HostedAccountClient.productionOrigin, deviceBearer: "pst_test") },
            now: { clockStart }
        )
        transport.respond { _ in grantResponse(expiresAtSeconds: 1_800_000_000 + 604_800) }
        _ = try await controller.setAutoShare(true)
        return (controller, store)
    }
}

/// The Keychain account that holds the auto-share grant.
private let grantAccountName = "diagnostics-auto-share-v1"

private func grantResponse(expiresAtSeconds: Int64, ingestUrl: String = "https://ingest.example.org", grantToken: String = "grant-token") -> HTTPResponse {
    let object: [String: Any] = [
        "grant_token": grantToken,
        "expires_at": expiresAtSeconds,
        "daily_bytes": 524_288,
        "ingest_url": ingestUrl,
    ]
    return HTTPResponse(status: 200, url: nil, body: (try? JSONSerialization.data(withJSONObject: object)) ?? Data())
}

private func storedGrantJSON(expiresAtMs: Int64, ingestUrl: String) -> Data {
    let object: [String: Any] = [
        "grantToken": "grant-token",
        "expiresAtMs": expiresAtMs,
        "streamId": "stream-id",
        "ingestUrl": ingestUrl,
    ]
    return (try? JSONSerialization.data(withJSONObject: object)) ?? Data()
}

private final class DiagnosticsTransport: HTTPTransport, @unchecked Sendable {
    private let lock = NSLock()
    private var recorded: [HTTPRequest] = []
    private var handler: @Sendable (HTTPRequest) -> HTTPResponse = { _ in HTTPResponse(status: 500, url: nil, body: Data()) }

    var requests: [HTTPRequest] { lock.withLock { recorded } }

    func respond(_ handler: @escaping @Sendable (HTTPRequest) -> HTTPResponse) {
        lock.withLock { self.handler = handler }
    }

    func send(_ request: HTTPRequest) async throws -> HTTPResponse {
        let current = lock.withLock { () -> @Sendable (HTTPRequest) -> HTTPResponse in
            recorded.append(request)
            return handler
        }
        return current(request)
    }
}

/// Collects observer snapshots from the controller's actor context.
private final class SnapshotRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [DiagnosticsStateSnapshot] = []

    var snapshots: [DiagnosticsStateSnapshot] { lock.withLock { values } }

    func record(_ snapshot: DiagnosticsStateSnapshot) {
        lock.withLock { values.append(snapshot) }
    }
}

/// Pauses one call until the test releases it, and lets the test know when the call has paused.
private final class EnrollmentLookupGate: @unchecked Sendable {
    let pause = PauseOnce()
    private let lock = NSLock()
    private var armed = false

    func arm() { lock.withLock { armed = true } }

    func context() async -> DiagnosticsEnrolledContext? {
        let shouldPause = lock.withLock { armed }
        if shouldPause { await pause.pauseIfArmed() }
        return DiagnosticsEnrolledContext(origin: HostedAccountClient.productionOrigin, deviceBearer: "pst_test")
    }
}

private final class PauseOnce: @unchecked Sendable {
    let paused: AsyncStream<Void>
    private let pausedContinuation: AsyncStream<Void>.Continuation
    private let released: AsyncStream<Void>
    private let releaseContinuation: AsyncStream<Void>.Continuation
    private let lock = NSLock()
    private var armed = true

    init() {
        let (pausedStream, pausedSignal) = AsyncStream<Void>.makeStream()
        let (releasedStream, releaseSignal) = AsyncStream<Void>.makeStream()
        paused = pausedStream
        pausedContinuation = pausedSignal
        released = releasedStream
        releaseContinuation = releaseSignal
    }

    /// Suspends the first caller until `release()`. Later callers pass straight through.
    func pauseIfArmed() async {
        let shouldPause = lock.withLock { () -> Bool in
            let wasArmed = armed
            armed = false
            return wasArmed
        }
        guard shouldPause else { return }
        pausedContinuation.yield(())
        for await _ in released { break }
    }

    func release() {
        releaseContinuation.yield(())
    }
}

/// Wraps a transport so a test can suspend a request inside the HTTP send, before the response is returned.
private final class GatedTransport: HTTPTransport, @unchecked Sendable {
    private let inner: DiagnosticsTransport
    var beforeReturn: (@Sendable (HTTPRequest) async -> Void)?

    init(inner: DiagnosticsTransport) { self.inner = inner }

    func send(_ request: HTTPRequest) async throws -> HTTPResponse {
        let response = try await inner.send(request)
        await beforeReturn?(request)
        return response
    }
}

private final class DiagnosticsClock: @unchecked Sendable {
    private let lock = NSLock()
    private var current: Date

    init(_ start: Date) { current = start }

    var now: Date { lock.withLock { current } }

    func advance(by seconds: TimeInterval) {
        lock.withLock { current.addTimeInterval(seconds) }
    }
}

/// Device boot uptime stand-in that the test advances explicitly.
private final class UptimeClock: @unchecked Sendable {
    private let lock = NSLock()
    private var seconds: TimeInterval

    init(_ start: TimeInterval) { seconds = start }

    var now: TimeInterval { lock.withLock { seconds } }

    func advance(by delta: TimeInterval) {
        lock.withLock { seconds += delta }
    }
}
