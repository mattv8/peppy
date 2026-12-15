import Foundation
import SwiftUI
#if canImport(UIKit)
import UIKit
#endif

extension DiagnosticsStateSnapshot {
    /// Auto-share expiry in the user's locale (abbreviated date, short time); nil when the timestamp is missing.
    var autoShareExpiryText: String? {
        guard let autoShareExpiresAtMs else { return nil }
        let date = Date(timeIntervalSince1970: TimeInterval(autoShareExpiresAtMs) / 1000)
        return date.formatted(date: .abbreviated, time: .shortened)
    }
}

private enum DiagnosticsBusy: Equatable {
    case verbose, autoShare, export, clear
}

@MainActor private func announce(_ text: String) {
    #if canImport(UIKit)
    UIAccessibility.post(notification: .announcement, argument: text)
    #endif
}

@MainActor private func copyToPasteboard(_ text: String) -> Bool {
    #if canImport(UIKit)
    UIPasteboard.general.string = text
    return UIPasteboard.general.string == text
    #else
    return true
    #endif
}

/// Pushed from Settings: local verbose logging, the 7-day Hosted auto-share, the one-click developer report and
/// the local export or clear actions. Remote controls render only from the controller's state flags.
struct DiagnosticsSettingsView: View {
    let model: AppModel
    @Environment(\.colorScheme) private var colorScheme
    @State private var busy: DiagnosticsBusy?
    @State private var errorText: String?
    @State private var showingConsent = false
    @State private var showingClearConfirmation = false
    @State private var showingReport = false
    @State private var showingExport = false
    @State private var exportURL: URL?
    /// Set only while the user's own Off is in flight, so that change is not announced twice.
    @State private var userTurnedOffAutoShare = false

    private var colors: PeppyColorScheme { PeppyTokens.colors(for: colorScheme) }

    var body: some View {
        let state = model.diagnosticsState
        Form {
            Section {
                Toggle(isOn: verboseBinding) {
                    Text("peppy.diagnostics_verbose_sync_logging", tableName: "Peppy")
                }
                .disabled(busy != nil || state.autoShareEnabled)
                .accessibilityHint(verboseLockedHint(state))
                .accessibilityIdentifier("diagnostics-verbose-toggle")
                if state.canAutoShare, remoteHost(state) != nil {
                    Toggle(isOn: autoShareBinding) {
                        Text("peppy.diagnostics_auto_share", tableName: "Peppy")
                    }
                    .disabled(busy != nil)
                    .accessibilityHint(Text(autoShareStatusText(state)))
                    .accessibilityIdentifier("diagnostics-auto-share-toggle")
                    Text(autoShareStatusText(state))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .accessibilityIdentifier("diagnostics-auto-share-status")
                }
                LabeledContent {
                    Text(retainedDescription(state))
                } label: {
                    Text("peppy.diagnostics_retained_size", tableName: "Peppy")
                }
                .accessibilityIdentifier("diagnostics-retained-size")
                LabeledContent {
                    Text("\(state.droppedEvents)").monospacedDigit()
                } label: {
                    Text("peppy.diagnostics_dropped_events", tableName: "Peppy")
                }
                .accessibilityIdentifier("diagnostics-dropped-events")
            } footer: {
                VStack(alignment: .leading, spacing: 6) {
                    Text("peppy.diagnostics_privacy", tableName: "Peppy")
                        .accessibilityIdentifier("diagnostics-privacy-text")
                    if state.canSendReport, let host = remoteHost(state) {
                        Text(String(format: String(localized: "peppy.diagnostics_privacy_remote", table: "Peppy"), host))
                            .accessibilityIdentifier("diagnostics-privacy-remote-text")
                    }
                    if state.autoShareEnabled {
                        Text("peppy.diagnostics_verbose_locked_hint", tableName: "Peppy")
                            .accessibilityIdentifier("diagnostics-verbose-locked-hint")
                    }
                }
            }
            .accessibilityIdentifier("diagnostics-logging-section")

            if state.canSendReport, let host = remoteHost(state) {
                Section {
                    Text(String(format: String(localized: "peppy.diagnostics_send_report_disclosure", table: "Peppy"), host))
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .accessibilityIdentifier("diagnostics-report-disclosure")
                    Button {
                        showingReport = true
                    } label: {
                        Text("peppy.diagnostics_send_report", tableName: "Peppy")
                    }
                    .disabled(state.retainedBytes == 0 || busy != nil)
                    .accessibilityIdentifier("diagnostics-report-button")
                } header: {
                    Text("peppy.diagnostics_send_report_title", tableName: "Peppy")
                } footer: {
                    if state.retainedBytes == 0 {
                        Text("peppy.diagnostics_send_report_empty", tableName: "Peppy")
                            .accessibilityIdentifier("diagnostics-report-empty-hint")
                    }
                }
                .accessibilityIdentifier("diagnostics-report-section")
            }

            Section {
                Button {
                    Task { await prepareExport() }
                } label: {
                    Text("peppy.diagnostics_share_log", tableName: "Peppy")
                }
                .disabled(state.retainedBytes == 0 || busy != nil)
                .accessibilityIdentifier("diagnostics-share-log")
                Button(role: .destructive) {
                    showingClearConfirmation = true
                } label: {
                    Text("peppy.diagnostics_clear_logs", tableName: "Peppy")
                }
                .disabled((state.retainedBytes == 0 && !state.autoShareEnabled) || busy != nil)
                .accessibilityIdentifier("diagnostics-clear-logs")
                if busy != nil {
                    HStack(spacing: 8) {
                        ProgressView()
                        Text("peppy.diagnostics_working", tableName: "Peppy")
                    }
                    .accessibilityIdentifier("diagnostics-busy")
                }
                if let errorText {
                    Text(errorText)
                        .font(.footnote)
                        .foregroundStyle(colors.ErrorText)
                        .accessibilityIdentifier("diagnostics-error")
                }
            }
            .accessibilityIdentifier("diagnostics-local-section")
        }
        .formStyle(.grouped)
        .navigationTitle(Text("peppy.diagnostics_title", tableName: "Peppy"))
        .accessibilityIdentifier("diagnostics-settings-page")
        .task { await model.refreshDiagnosticsState() }
        .confirmationDialog(
            String(localized: "peppy.diagnostics_clear_confirm_title", table: "Peppy"),
            isPresented: $showingClearConfirmation,
            titleVisibility: .visible
        ) {
            Button(role: .destructive) {
                Task { await clearLogs() }
            } label: {
                Text("peppy.diagnostics_clear_confirm", tableName: "Peppy")
            }
            .accessibilityIdentifier("diagnostics-clear-confirm")
            Button(role: .cancel) {} label: {
                Text("peppy.cancel", tableName: "Peppy")
            }
            .accessibilityIdentifier("diagnostics-clear-cancel")
        } message: {
            Text(state.autoShareEnabled
                ? String(localized: "peppy.diagnostics_clear_confirm_body_auto_share", table: "Peppy")
                : String(localized: "peppy.diagnostics_clear_confirm_body", table: "Peppy"))
        }
        .sheet(isPresented: $showingConsent) {
            consentSheet
        }
        .sheet(isPresented: $showingReport) {
            DiagnosticsReportSheet(model: model)
        }
        .onChange(of: model.diagnosticsState.autoShareEnabled) { wasOn, isOn in
            guard wasOn, !isOn else { return }
            // A user's own Off already announces; any other end (expiry, revocation, clear) is announced here.
            if userTurnedOffAutoShare {
                userTurnedOffAutoShare = false
            } else {
                announce(String(localized: "peppy.diagnostics_auto_share_ended", table: "Peppy"))
            }
        }
        .sheet(isPresented: $showingExport, onDismiss: { removeExportFile() }) {
            #if canImport(UIKit)
            if let exportURL {
                DiagnosticsActivityView(url: exportURL)
            }
            #endif
        }
    }

    // MARK: - Bindings and actions

    private var verboseBinding: Binding<Bool> {
        Binding(
            get: { model.diagnosticsState.enabled },
            set: { value in Task { await setVerbose(value) } }
        )
    }

    /// Turning on only opens the consent sheet; the switch stays off until the user confirms.
    private var autoShareBinding: Binding<Bool> {
        Binding(
            get: { model.diagnosticsState.autoShareEnabled },
            set: { value in
                if value {
                    showingConsent = true
                } else {
                    Task { await disableAutoShare() }
                }
            }
        )
    }

    /// Runs one local or remote action at a time and reports a failure in the page's error row.
    private func run(_ kind: DiagnosticsBusy, failureText: String, _ work: () async throws -> Void) async {
        guard busy == nil else { return }
        busy = kind
        errorText = nil
        defer { busy = nil }
        do {
            try await work()
        } catch {
            errorText = failureText
            announce(failureText)
        }
    }

    private func setVerbose(_ value: Bool) async {
        await run(.verbose, failureText: String(localized: "peppy.diagnostics_error_storage", table: "Peppy")) {
            try await model.setDiagnosticsEnabled(value)
        }
    }

    private func enableAutoShare() async {
        await run(.autoShare, failureText: String(localized: "peppy.diagnostics_error_auto_share", table: "Peppy")) {
            try await model.setDiagnosticsAutoShare(true)
            if let expiry = model.diagnosticsState.autoShareExpiryText {
                announce(String(format: String(localized: "peppy.diagnostics_auto_share_turned_on", table: "Peppy"), expiry))
            }
        }
    }

    private func disableAutoShare() async {
        userTurnedOffAutoShare = true
        await run(.autoShare, failureText: String(localized: "peppy.diagnostics_error_auto_share", table: "Peppy")) {
            try await model.setDiagnosticsAutoShare(false)
            announce(String(localized: "peppy.diagnostics_auto_share_turned_off", table: "Peppy"))
        }
        // A failed Off leaves auto-share on, so no transition will consume the flag.
        if model.diagnosticsState.autoShareEnabled { userTurnedOffAutoShare = false }
    }

    private func prepareExport() async {
        await run(.export, failureText: String(localized: "peppy.diagnostics_error_export", table: "Peppy")) {
            exportURL = try await model.exportDiagnosticsFile()
            showingExport = true
        }
    }

    /// Deletes the temporary export once its sheet closes, including an abandoned or cancelled share.
    private func removeExportFile() {
        if let exportURL { try? FileManager.default.removeItem(at: exportURL) }
        exportURL = nil
    }

    private func clearLogs() async {
        await run(.clear, failureText: String(localized: "peppy.diagnostics_error_clear", table: "Peppy")) {
            try await model.clearDiagnosticsLogs()
        }
    }

    // MARK: - Copy

    /// The configured ingest host; an empty host counts as absent, so remote controls stay hidden.
    private func remoteHost(_ state: DiagnosticsStateSnapshot) -> String? {
        guard let host = state.ingestHost, !host.isEmpty else { return nil }
        return host
    }

    /// Empty when auto-share is off: VoiceOver reads no hint for an empty string.
    private func verboseLockedHint(_ state: DiagnosticsStateSnapshot) -> Text {
        state.autoShareEnabled ? Text("peppy.diagnostics_verbose_locked_hint", tableName: "Peppy") : Text(verbatim: "")
    }

    private func autoShareStatusText(_ state: DiagnosticsStateSnapshot) -> String {
        if state.autoShareEnabled {
            guard let expiry = state.autoShareExpiryText else {
                return String(localized: "peppy.diagnostics_auto_share_on", table: "Peppy")
            }
            return String(format: String(localized: "peppy.diagnostics_auto_share_active_until", table: "Peppy"), expiry)
        }
        return String(format: String(localized: "peppy.diagnostics_auto_share_hint_off", table: "Peppy"), state.ingestHost ?? "")
    }

    private func retainedDescription(_ state: DiagnosticsStateSnapshot) -> String {
        let size = ByteCountFormatter.string(fromByteCount: Int64(state.retainedBytes), countStyle: .file)
        return String(format: String(localized: "peppy.diagnostics_retained_of_limit", table: "Peppy"), size)
    }

    // MARK: - Consent sheet

    private static let privacyURL = URL(string: "https://peppy.pro/privacy")!

    fileprivate var consentSheet: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                Text("peppy.diagnostics_auto_share_consent_title", tableName: "Peppy")
                    .font(.title2.weight(.semibold))
                    .accessibilityAddTraits(.isHeader)
                    .accessibilityIdentifier("diagnostics-auto-share-consent-title")
                Text(String(
                    format: String(localized: "peppy.diagnostics_auto_share_consent_body", table: "Peppy"),
                    model.diagnosticsState.ingestHost ?? ""
                ))
                .accessibilityIdentifier("diagnostics-auto-share-consent-body")
                Text("peppy.diagnostics_auto_share_consent_cost", tableName: "Peppy")
                    .accessibilityIdentifier("diagnostics-auto-share-consent-cost")
                Text("peppy.diagnostics_auto_share_consent_stop", tableName: "Peppy")
                    .accessibilityIdentifier("diagnostics-auto-share-consent-stop")
                Link(destination: Self.privacyURL) {
                    Text("peppy.privacy_policy", tableName: "Peppy")
                }
                .accessibilityIdentifier("diagnostics-auto-share-consent-policy")
                Text("peppy.privacy_policy_scope", tableName: "Peppy")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding()
        }
        .safeAreaInset(edge: .bottom) {
            consentActions
        }
        .presentationDetents([.large])
        .accessibilityIdentifier("diagnostics-auto-share-consent")
    }

    /// Side by side normally; stacked when the text is too wide for two buttons, such as at accessibility sizes.
    private var consentActions: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 12) {
                consentCancelButton
                consentEnableButton
            }
            VStack(spacing: 12) {
                consentCancelButton
                consentEnableButton
            }
        }
        .padding()
        .background(.bar)
    }

    private var consentCancelButton: some View {
        Button {
            showingConsent = false
        } label: {
            Text("peppy.cancel", tableName: "Peppy")
                .frame(maxWidth: .infinity, minHeight: 44)
        }
        .buttonStyle(.bordered)
        .accessibilityIdentifier("diagnostics-auto-share-cancel")
    }

    private var consentEnableButton: some View {
        Button {
            showingConsent = false
            Task { await enableAutoShare() }
        } label: {
            Text("peppy.diagnostics_auto_share_enable", tableName: "Peppy")
                .frame(maxWidth: .infinity, minHeight: 44)
        }
        .buttonStyle(.borderedProminent)
        .tint(colors.Accent)
        .foregroundStyle(colors.AccentText)
        .accessibilityIdentifier("diagnostics-auto-share-confirm")
    }
}

/// Topic-only report sheet. It has no free-text field, so nothing the user types can carry message content.
private struct DiagnosticsReportSheet: View {
    private enum ReportFocusField: Hashable { case topicError, resultTitle }

    let model: AppModel
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var colorScheme
    @State private var category: DiagnosticReportCategory?
    @State private var showsTopicError = false
    @State private var sending = false
    @State private var errorText: String?
    @State private var outcome: DiagnosticsReportOutcome?
    @State private var copied = false
    @State private var copyFailed = false
    @State private var copyResetTask: Task<Void, Never>?
    @AccessibilityFocusState private var focusedField: ReportFocusField?

    init(model: AppModel) {
        self.model = model
    }

    #if DEBUG
    init(model: AppModel, initialShowsTopicError: Bool, initialOutcome: DiagnosticsReportOutcome? = nil) {
        self.model = model
        _showsTopicError = State(initialValue: initialShowsTopicError)
        _outcome = State(initialValue: initialOutcome)
    }
    #endif

    private var colors: PeppyColorScheme { PeppyTokens.colors(for: colorScheme) }

    var body: some View {
        NavigationStack {
            Form {
                if let outcome {
                    resultSection(outcome)
                } else {
                    topicSection
                }
            }
            .navigationTitle(Text("peppy.diagnostics_send_report_title", tableName: "Peppy"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                // Hide Cancel and Send once sent; Done or swipe-down closes the result.
                if outcome == nil {
                    ToolbarItem(placement: .cancellationAction) {
                        Button {
                            dismiss()
                        } label: {
                            Text("peppy.cancel", tableName: "Peppy")
                        }
                        .disabled(sending)
                        .accessibilityIdentifier("diagnostics-report-cancel")
                    }
                    ToolbarItem(placement: .confirmationAction) {
                        Button {
                            Task { await send() }
                        } label: {
                            if sending {
                                ProgressView()
                                    .accessibilityLabel(Text("peppy.diagnostics_report_sending", tableName: "Peppy"))
                            } else {
                                Text("peppy.diagnostics_send_report", tableName: "Peppy")
                            }
                        }
                        .disabled(model.diagnosticsState.retainedBytes == 0 || sending)
                        .accessibilityIdentifier("diagnostics-report-send")
                    }
                }
            }
        }
        .interactiveDismissDisabled(sending)
        .accessibilityIdentifier("diagnostics-report-sheet")
        .onDisappear { copyResetTask?.cancel() }
    }

    private var topicSection: some View {
        Section {
            Text(String(
                format: String(localized: "peppy.diagnostics_send_report_disclosure", table: "Peppy"),
                model.diagnosticsState.ingestHost ?? ""
            ))
            .font(.footnote)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier("diagnostics-report-disclosure")
            Picker(selection: $category) {
                ForEach(DiagnosticReportCategory.allCases, id: \.self) { option in
                    Text(categoryLabel(option))
                        .tag(Optional(option))
                        .accessibilityIdentifier("diagnostics-report-topic-\(option.rawValue)")
                }
            } label: {
                Text("peppy.diagnostics_report_topic", tableName: "Peppy")
            }
            .pickerStyle(.inline)
            .labelsHidden()
            .accessibilityIdentifier("diagnostics-report-topic")
            .onChange(of: category) { _, newValue in
                if newValue != nil { showsTopicError = false }
            }
            if showsTopicError {
                Text("peppy.diagnostics_report_topic_required", tableName: "Peppy")
                    .foregroundStyle(colors.ErrorText)
                    .accessibilityIdentifier("diagnostics-report-topic-error")
                    .accessibilityFocused($focusedField, equals: .topicError)
                    .onAppear { focusedField = .topicError }
            }
            if let errorText {
                Text(errorText)
                    .foregroundStyle(colors.ErrorText)
                    .accessibilityIdentifier("diagnostics-report-error")
            }
        } header: {
            Text("peppy.diagnostics_report_topic", tableName: "Peppy")
        } footer: {
            if model.diagnosticsState.retainedBytes == 0 {
                Text("peppy.diagnostics_send_report_empty", tableName: "Peppy")
            }
        }
    }

    private func resultSection(_ result: DiagnosticsReportOutcome) -> some View {
        Section {
            VStack(alignment: .leading, spacing: 6) {
                Text("peppy.diagnostics_report_sent_title", tableName: "Peppy")
                    .font(.headline)
                    .accessibilityAddTraits(.isHeader)
                    .accessibilityIdentifier("diagnostics-report-result-title")
                    .accessibilityFocused($focusedField, equals: .resultTitle)
                    .onAppear { focusedField = .resultTitle }
                Text("peppy.diagnostics_report_reference", tableName: "Peppy")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                Text(result.reportId)
                    .font(.title2.weight(.semibold))
                    .monospacedDigit()
                    .textSelection(.enabled)
                    .accessibilityIdentifier("diagnostics-report-reference")
                Text("peppy.diagnostics_report_sent_body", tableName: "Peppy")
                    .font(.subheadline)
            }
            .accessibilityIdentifier("diagnostics-report-result")
            Button {
                copyReportId(result.reportId)
            } label: {
                Text(copied
                    ? String(localized: "peppy.diagnostics_report_copied", table: "Peppy")
                    : String(localized: "peppy.diagnostics_report_copy_id", table: "Peppy"))
            }
            .accessibilityIdentifier("diagnostics-report-copy")
            if copyFailed {
                Text("peppy.diagnostics_report_copy_failed", tableName: "Peppy")
                    .font(.footnote)
                    .foregroundStyle(colors.ErrorText)
                    .accessibilityIdentifier("diagnostics-report-copy-error")
            }
            Link(destination: DiagnosticsIssueLink.url(reportId: result.reportId)) {
                Text("peppy.diagnostics_report_github", tableName: "Peppy")
            }
            .accessibilityIdentifier("diagnostics-report-github")
            Text("peppy.diagnostics_report_github_note", tableName: "Peppy")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .accessibilityIdentifier("diagnostics-report-github-note")
            Button {
                dismiss()
            } label: {
                Text("peppy.diagnostics_report_done", tableName: "Peppy")
            }
            .accessibilityIdentifier("diagnostics-report-done")
        }
    }

    private func send() async {
        guard let category else {
            if showsTopicError {
                focusedField = nil
                Task { @MainActor in focusedField = .topicError }
            } else {
                showsTopicError = true
            }
            return
        }
        showsTopicError = false
        sending = true
        errorText = nil
        defer { sending = false }
        switch await model.sendDiagnosticsReport(category: category) {
        case .success(let result):
            outcome = result
        case .failure(let error):
            let text = reportFailureText(error)
            errorText = text
            announce(text)
        }
    }

    private func copyReportId(_ reportId: String) {
        copyResetTask?.cancel()
        if copyToPasteboard(reportId) {
            copyFailed = false
            copied = true
            announce(String(localized: "peppy.diagnostics_report_copied", table: "Peppy"))
            copyResetTask = Task {
                try? await Task.sleep(for: .seconds(2))
                guard !Task.isCancelled else { return }
                copied = false
            }
        } else {
            copied = false
            copyFailed = true
            announce(String(localized: "peppy.diagnostics_report_copy_failed", table: "Peppy"))
        }
    }

    private func reportFailureText(_ error: DiagnosticsControllerError) -> String {
        switch error {
        case .emptyLog:
            String(localized: "peppy.diagnostics_send_report_empty", table: "Peppy")
        default:
            String(localized: "peppy.diagnostics_error_upload", table: "Peppy")
        }
    }

    private func categoryLabel(_ category: DiagnosticReportCategory) -> String {
        switch category {
        case .sending: String(localized: "peppy.diagnostics_category_sending", table: "Peppy")
        case .receiving: String(localized: "peppy.diagnostics_category_receiving", table: "Peppy")
        case .rcs_link: String(localized: "peppy.diagnostics_category_rcs_link", table: "Peppy")
        case .typing: String(localized: "peppy.diagnostics_category_typing", table: "Peppy")
        case .contacts: String(localized: "peppy.diagnostics_category_contacts", table: "Peppy")
        case .notifications: String(localized: "peppy.diagnostics_category_notifications", table: "Peppy")
        case .sync_performance: String(localized: "peppy.diagnostics_category_sync_performance", table: "Peppy")
        case .other: String(localized: "peppy.diagnostics_category_other", table: "Peppy")
        }
    }
}

/// GitHub feedback prefilled with the report reference only. Issues are public, so nothing else is added.
private enum DiagnosticsIssueLink {
    static let platform = "iOS"
    /// Nil when the bundle has no version, so the link omits the query item rather than inventing one.
    static let appVersion: String? = {
        let value = (Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return value.flatMap { $0.isEmpty ? nil : $0 }
    }()
    private static let issuesURL = "https://github.com/mattv8/peppy/issues/new"

    static func url(reportId: String) -> URL {
        var components = URLComponents(string: issuesURL) ?? URLComponents()
        var queryItems = [
            URLQueryItem(name: "template", value: "beta-feedback.yml"),
            URLQueryItem(name: "platform", value: platform),
        ]
        if let appVersion {
            queryItems.append(URLQueryItem(name: "app-version", value: appVersion))
        }
        queryItems.append(URLQueryItem(name: "what-happened", value: "Diagnostic reference: \(reportId)\n\n"))
        components.queryItems = queryItems
        return components.url ?? URL(string: "https://github.com/mattv8/peppy")!
    }
}

#if canImport(UIKit)
/// System share sheet for the exported diagnostic log file.
private struct DiagnosticsActivityView: UIViewControllerRepresentable {
    let url: URL

    func makeUIViewController(context: Context) -> UIActivityViewController {
        let controller = UIActivityViewController(activityItems: [url], applicationActivities: nil)
        // Runs for both a completed and a cancelled share, so the temporary copy is always removed.
        let exportURL = url
        controller.completionWithItemsHandler = { _, _, _, _ in try? FileManager.default.removeItem(at: exportURL) }
        return controller
    }

    func updateUIViewController(_ controller: UIActivityViewController, context: Context) {}
}
#endif

#if DEBUG
private let diagnosticsPreviewState = DiagnosticsStateSnapshot(
    enabled: true, retainedBytes: 262_144, limitBytes: 4 * 1024 * 1024, droppedEvents: 0, storageError: false,
    canSendReport: true, ingestHost: "logs.example.test", canAutoShare: true, autoShareEnabled: true,
    autoShareExpiresAtMs: nil
)

#Preview("Diagnostics") {
    NavigationStack {
        DiagnosticsSettingsView(model: .diagnosticsPreview(diagnosticsPreviewState))
    }
}

#Preview("Diagnostics Accessibility") {
    NavigationStack {
        DiagnosticsSettingsView(model: .diagnosticsPreview(diagnosticsPreviewState))
    }
    .dynamicTypeSize(.accessibility5)
}

#Preview("Consent Accessibility") {
    DiagnosticsSettingsView(model: .diagnosticsPreview(diagnosticsPreviewState))
        .consentSheet
        .dynamicTypeSize(.accessibility5)
}

#Preview("Report Topic Error") {
    DiagnosticsReportSheet(model: .diagnosticsPreview(diagnosticsPreviewState), initialShowsTopicError: true)
}

#Preview("Report Topic Error Accessibility") {
    DiagnosticsReportSheet(model: .diagnosticsPreview(diagnosticsPreviewState), initialShowsTopicError: true)
        .dynamicTypeSize(.accessibility5)
}

#Preview("Report Sent") {
    DiagnosticsReportSheet(
        model: .diagnosticsPreview(diagnosticsPreviewState), initialShowsTopicError: false,
        initialOutcome: DiagnosticsReportOutcome(reportId: "PEPPY-12345678", receivedEvents: 1)
    )
}

#Preview("Report Sent Accessibility") {
    DiagnosticsReportSheet(
        model: .diagnosticsPreview(diagnosticsPreviewState), initialShowsTopicError: false,
        initialOutcome: DiagnosticsReportOutcome(reportId: "PEPPY-12345678", receivedEvents: 1)
    )
    .dynamicTypeSize(.accessibility5)
}
#endif
