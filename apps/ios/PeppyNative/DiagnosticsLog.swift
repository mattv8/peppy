import Foundation
#if canImport(PeppyBindings)
import PeppyBindings
#endif

public enum DiagnosticEvent: Int, Sendable {
    case diagnosticState = 24, liveTyping = 29, sessionStart = 31
    case foregroundSync = 40, wakeHint = 41, contactPass = 42, hostedAuth = 43
}

public enum DiagnosticField: Int, Sendable {
    case delayMs = 4, attempt = 5, durationMs = 6, count = 19, status = 23
    case outcome = 28, reason = 29, dropped = 34, enabled = 35, wallClockMs = 74
}

/// Generation counter shared by every controller that uses one `DiagnosticsLog`. Lock-protected, so `nonisolated`
/// callers can read, advance and check it without suspending.
private final class RecorderGeneration: @unchecked Sendable {
    private let lock = NSLock()
    private var current = 1

    func currentValue() -> Int {
        lock.withLock { current }
    }

    func advance() -> Int {
        lock.withLock {
            current += 1
            return current
        }
    }

    /// Runs `body` with the current generation while the lock is held.
    func withLock<T>(_ body: (Int) throws -> T) rethrows -> T {
        try lock.withLock { try body(current) }
    }

    /// Atomically verifies `current == expected`, advances `current` to a new commit generation, and runs `body`.
    /// Returns the new generation, or nil without running `body` if `current` already moved.
    func performCommitIfCurrent(_ expected: Int, _ body: (Int) throws -> Void) rethrows -> Int? {
        try lock.withLock { () throws -> Int? in
            guard current == expected else { return nil }
            current += 1
            let committed = current
            try body(committed)
            return committed
        }
    }

    /// With `bump`, starts a new generation and runs `body` under it. Without it, runs `body` only if `current` is still `expected`.
    /// `predicate` is checked under the same lock, before anything changes, and a false result returns nil.
    func performTransition<T>(bump: Bool, expected: Int, when predicate: () -> Bool = { true }, _ body: (Int) throws -> T) rethrows -> (generation: Int, value: T)? {
        try lock.withLock { () throws -> (generation: Int, value: T)? in
            if !bump {
                guard current == expected else { return nil }
            }
            guard predicate() else { return nil }
            let generation: Int
            if bump {
                current += 1
                generation = current
            } else {
                generation = expected
            }
            let value = try body(generation)
            return (generation: generation, value: value)
        }
    }
}

/// Oldest and newest retained wall-clock times. `unknown` means a rotation, repair or clear invalidated the cache, and the next read recomputes it once.
private enum TimingState: Equatable {
    case unknown, empty, uncertain
    case bounded(oldest: Int64, newest: Int64)
}

public actor DiagnosticsLog {
    public static let fileLimit = 2 * 1024 * 1024
    public static let autoShareSpoolBytes = 512 * 1024
    public static let maxContinuousBatchBytes = 256 * 1024
    public static let maxContinuousBatchLines = 2_000
    private static let session = UInt64.random(in: .min ... .max)
    /// First line of a file whose timestamps are elapsed since its recorder launched. Files without it are legacy boot uptime.
    private static let elapsedHeader = "# base=elapsed"
    private static let elapsedHeaderData = Data((elapsedHeader + "\n").utf8)
    private let directory: URL
    private let appVersion: String?
    private let uptime: @Sendable () -> TimeInterval
    private let launchUptime: TimeInterval
    /// Internal readiness gate, set on the first accepted record. Recording is always on, so this is never a user choice.
    private var enabled = false
    private var wipePending: Bool
    /// Wall-clock and elapsed times captured when this launch's recorder started. Anchors every own-session timestamp.
    private var ownAnchor: (wallMs: Int64, elapsedMs: UInt64)?
    private var timing: TimingState = .unknown
    private var autoShareActive = false
    /// The newest controller generation that armed or cleared the spool. Fenced calls from an older generation are ignored.
    private var autoShareGeneration = 0
    /// Shared by every controller on this log. Controllers read and advance it through the forwarding helpers below.
    private let generationTracker = RecorderGeneration()
    private var spool: [String] = []
    private var spoolHead = 0
    private var spoolBytes = 0
    private var peekedCount = 0
    private var peekedEvicted = 0
    private var repaired = false
    /// Test seam: runs after each file is rewritten during repair, so a test can interrupt the migration between files.
    private var afterRepairingFile: (@Sendable (String) throws -> Void)?
    public private(set) var droppedEvents = 0
    public private(set) var storageError = false

    public init(
        directory: URL = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("diagnostics"),
        appVersion: String? = nil,
        uptime: @Sendable @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    ) {
        self.directory = directory
        self.wipePending = FileManager.default.fileExists(atPath: directory.deletingLastPathComponent().appendingPathComponent("diagnostics-wipe-pending").path)
        self.appVersion = appVersion
        self.uptime = uptime
        self.launchUptime = uptime()
    }

    /// Starts the readiness gate and writes this launch's `session_start` anchor. Internal: recording is always on.
    func setEnabled(_ value: Bool) throws {
        guard enabled != value else { return }
        enabled = value
        if value {
            let wallMs = Int64(Date().timeIntervalSince1970 * 1000)
            ownAnchor = (wallMs: wallMs, elapsedMs: elapsedMilliseconds())
            try record(event: DiagnosticEvent.sessionStart.rawValue, fields: [.wallClockMs: wallMs])
        }
    }

    /// Changes sharing without checking or advancing the controller generation.
    /// Setting it to false clears the spool, even if a newer controller generation owns it.
    public func setAutoShareActive(_ value: Bool) {
        autoShareActive = value
        if !value { clearSpool() }
    }

    nonisolated func currentGeneration() -> Int { generationTracker.currentValue() }

    nonisolated func advanceGeneration() -> Int { generationTracker.advance() }

    nonisolated func withGenerationLock<T>(_ body: (Int) throws -> T) rethrows -> T {
        try generationTracker.withLock(body)
    }

    nonisolated func performCommitIfCurrentGeneration(_ expected: Int, _ body: (Int) throws -> Void) rethrows -> Int? {
        try generationTracker.performCommitIfCurrent(expected, body)
    }

    nonisolated func performGenerationTransition<T>(bump: Bool, expected: Int, when predicate: () -> Bool = { true }, _ body: (Int) throws -> T) rethrows -> (generation: Int, value: T)? {
        try generationTracker.performTransition(bump: bump, expected: expected, when: predicate, body)
    }

    /// Arms the spool for a generation. A generation older than the newest one seen is refused.
    @discardableResult
    func activateAutoShare(generation: Int) -> Bool {
        guard generation >= autoShareGeneration else { return false }
        autoShareGeneration = generation
        autoShareActive = true
        return true
    }

    /// Stops spooling and clears it, unless a newer generation has armed it since. Recording itself is never stopped.
    @discardableResult
    func deactivateAutoShare(forGenerationAtMost maxGeneration: Int) -> Bool {
        guard autoShareGeneration <= maxGeneration else { return false }
        autoShareGeneration = maxGeneration
        autoShareActive = false
        clearSpool()
        return true
    }

    /// Clears the spool, unless a newer generation has armed it since.
    @discardableResult
    func clearSpool(forGenerationAtMost maxGeneration: Int) -> Bool {
        guard autoShareGeneration <= maxGeneration else { return false }
        autoShareGeneration = maxGeneration
        clearSpool()
        return true
    }

    /// Turns recording on or off for a generation. Refused when a newer generation owns recording.
    @discardableResult
    func setEnabled(_ value: Bool, generation: Int) throws -> Bool {
        guard generation >= autoShareGeneration else { return false }
        autoShareGeneration = generation
        try setEnabled(value)
        return true
    }
    /// Takes spool lines from the front, bounded by `maxContinuousBatchLines` and `maxContinuousBatchBytes`.
    /// The first line is always taken so a single oversized line cannot stall the spool.
    public func peekSpoolBatch() -> [String] {
        var batch: [String] = []
        var batchBytes = 0
        for line in spool.dropFirst(spoolHead) {
            guard batch.count < Self.maxContinuousBatchLines else { break }
            let size = line.utf8.count + 1
            if !batch.isEmpty, batchBytes + size > Self.maxContinuousBatchBytes { break }
            batch.append(line)
            batchBytes += size
        }
        peekedCount = batch.count
        peekedEvicted = 0
        return batch
    }
    public func acknowledgeSpoolBatch(count: Int) {
        let count = min(max(count - min(max(count, 0), peekedEvicted), 0), peekedCount)
        removeSpoolPrefix(count)
        peekedCount = 0
        peekedEvicted = 0
    }
    private func removeSpoolPrefix(_ count: Int) {
        for line in spool.dropFirst(spoolHead).prefix(count) { spoolBytes -= line.utf8.count + 1 }
        spoolHead += count
        if spoolHead >= 64 && spoolHead * 2 >= spool.count {
            spool.removeFirst(spoolHead)
            spoolHead = 0
        }
    }
    /// Clears the spool without checking or advancing the controller generation.
    public func clearSpool() { spool.removeAll(); spoolHead = 0; spoolBytes = 0; peekedCount = 0; peekedEvicted = 0 }

    public func record(event: Int, fields: [DiagnosticField: Int64] = [:], trace: UInt64 = 0) throws {
        let suffix = fields.sorted { $0.key.rawValue < $1.key.rawValue }.map { " \($0.key.rawValue)=\($0.value)" }.joined()
        try accept("event=\(event) session=\(Self.session) timestamp_ms=\(elapsedMilliseconds()) trace=\(trace)\(suffix)")
    }

    /// Milliseconds since this recorder launched. Raw boot uptime never leaves the device.
    private func elapsedMilliseconds() -> UInt64 {
        UInt64(max(0, uptime() - launchUptime) * 1000)
    }

    func accept(_ line: String) throws {
        guard !wipePending else { return }
        if !enabled { try setEnabled(true) }
        guard Self.valid(line) else { droppedEvents += 1; return }
        let bytes = Data((line + "\n").utf8)
        do {
            try prepare()
            try append(bytes)
        } catch {
            storageError = true
            throw error
        }
        storageError = false
        noteAcceptedTiming(line)
        if autoShareActive {
            spool.append(line)
            spoolBytes += bytes.count
            while spoolBytes > Self.autoShareSpoolBytes {
                removeSpoolPrefix(1)
                if peekedCount > 0 { peekedCount -= 1; peekedEvicted += 1 }
            }
        }
    }

    private func append(_ bytes: Data) throws {
        let current = directory.appendingPathComponent("current.log")
        let previous = directory.appendingPathComponent("previous.log")
        let size = fileSize(current)
        if size + bytes.count > Self.fileLimit {
            if FileManager.default.fileExists(atPath: previous.path) { try FileManager.default.removeItem(at: previous) }
            if FileManager.default.fileExists(atPath: current.path) { try FileManager.default.moveItem(at: current, to: previous) }
            timing = .unknown
        }
        if !FileManager.default.fileExists(atPath: current.path) {
            // The marker counts toward the file limit, which the rotation check above already covers for later appends.
            try (Self.elapsedHeaderData + bytes).write(to: current)
        } else {
            let file = try FileHandle(forWritingTo: current)
            defer { try? file.close() }
            try file.seekToEnd()
            try file.write(contentsOf: bytes)
        }
    }

    private func fileSize(_ url: URL) -> Int {
        (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.intValue ?? 0
    }

    func isEnabled() -> Bool { enabled }

    public func retainedBytes() -> Int {
        guard !wipePending else { return 0 }
        return ["previous.log", "current.log"].reduce(0) { $0 + fileSize(directory.appendingPathComponent($1)) }
    }

    /// Oldest and newest retained wall-clock milliseconds, or nil when they cannot be anchored accurately.
    /// Own-session lines are anchored by this launch's recorder. Foreign lines need their own retained `session_start`.
    /// Reads incrementally on every accept, and rescans only after a rotation, repair or clear.
    func timingBounds() -> (oldestMs: Int64?, newestMs: Int64?) {
        guard !wipePending else { return (nil, nil) }
        if timing == .unknown { timing = computeTiming() }
        guard case let .bounded(oldest, newest) = timing else { return (nil, nil) }
        return (oldest, newest)
    }

    /// Anchors one accepted line when it belongs to this launch. Any other session leaves the cache for a rescan.
    private func noteAcceptedTiming(_ line: String) {
        guard let anchor = ownAnchor, let stamp = Self.sessionAndTimestamp(line), stamp.session == String(Self.session) else {
            timing = .unknown
            return
        }
        let wallMs = anchor.wallMs + Int64(stamp.timestamp) - Int64(anchor.elapsedMs)
        switch timing {
        case .unknown, .uncertain: break
        case .empty: timing = .bounded(oldest: wallMs, newest: wallMs)
        case let .bounded(oldest, newest): timing = .bounded(oldest: min(oldest, wallMs), newest: max(newest, wallMs))
        }
    }

    /// Full rescan, called only when the cache is invalid. Every retained line needs its session's `session_start` wall anchor.
    private func computeTiming() -> TimingState {
        let lines = retainedLines()
        guard !lines.isEmpty else { return .empty }
        var anchors: [String: (wallMs: Int64, elapsedMs: Int64)] = [:]
        for line in lines where line.hasPrefix("event=\(DiagnosticEvent.sessionStart.rawValue) ") {
            guard let wallMs = Self.wallClockField(line), let stamp = Self.sessionAndTimestamp(line) else { continue }
            anchors[stamp.session] = (wallMs, Int64(stamp.timestamp))
        }
        if let anchor = ownAnchor {
            anchors[String(Self.session)] = (anchor.wallMs, Int64(anchor.elapsedMs))
        }
        var oldest = Int64.max
        var newest = Int64.min
        for line in lines {
            guard let stamp = Self.sessionAndTimestamp(line), let anchor = anchors[stamp.session] else { return .uncertain }
            let wallMs = anchor.wallMs + Int64(stamp.timestamp) - anchor.elapsedMs
            oldest = min(oldest, wallMs)
            newest = max(newest, wallMs)
        }
        return .bounded(oldest: oldest, newest: newest)
    }

    /// The `74=` wall-clock field of a `session_start` line.
    private static func wallClockField(_ line: String) -> Int64? {
        line.split(separator: " ").first { $0.hasPrefix("\(DiagnosticField.wallClockMs.rawValue)=") }
            .flatMap { Int64($0.dropFirst("\(DiagnosticField.wallClockMs.rawValue)=".count)) }
    }

    /// Read-only: never creates files or writes the migration journal.
    public func retainedLines() -> [String] {
        guard !wipePending else { return [] }
        guard let files = try? readLogFiles(skippingUnreadable: true) else { return [] }
        let origins = Self.origins(files, journal: files.contains { !$0.isElapsedBase } ? loadJournal() : [:])
        return Self.rebase(files, origins: origins).flatMap { $0 }
    }

    public func stateLine() -> String {
        "event=24 session=\(Self.session) timestamp_ms=\(elapsedMilliseconds()) trace=0 34=\(droppedEvents) 35=\(enabled ? 1 : 0)"
    }

    public func clear() throws {
        for name in ["current.log", "previous.log"] {
            let file = directory.appendingPathComponent(name)
            if FileManager.default.fileExists(atPath: file.path) { try FileManager.default.removeItem(at: file) }
        }
        if FileManager.default.fileExists(atPath: migrationJournalURL.path) { try FileManager.default.removeItem(at: migrationJournalURL) }
        timing = .unknown
        clearSpool()
        try Self.removeAbandonedExports()
    }

    private static func removeAbandonedExports() throws {
        let manager = FileManager.default
        for url in try manager.contentsOfDirectory(at: manager.temporaryDirectory, includingPropertiesForKeys: nil)
        where url.lastPathComponent.hasPrefix("peppy-diagnostics-") && url.lastPathComponent.hasSuffix(".log.txt") {
            // A concurrent cleanup may already have removed this export.
            do { try manager.removeItem(at: url) } catch let error as CocoaError where error.code == .fileNoSuchFile {}
        }
    }

    private static func valid(_ line: String) -> Bool {
        line.utf8.count <= 512 && line.range(of: #"^event=[0-9]+ session=[0-9]+ timestamp_ms=[0-9]+ trace=[0-9]+(?: [0-9]+=-?[0-9]+)*\z"#, options: .regularExpression) != nil
    }

    /// A log file as read from disk. `isElapsedBase` is false for legacy files, whose timestamps are raw boot uptime.
    private struct LogFileContents {
        let name: String
        let isElapsedBase: Bool
        let lines: [String]
        let invalid: Int
    }

    private var migrationJournalURL: URL { directory.appendingPathComponent("elapsed-migration") }

    /// `skippingUnreadable` drops a file that cannot be read, so one bad file cannot hide the other.
    /// Migration repair reads strictly, so it still fails on an unreadable file.
    private func readLogFiles(skippingUnreadable: Bool = false) throws -> [LogFileContents] {
        try ["previous.log", "current.log"].compactMap { name in
            let url = directory.appendingPathComponent(name)
            guard FileManager.default.fileExists(atPath: url.path) else { return nil }
            do {
                return Self.parse(name: name, text: String(decoding: try Data(contentsOf: url), as: UTF8.self))
            } catch where skippingUnreadable {
                return nil
            }
        }
    }

    /// Strips only the elapsed-base marker. Invalid lines are counted, never returned.
    private static func parse(name: String, text: String) -> LogFileContents {
        var rows = text.split(separator: "\n").map(String.init)
        let isElapsedBase = rows.first == elapsedHeader
        if isElapsedBase { rows.removeFirst() }
        let lines = rows.filter(Self.valid)
        return LogFileContents(name: name, isElapsedBase: isElapsedBase, lines: lines, invalid: rows.count - lines.count)
    }

    /// Origins journaled before an interrupted migration rewrote a file. They take precedence over the legacy minimum,
    /// because a rewritten file no longer holds the session's earliest legacy line.
    private func loadJournal() -> [String: UInt64] {
        guard let text = try? String(contentsOf: migrationJournalURL, encoding: .utf8) else { return [:] }
        var origins: [String: UInt64] = [:]
        for row in text.split(separator: "\n") {
            let pair = row.split(separator: "=", maxSplits: 1)
            guard pair.count == 2, let origin = UInt64(pair[1]) else { continue }
            origins[String(pair[0])] = origin
        }
        return origins
    }

    private func writeJournal(_ origins: [String: UInt64]) throws {
        let text = origins.sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)\n" }.joined()
        try Data(text.utf8).write(to: migrationJournalURL, options: .atomic)
    }

    /// Each foreign session in a legacy file is rebased to its origin. Only legacy lines count toward the minimum:
    /// elapsed-base lines are already relative and must never be shifted again.
    private static func origins(_ files: [LogFileContents], journal: [String: UInt64]) -> [String: UInt64] {
        let own = String(Self.session)
        var origins: [String: UInt64] = [:]
        for file in files where !file.isElapsedBase {
            for line in file.lines {
                guard let stamp = sessionAndTimestamp(line), stamp.session != own else { continue }
                origins[stamp.session] = min(origins[stamp.session] ?? .max, stamp.timestamp)
            }
        }
        return origins.merging(journal) { _, journaled in journaled }
    }

    private static func rebase(_ files: [LogFileContents], origins: [String: UInt64]) -> [[String]] {
        let own = String(Self.session)
        return files.map { file in
            file.lines.map { line in
                guard !file.isElapsedBase, let stamp = sessionAndTimestamp(line), stamp.session != own, let origin = origins[stamp.session] else { return line }
                var parts = line.split(separator: " ", omittingEmptySubsequences: false).map(String.init)
                parts[2] = "timestamp_ms=\(stamp.timestamp >= origin ? stamp.timestamp - origin : 0)"
                return parts.joined(separator: " ")
            }
        }
    }

    private static func sessionAndTimestamp(_ line: String) -> (session: String, timestamp: UInt64)? {
        let parts = line.split(separator: " ", omittingEmptySubsequences: false)
        guard parts.count >= 3, parts[1].hasPrefix("session="), parts[2].hasPrefix("timestamp_ms=") else { return nil }
        guard let timestamp = UInt64(parts[2].dropFirst("timestamp_ms=".count)) else { return nil }
        return (String(parts[1].dropFirst("session=".count)), timestamp)
    }

    private func prepare() throws {
        guard !repaired else { return }
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        var url = directory
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try url.setResourceValues(values)
        #if os(iOS)
        try FileManager.default.setAttributes([.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication], ofItemAtPath: directory.path)
        #endif
        let files = try readLogFiles()
        droppedEvents += files.reduce(0) { $0 + $1.invalid }
        let hasLegacy = files.contains { !$0.isElapsedBase }
        let origins = Self.origins(files, journal: hasLegacy ? loadJournal() : [:])
        // The journal lands before any file is rewritten, so an interrupted migration keeps each session's true origin.
        if hasLegacy, !origins.isEmpty { try writeJournal(origins) }
        let rebased = Self.rebase(files, origins: origins)
        for (index, file) in files.enumerated() {
            var accepted = rebased[index]
            var size = Self.elapsedHeaderData.count + accepted.reduce(0) { $0 + $1.utf8.count + 1 }
            while size > Self.fileLimit, !accepted.isEmpty {
                size -= accepted.removeFirst().utf8.count + 1
                droppedEvents += 1
            }
            let body = accepted.map { $0 + "\n" }.joined()
            try Data((Self.elapsedHeader + "\n" + body).utf8).write(to: directory.appendingPathComponent(file.name), options: .atomic)
            try afterRepairingFile?(file.name)
        }
        if FileManager.default.fileExists(atPath: migrationJournalURL.path) { try? FileManager.default.removeItem(at: migrationJournalURL) }
        timing = .unknown
        repaired = true
    }

    /// Test seam for interrupting the repair between file rewrites.
    func setAfterRepairingFile(_ hook: (@Sendable (String) throws -> Void)?) {
        afterRepairingFile = hook
    }

    public func snapshot() throws -> String {
        guard !wipePending else { throw DiagnosticsControllerError.storageFailed }
        let causes = liveTypingCauseNames().map { "\($0.code):\($0.name)" }.joined(separator: ",")
        let version = appVersion.map { " app_version=\($0)" } ?? ""
        let header = "schema=1 platform=ios\(version) live_typing_causes=\(causes)\n"
        let state = stateLine() + "\n"
        let lines = retainedLines()
        var budget = max(0, Self.fileLimit * 2 - header.utf8.count - state.utf8.count)
        var selected: [String] = []
        for line in lines.reversed() {
            let size = line.utf8.count + 1
            if size > budget { break }
            budget -= size
            selected.append(line)
        }
        return header + state + selected.reversed().map { $0 + "\n" }.joined()
    }

    public func exportFile() throws -> URL {
        guard !wipePending else { throw DiagnosticsControllerError.storageFailed }
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = TimeZone(secondsFromGMT: 0)
        formatter.dateFormat = "yyyyMMdd'T'HHmmss'Z'"
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("peppy-diagnostics-\(formatter.string(from: Date())).log.txt")
        try snapshot().write(to: url, atomically: true, encoding: .utf8)
        return url
    }

    func setWipePending(_ pending: Bool) {
        wipePending = pending
        if pending { clearSpool() }
    }
}
