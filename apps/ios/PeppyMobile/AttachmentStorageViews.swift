import SwiftUI
import UIKit
#if canImport(PeppyNative)
import PeppyNative
#endif

struct AttachmentStorageDetailView: View {
    @Bindable var model: AppModel
    @State private var infoPresented = false

    var body: some View {
        Form {
            Section {
                attachmentStorageRows
            } header: {
                HStack {
                    Text("peppy.attachment_storage_section_title", tableName: "Peppy")
                    if showsStorageInfo {
                        Button {
                            infoPresented = true
                        } label: {
                            Image(systemName: "info.circle")
                                .frame(minWidth: 44, minHeight: 44)
                                .contentShape(Rectangle())
                        }
                        .accessibilityLabel(Text("peppy.attachment_storage_info_label", tableName: "Peppy"))
                        .accessibilityIdentifier("attachment-storage-info-button")
                    }
                }
            }
                .accessibilityIdentifier("attachment-storage-detail-section")
        }
        .formStyle(.grouped)
        .navigationTitle(Text("peppy.attachment_storage_section_title", tableName: "Peppy"))
        .task(id: model.status.identity) { await model.refreshAttachmentStorage() }
        .onChange(of: model.status.identity) { _, _ in infoPresented = false }
        .onChange(of: showsStorageInfo) { _, shown in if !shown { infoPresented = false } }
        .sheet(isPresented: $infoPresented) { AttachmentStorageInfoSheet(isPresented: $infoPresented) }
    }

    private var showsStorageInfo: Bool {
        if case .available = model.attachmentStorage { return true }
        return false
    }

    @ViewBuilder private var attachmentStorageRows: some View {
        if model.attachmentStorageRefreshing {
            ProgressView(String(localized: "peppy.attachment_storage_section_title", table: "Peppy"))
                .accessibilityIdentifier("attachment-storage-refreshing")
        }
        switch model.attachmentStorage {
        case .available(let status):
            let presentation = AttachmentStoragePresentation(status: status)
            if model.attachmentStorageIsStale {
                Text("peppy.attachment_storage_stale_usage", tableName: "Peppy")
                    .font(.footnote).foregroundStyle(.secondary)
                Text("peppy.attachment_storage_unavailable", tableName: "Peppy")
                    .accessibilityIdentifier("attachment-storage-stale-unavailable")
            }
            storageValues(status)
            capacityNotice(presentation.capacityNotice)
            Link(destination: URL(string: "https://peppy.pro/account")!) {
                Text("peppy.attachment_storage_manage_cta", tableName: "Peppy")
            }
            .accessibilityIdentifier("attachment-storage-manage-link")
            Text("peppy.attachment_storage_billing_handoff", tableName: "Peppy")
                .font(.footnote).foregroundStyle(.secondary)
                .accessibilityIdentifier("attachment-storage-billing-handoff")
            refreshButton
        case .temporarilyUnavailable:
            Text("peppy.attachment_storage_unavailable", tableName: "Peppy")
                .accessibilityIdentifier("attachment-storage-unavailable")
            refreshButton
        case .unsupported:
            EmptyView()
        case nil:
            if !model.attachmentStorageRefreshing {
                ProgressView(String(localized: "peppy.attachment_storage_section_title", table: "Peppy"))
                    .accessibilityIdentifier("attachment-storage-loading")
            }
        }
    }

    @ViewBuilder private func storageValues(_ status: NativeAttachmentStorageStatus) -> some View {
        LabeledContent(
            String(localized: "peppy.attachment_storage_usage", table: "Peppy"),
            value: ByteCountFormatter.string(fromByteCount: status.usedBytes, countStyle: .decimal)
        )
        .accessibilityIdentifier("attachment-storage-used")
        LabeledContent(
            String(localized: "peppy.attachment_storage_limit", table: "Peppy"),
            value: ByteCountFormatter.string(fromByteCount: status.limitBytes, countStyle: .decimal)
        )
        .accessibilityIdentifier("attachment-storage-limit")
        LabeledContent(
            String(localized: "peppy.attachment_storage_base_included", table: "Peppy"),
            value: ByteCountFormatter.string(fromByteCount: status.baseBytes, countStyle: .decimal)
        )
        .accessibilityIdentifier("attachment-storage-base")
    }

    @ViewBuilder private func capacityNotice(_ notice: AttachmentStoragePresentation.CapacityNotice) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            if !model.attachmentStorageIsStale {
                switch notice {
                case .none:
                    EmptyView()
                case .nearFull:
                    capacityNoticeText("peppy.attachment_storage_near_full", showsLearnMore: notice.showsLearnMore)
                case .fullCleanup:
                    capacityNoticeText("peppy.attachment_storage_full_cleanup", showsLearnMore: notice.showsLearnMore)
                case .nearFullBlocked(let cause):
                    capacityNoticeText("peppy.attachment_storage_near_full", showsLearnMore: notice.showsLearnMore)
                    Text(localized(cause)).accessibilityIdentifier("attachment-storage-cause")
                case .cause(let cause):
                    Text(localized(cause)).accessibilityIdentifier("attachment-storage-cause")
                }
            }
        }
        .accessibilityIdentifier("attachment-storage-notice")
    }

    @ViewBuilder private func capacityNoticeText(_ key: String, showsLearnMore: Bool) -> some View {
        Text(localized(key)).accessibilityIdentifier("attachment-storage-capacity-notice")
        if showsLearnMore {
            Button(String(localized: "peppy.attachment_storage_learn_more", table: "Peppy")) {
                infoPresented = true
            }
            .buttonStyle(.borderless)
            .accessibilityIdentifier("attachment-storage-learn-more")
        }
    }

    private var refreshButton: some View {
        Button(String(localized: "peppy.attachment_storage_reload_cta", table: "Peppy")) {
            Task { await model.refreshAttachmentStorage() }
        }
        .disabled(model.attachmentStorageRefreshing)
        .accessibilityIdentifier("attachment-storage-refresh-button")
    }

    func localized(_ key: String) -> String {
        String(localized: String.LocalizationValue(key), table: "Peppy")
    }
}

private struct AttachmentStorageInfoSheet: View {
    @Binding var isPresented: Bool

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    Text("peppy.attachment_storage_info_title", tableName: "Peppy")
                        .font(.title3)
                        .accessibilityAddTraits(.isHeader)
                    Text("peppy.attachment_storage_info_body_cleanup", tableName: "Peppy")
                    Text("peppy.attachment_storage_info_body_protected", tableName: "Peppy")
                    Text("peppy.attachment_storage_info_body_purchase", tableName: "Peppy")
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
                .accessibilityIdentifier("attachment-storage-info-sheet")
            }
            .safeAreaInset(edge: .bottom) {
                Button(String(localized: "peppy.attachment_storage_info_dismiss", table: "Peppy")) {
                    isPresented = false
                }
                .buttonStyle(.borderedProminent)
                .frame(maxWidth: .infinity, minHeight: 44)
                .padding()
                .accessibilityIdentifier("attachment-storage-info-dismiss")
            }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
    }
}
