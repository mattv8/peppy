import SwiftUI
import UIKit
#if canImport(PeppyNative)
import PeppyNative
#endif

struct SettingsView: View {
    @Bindable var model: AppModel
    @State private var vaultDeleteText = ""
    @State private var deletingVault = false
    @State private var showingVaultDelete = false

    private var diagnosticsSummaryText: String {
        let state = model.diagnosticsState
        if state.autoShareEnabled {
            guard let expiry = state.autoShareExpiryText else {
                return String(localized: "peppy.diagnostics_auto_share_on", table: "Peppy")
            }
            return String(format: String(localized: "peppy.diagnostics_auto_share_active_until", table: "Peppy"), expiry)
        }
        if state.enabled { return String(localized: "peppy.diagnostics_recording", table: "Peppy") }
        return String(localized: "peppy.settings_off", table: "Peppy")
    }

    var body: some View {
        Form {
                if model.status.identity?.origin != "https://peppy.pro" {
                    Section("Wake relay") {
                        TextField("Operator relay HTTPS origin", text: $model.relayOrigin)
                            .textInputAutocapitalization(.never).autocorrectionDisabled()
                            .accessibilityIdentifier("relay-origin-field")
                        Button("Enable APNs wake relay") { model.configureRelay() }
                            .disabled(model.relayOrigin.isEmpty || model.status.identity == nil)
                            .accessibilityIdentifier("relay-enable-button")
                    }.accessibilityIdentifier("relay-settings-section")
                }
                if model.status.identity?.origin == "https://peppy.pro" {
                    switch model.attachmentStorage {
                    case .unsupported?:
                        EmptyView()
                    default:
                        Section("Account") {
                            NavigationLink {
                                AttachmentStorageDetailView(model: model)
                            } label: {
                                VStack(alignment: .leading, spacing: 3) {
                                    Text("peppy.attachment_storage_section_title", tableName: "Peppy")
                                    attachmentStorageSummary
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                            }
                            .accessibilityIdentifier("attachment-storage-settings-link")
                        }
                        .accessibilityIdentifier("attachment-storage-settings-section")
                    }
                }
                Section {
                    NavigationLink {
                        DiagnosticsSettingsView(model: model)
                    } label: {
                        VStack(alignment: .leading, spacing: 3) {
                            Text("peppy.diagnostics_title", tableName: "Peppy")
                            Text(diagnosticsSummaryText)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityIdentifier("diagnostics-settings-link")
                }
                .accessibilityIdentifier("diagnostics-settings-section")
                Section("About") {
                    LabeledContent("App version", value: "0.1")
                    if let origin = model.status.identity?.origin { LabeledContent("Server", value: origin) }
                    Link(destination: URL(string: "https://peppy.pro/privacy")!) {
                        Text("peppy.privacy_policy", tableName: "Peppy")
                    }
                    .accessibilityIdentifier("settings-privacy-policy")
                    Text("peppy.privacy_policy_scope", tableName: "Peppy")
                        .font(.footnote)
                    Link(destination: URL(string: "https://peppy.pro/docs")!) {
                        Text("peppy.guides", tableName: "Peppy")
                    }
                    .accessibilityIdentifier("settings-guides")
                }
                if model.status.role == "owner" {
                    Section("Danger zone") {
                        Button("Delete vault…", role: .destructive) { vaultDeleteText = ""; showingVaultDelete = true }
                            .accessibilityIdentifier("vault-delete-button")
                        Text("Vault deletion permanently removes server data and device access. Local encrypted data remains until uninstalled.")
                            .font(.footnote).foregroundStyle(.secondary)
                    }
                }
            }.formStyle(.grouped).navigationTitle(Text("peppy.settings", tableName: "Peppy"))
        .accessibilityIdentifier("settings-screen")
            .sheet(isPresented: $showingVaultDelete, onDismiss: {
                vaultDeleteText = ""
                deletingVault = false
            }) {
                NavigationStack { Form {
                    Section("Type ERASE to confirm") {
                        TextField("Type ERASE", text: $vaultDeleteText).autocorrectionDisabled().accessibilityIdentifier("vault-delete-confirm-field")
                        Button("Delete vault", role: .destructive) {
                            guard !deletingVault else { return }
                            deletingVault = true
                            Task {
                                await model.deleteVault()
                                deletingVault = false
                                showingVaultDelete = false
                            }
                        }
                        .disabled(vaultDeleteText != "ERASE" || model.activity != .idle || deletingVault)
                        .accessibilityIdentifier("vault-delete-final-button")
                    }
                }.navigationTitle("Delete vault?").toolbar {
                    ToolbarItem(placement: .topBarLeading) {
                        Button("Cancel") {
                            vaultDeleteText = ""
                            deletingVault = false
                            showingVaultDelete = false
                        }
                    }
                } }
            }
    }

    @ViewBuilder private var attachmentStorageSummary: some View {
        if !model.attachmentStorageRefreshing {
            switch model.attachmentStorage {
            case .available(let status):
                let presentation = AttachmentStoragePresentation(status: status)
                if let stateKey = presentation.stateMessageKeys.first, !model.attachmentStorageIsStale {
                    Text(localizedAttachmentStorage(stateKey))
                } else {
                    let label = String(localized: "peppy.attachment_storage_usage", table: "Peppy")
                    let value = ByteCountFormatter.string(fromByteCount: status.usedBytes, countStyle: .decimal)
                    Text("\(label): \(value)")
                }
            case .temporarilyUnavailable:
                Text("peppy.attachment_storage_unavailable", tableName: "Peppy")
            case .unsupported, nil:
                EmptyView()
            }
        }
    }

    private func localizedAttachmentStorage(_ key: String) -> String {
        String(localized: String.LocalizationValue(key), table: "Peppy")
    }
}
