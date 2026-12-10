import SwiftUI
import UIKit
#if canImport(PeppyNative)
import PeppyNative
#endif

/// Real native hosted enrollment with production account client and GoogleHostedSignIn SDK.
/// Presents phases: sign-in, billing, passphrase generation, confirmation, and vault provisioning.
/// Keeps secrets transient in String bindings; never logs passphrases or generated values.
@MainActor
struct HostedEnrollmentView: View {
    @Environment(\.dismiss) var dismiss
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.scenePhase) private var scenePhase
    
    let model: AppModel
    let onPairExisting: () -> Void
    
    @State var client: HostedAccountClient?
    @State var phase: EnrollmentPhase = .loading
    @State var provisioning: NativeHostedProvisioning?
    
    // Transient secrets: never saved, logged or shared
    @State var generatedPassphrase = ""
    @State var confirmationPassphrase = ""
    @State var acknowledgement = false
    @State var revealPassphrase = false
    /// A pending secret from an interrupted prepare is stored for this account; it must be reused.
    @State var pendingSecretProtected = false
    
    @State var error: HostedAccountClientError?
    @State var localError: String?
    @State var uiGeneration = 0
    @State var task: Task<Void, Never>?
    @State var taskGeneration = 0
    @State private var sensitiveContentHidden = false
    @State var refreshWhenActive = false
    @State var passphrasePasswordSaveState = PassphrasePasswordSaveState()
    
    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    content
                        .padding(24)
                        .frame(maxWidth: 560, alignment: .leading)
                }
            }
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("Cancel") { cancel() }.accessibilityIdentifier("enrollment-cancel")
                }
            }
        }
        .task { await initialize() }
        .onChange(of: scenePhase) { _, phase in
            if phase != .active {
                sensitiveContentHidden = true
                confirmationPassphrase = ""
            } else {
                sensitiveContentHidden = false
                if refreshWhenActive {
                    refreshWhenActive = false
                    launchTask { await refreshAccount() }
                }
            }
        }
        .onDisappear { task?.cancel(); clearSecrets() }
    }
    
    @ViewBuilder private var content: some View {
        if sensitiveContentHidden && (phase == .passphrase || phase == .confirm) {
            ProgressView().accessibilityIdentifier("enrollment-sensitive-content-hidden")
        } else {
            switch phase {
        case .loading:
            ProgressView().accessibilityIdentifier("enrollment-loading")
        case .signIn:
            signInView
        case .checking:
            checkingView
        case .billing:
            billingView
        case .passphrase:
            passphraseView
        case .confirm:
            confirmView
        case .provisioning:
            provisioningView
        case .existing:
            existingVaultView
            case .error:
                errorView
            }
        }
    }
    
    private var signInView: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Text("peppy.hosted_sign_in_headline", tableName: "Peppy").font(.title.bold())
                InfoButton(topic: String(localized: "peppy.hosted_sign_in_headline", table: "Peppy"), title: String(localized: "peppy.hosted_sign_in_headline", table: "Peppy"), body: String(localized: "peppy.hosted_sign_in_body", table: "Peppy"), id: "info-hosted-signin")
            }
            
            if GoogleHostedSignIn.isAvailable() {
                Button {
                    launchTask { await signInWithGoogle() }
                } label: {
                    Text("peppy.hosted_sign_in_google", tableName: "Peppy")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .tint(colors.Accent)
                .foregroundStyle(colors.AccentText)
                .accessibilityIdentifier("enrollment-signin-google")
                .disabled(task != nil)
            } else {
                Text("peppy.production_provider_unconfigured", tableName: "Peppy")
                    .foregroundStyle(colors.Error)
                    .accessibilityIdentifier("enrollment-config-unavailable")
            }
            
            if let err = error {
                Text(errorMessage(err))
                    .foregroundStyle(colors.Error)
                    .accessibilityIdentifier("enrollment-signin-error")
            }
        }
        .accessibilityIdentifier("enrollment-signin-screen")
    }
    
    private var checkingView: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("peppy.hosted_account_checking", tableName: "Peppy").font(.title.bold())
            ProgressView().accessibilityIdentifier("enrollment-checking-progress")
        }
        .accessibilityIdentifier("enrollment-checking-screen")
    }
    
    private var billingView: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Text("peppy.hosted_subscribe_headline", tableName: "Peppy").font(.title.bold())
                InfoButton(topic: String(localized: "peppy.hosted_subscribe_headline", table: "Peppy"), title: String(localized: "peppy.hosted_subscribe_headline", table: "Peppy"), body: String(localized: "peppy.hosted_subscribe_body", table: "Peppy"), id: "info-hosted-billing")
            }
            
            Button {
                openBillingPage()
            } label: {
                Text("peppy.hosted_subscribe_cta", tableName: "Peppy")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .tint(colors.Accent)
            .foregroundStyle(colors.AccentText)
            .accessibilityIdentifier("enrollment-billing-button")
            
            Text("peppy.production_billing_body", tableName: "Peppy")
                .font(.footnote)
                .foregroundStyle(colors.TextSecondary)

            if let err = error {
                Text(errorMessage(err))
                    .foregroundStyle(colors.Error)
                    .accessibilityIdentifier("enrollment-billing-error")
            }
            switchAccountButton
        }
        .accessibilityIdentifier("enrollment-billing-screen")
    }

    private var passphraseView: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Text("peppy.passphrase_create_headline", tableName: "Peppy")
                    .font(.title.bold())
                    .accessibilityAddTraits(.isHeader)
                InfoButton(topic: String(localized: "peppy.passphrase_create_headline", table: "Peppy"), title: String(localized: "peppy.passphrase_create_headline", table: "Peppy"), body: String(localized: "peppy.passphrase_create_body", table: "Peppy"), id: "info-passphrase-create")
            }
            Text("peppy.passphrase_irrecoverable_warn", tableName: "Peppy").font(.footnote)
            
            passphraseField("passphrase_field", text: passphraseBinding, locked: pendingSecretProtected)

            if passphrasePasswordSaveState.status == .saved {
                Label {
                    Text("peppy.passphrase_saved_password_manager", tableName: "Peppy")
                } icon: {
                    Image(systemName: "checkmark")
                }
                .accessibilityIdentifier("enrollment-passphrase-saved-password-manager")
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    Button {
                        let phrase = generatedPassphrase
                        let username = String(localized: "peppy.passphrase_password_manager_username", table: "Peppy")
                        launchTask {
                            await passphrasePasswordSaveState.save(
                                username: username,
                                phrase: phrase,
                                using: SystemPassphrasePasswordSaver()
                            )
                        }
                    } label: {
                        HStack {
                            if passphrasePasswordSaveState.status == .saving {
                                ProgressView()
                            }
                            Text("peppy.passphrase_save_password_manager", tableName: "Peppy")
                        }
                        .frame(maxWidth: .infinity, minHeight: 44)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.bordered)
                    .accessibilityIdentifier("enrollment-passphrase-save-password-manager")
                    .disabled(!isValidPassphrase() || task != nil)

                    Text("peppy.passphrase_save_password_manager_note", tableName: "Peppy")
                        .font(.footnote)
                        .foregroundStyle(colors.TextSecondary)
                        .accessibilityIdentifier("enrollment-passphrase-save-password-manager-note")

                    if passphrasePasswordSaveState.status == .failed {
                        Label {
                            Text("peppy.passphrase_save_password_manager_failed", tableName: "Peppy")
                        } icon: {
                            Image(systemName: "exclamationmark.circle")
                        }
                        .foregroundStyle(colors.Error)
                        .accessibilityIdentifier("enrollment-passphrase-save-password-manager-failed")
                    }
                }
            }
            
            Button {
                generatedPassphrase = generateHostedPassphrase()
                acknowledgement = false
                localError = nil
                passphrasePasswordSaveState.reset()
            } label: {
                Text("peppy.passphrase_generate_cta", tableName: "Peppy")
            }
            .accessibilityIdentifier("enrollment-passphrase-generate")
            .disabled(task != nil || pendingSecretProtected)
            
            Button {
                let value = generatedPassphrase
                UIPasteboard.general.setItems([["public.utf8-plain-text": value]], options: [.localOnly: true, .expirationDate: Date().addingTimeInterval(60)])
            } label: {
                Text("peppy.passphrase_copy", tableName: "Peppy")
            }
            .accessibilityIdentifier("enrollment-passphrase-copy")
            .disabled(task != nil || generatedPassphrase.isEmpty)
            
            Button {
                revealPassphrase.toggle()
            } label: {
                Text(LocalizedStringKey(revealPassphrase ? "peppy.passphrase_hide" : "peppy.passphrase_show"), tableName: "Peppy")
            }
            .accessibilityIdentifier("enrollment-passphrase-reveal")
            .disabled(task != nil)
            
            Toggle(isOn: $acknowledgement) {
                Text("peppy.passphrase_ack_label", tableName: "Peppy")
            }
            .accessibilityIdentifier("enrollment-passphrase-ack")
            .disabled(task != nil)
            
            Button {
                advancePassphrase()
            } label: {
                Text("peppy.passphrase_create_submit", tableName: "Peppy")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .tint(colors.Accent)
            .foregroundStyle(colors.AccentText)
            .accessibilityIdentifier("enrollment-passphrase-submit")
            .disabled(!isValidPassphrase() || !acknowledgement || task != nil)
            
            if let localErr = localError {
                Text(LocalizedStringKey("peppy.\(localErr)"), tableName: "Peppy")
                    .foregroundStyle(colors.Error)
                    .accessibilityIdentifier("enrollment-passphrase-error")
            }
            switchAccountButton
        }
        .accessibilityIdentifier("enrollment-passphrase-screen")
        .onChange(of: passphrasePasswordSaveState.status) { _, status in
            switch status {
            case .saved:
                AccessibilityNotification.Announcement(String(localized: "peppy.passphrase_saved_password_manager", table: "Peppy")).post()
            case .failed:
                AccessibilityNotification.Announcement(String(localized: "peppy.passphrase_save_password_manager_failed", table: "Peppy")).post()
            case .idle, .saving:
                break
            }
        }
    }
    
    private var confirmView: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("peppy.passphrase_confirm_headline", tableName: "Peppy").font(.title.bold())
            Text("peppy.passphrase_confirm_body", tableName: "Peppy")
            
            passphraseField("passphrase_confirm_field", text: $confirmationPassphrase)
            
            Button {
                confirmPassphrase()
            } label: {
                Text("peppy.continue", tableName: "Peppy")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .tint(colors.Accent)
            .foregroundStyle(colors.AccentText)
            .accessibilityIdentifier("enrollment-confirm-submit")
            .disabled(confirmationPassphrase.isEmpty || task != nil)
            
            if let localErr = localError {
                Text(LocalizedStringKey("peppy.\(localErr)"), tableName: "Peppy")
                    .foregroundStyle(colors.Error)
                    .accessibilityIdentifier("enrollment-confirm-error")
            }
        }
        .accessibilityIdentifier("enrollment-confirm-screen")
    }
    
    private var provisioningView: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("peppy.provisioning_headline", tableName: "Peppy").font(.title.bold())
            ProgressView().accessibilityIdentifier("enrollment-provisioning-progress")
            
            if let err = error {
                Text(errorMessage(err))
                    .foregroundStyle(colors.Error)
                    .accessibilityIdentifier("enrollment-provisioning-error")
                
                Button {
                    confirmationPassphrase = ""
                    launchTask { await refreshAccount() }
                } label: {
                    Text("peppy.try_again", tableName: "Peppy")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .tint(colors.Accent)
                .foregroundStyle(colors.AccentText)
                .accessibilityIdentifier("enrollment-provisioning-retry")
            }
        }
        .accessibilityIdentifier("enrollment-provisioning-screen")
    }
    
    private var existingVaultView: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("peppy.hosted_join_headline", tableName: "Peppy").font(.title.bold())
            Text("peppy.hosted_join_body", tableName: "Peppy")
            
            Button {
                dismiss()
                DispatchQueue.main.async { onPairExisting() }
            } label: {
                Text("peppy.production_join_cta", tableName: "Peppy")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .tint(colors.Accent)
            .foregroundStyle(colors.AccentText)
            .accessibilityIdentifier("enrollment-pair-existing")
            Link(destination: URL(string: "https://peppy.pro/account")!) {
                Text("peppy.production_manage_account", tableName: "Peppy")
            }.accessibilityIdentifier("enrollment-existing-manage-account")
        }
        .accessibilityIdentifier("enrollment-existing-vault-screen")
    }
    
    private var errorView: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("peppy.hosted_sign_in_headline", tableName: "Peppy").font(.title.bold())
            if let err = error {
                Text(errorMessage(err))
                    .foregroundStyle(colors.Error)
            }
            
            Button {
                phase = .signIn
                error = nil
            } label: {
                Text("peppy.back", tableName: "Peppy")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .tint(colors.Accent)
            .foregroundStyle(colors.AccentText)
            .accessibilityIdentifier("enrollment-error-back")
            switchAccountButton
        }
        .accessibilityIdentifier("enrollment-error-screen")
    }
    
    private var colors: PeppyColorScheme {
        PeppyTokens.colors(for: colorScheme)
    }
    
    private func passphraseField(_ key: String, text binding: Binding<String>, locked: Bool = false) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(LocalizedStringKey("peppy.\(key)"), tableName: "Peppy").font(.subheadline)
            if revealPassphrase {
                TextField("", text: binding)
            } else {
                SecureField("", text: binding)
            }
        }
        .textContentType(.password)
        .textInputAutocapitalization(.never)
        .autocorrectionDisabled()
        .privacySensitive()
        .textFieldStyle(.roundedBorder)
            .accessibilityIdentifier(key == "passphrase_confirm_field" ? "enrollment-confirm-passphrase-field" : "enrollment-passphrase-field")
        .disabled(task != nil || locked)
    }

    private var passphraseBinding: Binding<String> {
        Binding(
            get: { generatedPassphrase },
            set: { value in
                guard value != generatedPassphrase else { return }
                generatedPassphrase = value
                passphrasePasswordSaveState.reset()
            }
        )
    }
}

enum EnrollmentPhase: Equatable {
    case loading
    case signIn
    case checking
    case billing
    case passphrase
    case confirm
    case provisioning
    case existing
    case error
}
