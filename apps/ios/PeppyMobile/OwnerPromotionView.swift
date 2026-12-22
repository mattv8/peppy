import SwiftUI
#if canImport(PeppyNative)
import PeppyNative
#endif

struct OwnerPromotionView: View {
    let model: AppModel
    let host: OwnerPromotionHost
    let onPromoted: (Bool) -> Void
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var colorScheme
    @State private var passphrase = ""
    @State private var submitting = false
    @State private var errorCode: String?

    private var readOnly: Bool {
        model.accountAccess.visibleNotice(for: model.status.identity, now: Date())?.severity == .error
    }
    private var colors: PeppyColorScheme { PeppyTokens.colors(for: colorScheme) }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Text("peppy.owner_promotion_intro", tableName: "Peppy")
                    VStack(alignment: .leading, spacing: 8) {
                        Label { Text("peppy.owner_promotion_manage", tableName: "Peppy") } icon: { Image(systemName: "circle.fill").font(.caption2) }
                        Label { Text("peppy.owner_promotion_phrase_consequence", tableName: "Peppy") } icon: { Image(systemName: "circle.fill").font(.caption2) }
                        Label { Text("peppy.owner_promotion_duration", tableName: "Peppy") } icon: { Image(systemName: "circle.fill").font(.caption2) }
                    }
                    .accessibilityIdentifier("owner-promotion-consequences")
                }
                Section {
                    if readOnly {
                        Text("peppy.owner_promotion_read_only", tableName: "Peppy")
                            .accessibilityIdentifier("owner-promotion-read-only-notice")
                    }
                    SecureField(text: $passphrase) {
                        Text("peppy.passphrase_field", tableName: "Peppy")
                    }
                        .autocorrectionDisabled()
                        .textContentType(.password)
                        .disabled(readOnly || submitting)
                        .onSubmit { submit() }
                        .accessibilityIdentifier("owner-promotion-passphrase-field")
                    if let errorCode {
                        Text(Self.errorMessage(for: errorCode))
                            .foregroundStyle(colors.Error)
                            .accessibilityIdentifier("owner-promotion-error")
                    }
                    if model.status.identity?.origin == "https://peppy.pro",
                       errorCode == "account-required" || errorCode == "foreign_vault" {
                        Button {
                            submitting = true
                            Task {
                                if await model.reauthorizeHostedAccountForEnrollment() { errorCode = nil }
                                submitting = false
                            }
                        } label: {
                            Text("peppy.hosted_sign_in_google", tableName: "Peppy")
                        }
                        .disabled(submitting || !GoogleHostedSignIn.isAvailable())
                        .accessibilityIdentifier("owner-promotion-signin-button")
                    }
                    Button { submit() } label: {
                        HStack {
                            if submitting { ProgressView() }
                            Text("peppy.owner_promotion_submit", tableName: "Peppy")
                        }
                    }
                    .disabled(readOnly || submitting || passphrase.isEmpty)
                    .accessibilityIdentifier("owner-promotion-submit-button")
                }
            }
            .navigationTitle(Text("peppy.owner_promotion_title", tableName: "Peppy"))
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button { passphrase = ""; dismiss() } label: {
                        Text("peppy.cancel", tableName: "Peppy")
                    }
                    .disabled(submitting)
                    .accessibilityIdentifier("owner-promotion-cancel-button")
                }
            }
        }
        .accessibilityIdentifier("owner-promotion-sheet")
        .interactiveDismissDisabled(submitting)
        .onChange(of: errorCode) { _, code in
            guard let code else { return }
            AccessibilityNotification.Announcement(Self.errorMessage(for: code)).post()
        }
        .onDisappear { passphrase = "" }
    }

    private static func errorMessage(for code: String) -> String {
        if code == "foreign_vault" {
            return "Sign in with the Peppy account that owns this vault."
        }
        return NSLocalizedString(errorKey(for: code), tableName: "Peppy", comment: "")
    }

    private func submit() {
        guard !readOnly, !submitting, !passphrase.isEmpty else { return }
        let phrase = passphrase
        passphrase = ""
        submitting = true
        errorCode = nil
        Task {
            let result = await host.promote(passphrase: phrase, accountReadOnly: readOnly)
            submitting = false
            switch result {
            case .promoted(let alreadyOwner):
                onPromoted(alreadyOwner)
                dismiss()
            case .failed(let code):
                errorCode = code
            }
        }
    }

    private static func errorKey(for code: String) -> String {
        switch code {
        case "offline": return "peppy.owner_promotion_offline"
        case "wrong-passphrase": return "peppy.owner_promotion_wrong_phrase"
        case "promotion_limited": return "peppy.owner_promotion_limited"
        case "device_not_eligible", "lock-required": return "peppy.owner_promotion_ineligible"
        case "account-required", "enrollment_unauthorized": return "peppy.owner_promotion_account_required"
        case "stale_device_epoch", "admission_key_unavailable": return "peppy.owner_promotion_stale_epoch"
        case "secure-store-unavailable": return "peppy.owner_promotion_storage_unavailable"
        case "operation_not_permitted": return "peppy.owner_promotion_read_only"
        default: return "peppy.owner_promotion_failed"
        }
    }
}
