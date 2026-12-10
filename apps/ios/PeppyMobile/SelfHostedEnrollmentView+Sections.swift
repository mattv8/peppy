import SwiftUI
import UIKit

/// Native first-owner and direct shared-secret admission. The generated Rust
/// client owns every request, proof, root import, and device credential.

@MainActor extension SelfHostedEnrollmentView {
    var joinSection: some View {
        Group {
            Section("Connect to your server") {
                serverURLField
                SecureField("Vault shared secret", text: $enrollment.sharedSecret)
                    .textContentType(.password)
                    .accessibilityIdentifier("self-hosted-shared-secret")
                TextField(String(localized: "peppy.enrollment_vault_owner_label", table: "Peppy"), text: $enrollment.vaultOwner)
                    .textInputAutocapitalization(.never)
                    .accessibilityIdentifier("vault-owner-input")
            }
            Section {
                Button("Connect with shared secret") { submitJoin() }
                    .disabled(!enrollment.canSubmitJoin || isUnavailable)
                    .accessibilityIdentifier("self-hosted-manual-submit")
                modeButton
            }
        }
    }

    var ownerCredentialsSection: some View {
        Group {
            Section {
                serverURLField
                if enrollment.discoveredOrigin != nil {
                    setupModeCredentials
                }
            } header: {
                HStack {
                    Text("Set up your Peppy server")
                    Spacer()
                }
            }
            Section {
                if enrollment.discoveredOrigin == nil {
                    Button("Check server") { discoverServer() }
                        .disabled(enrollment.origin.isEmpty || isUnavailable)
                        .accessibilityIdentifier("self-hosted-check-server")
                } else {
                    Button("Continue") {
                        enrollment.prepareOwnerSecret(using: generateHostedPassphrase)
                    }
                    .disabled(!enrollment.canContinueOwnerSetup || isUnavailable)
                    .accessibilityIdentifier("self-hosted-owner-continue")
                }
                modeButton
            }
        }
    }

    private var setupModeCredentials: some View {
        Group {
            if enrollment.setupCodeRequired {
                SecureField(String(localized: "peppy.enrollment_setup_code", table: "Peppy"), text: $enrollment.setupToken)
                    .textContentType(.oneTimeCode)
                    .accessibilityIdentifier("self-hosted-setup-token")
                Text(String(localized: "peppy.enrollment_setup_protected", table: "Peppy"))
                    .font(.footnote)
                    .accessibilityIdentifier("self-hosted-setup-mode-hint")
            } else {
                Text(String(localized: "peppy.enrollment_setup_open", table: "Peppy"))
                    .font(.footnote)
                    .accessibilityIdentifier("self-hosted-setup-mode-hint")
            }
            SecureField("Admin password", text: $enrollment.adminPassword)
                .textContentType(.newPassword)
                .accessibilityIdentifier("self-hosted-admin-password")
            TextField(String(localized: "peppy.enrollment_username_label", table: "Peppy"), text: $enrollment.ownerUsername)
                .textInputAutocapitalization(.never)
                .textContentType(.username)
                .accessibilityIdentifier("self-hosted-owner-username")
            SecureField("Confirm admin password", text: $enrollment.confirmation)
                .textContentType(.newPassword)
                .accessibilityIdentifier("self-hosted-admin-password-confirmation")
            Text(enrollment.setupCodeRequired
                ? "The setup code claims this server. Your admin password manages it; neither is your vault shared secret."
                : "Your admin password manages this server. It is not your vault shared secret.")
                .font(.footnote)
        }
    }

    var ownerSecretSection: some View {
        Group {
            Section {
                Button("Create owner account") { submitOwnerClaim() }
                    .disabled(!enrollment.ownerClaimEnabled(
                        isBusy: model.activity != .idle,
                        sceneIsActive: scenePhase == .active
                    ))
                    .accessibilityIdentifier("self-hosted-owner-submit")
                Button("Back") {
                    enrollment.ownerStep = .credentials
                }
                .disabled(model.activity != .idle)
                modeButton
            }
        }
    }

    var claimedChooserSection: some View {
        Section("Connect to your server") {
            Button(String(localized: "peppy.enrollment_signin_password_label", table: "Peppy")) {
                enrollment.signingIn = true
            }
            .accessibilityIdentifier("claimed-chooser-signin")
            Button(String(localized: "peppy.enrollment_signin_connect_label", table: "Peppy")) {
                enrollment.joining = true
            }
            .accessibilityIdentifier("claimed-chooser-connect")
            Button(String(localized: "peppy.enrollment_signin_invite_label", table: "Peppy")) {
                enrollment.beginInviteRequest()
            }
            .accessibilityIdentifier("claimed-chooser-invite")
        }
    }

    var signInSection: some View {
        Group {
            Section(String(localized: "peppy.enrollment_signin_password_label", table: "Peppy")) {
                TextField(String(localized: "peppy.enrollment_username_label", table: "Peppy"), text: $enrollment.signInUsername)
                    .textInputAutocapitalization(.never).textContentType(.username).accessibilityIdentifier("signin-username-input")
                SecureField("Password", text: $enrollment.signInPassword)
                    .textContentType(.password).accessibilityIdentifier("signin-password-input")
            }
            Section {
                Button(String(localized: "peppy.enrollment_signin_cta", table: "Peppy")) { submitSignIn() }
                    .disabled(enrollment.signInPassword.isEmpty || isUnavailable).accessibilityIdentifier("signin-submit")
                Button("Back") { enrollment.signingIn = false }.accessibilityIdentifier("signin-back")
            }
        }
    }

    @ViewBuilder var inviteSection: some View {
        switch enrollment.inviteStage {
        case .request: inviteRequestSection
        case .waiting: inviteWaitingSection
        case .approved: inviteApprovedSection
        case .denied: inviteTerminalSection(denied: true)
        case .expired: inviteTerminalSection(denied: false)
        case .none: EmptyView()
        }
    }

    private var inviteRequestSection: some View {
        Group {
            Section(String(localized: "peppy.enrollment_invite_request_headline", table: "Peppy")) {
                TextField(String(localized: "peppy.enrollment_invite_link_label", table: "Peppy"), text: $enrollment.inviteLink)
                    .keyboardType(.URL).textInputAutocapitalization(.never)
                    .accessibilityIdentifier("invite-link-input")
                TextField(String(localized: "peppy.enrollment_display_name_label", table: "Peppy"), text: $enrollment.displayName)
                    .textContentType(.name).accessibilityIdentifier("display-name-input")
            }
            Section {
                Button(String(localized: "peppy.enrollment_invite_request_cta", table: "Peppy")) { submitInviteRequest() }
                    .disabled(enrollment.inviteLink.isEmpty || enrollment.displayName.isEmpty || isUnavailable)
                    .accessibilityIdentifier("invite-submit")
                Button(String(localized: "peppy.enrollment_invite_cancel_cta", table: "Peppy")) { restartEnrollment() }
            }
        }
    }

    private var inviteWaitingSection: some View {
        Group {
            Section {
                Text(String(localized: "peppy.enrollment_invite_waiting_headline", table: "Peppy"))
                    .accessibilityAddTraits(.isHeader).accessibilityIdentifier("invite-waiting-headline")
                Text(String(localized: "peppy.enrollment_invite_waiting_body", table: "Peppy"))
                Text(String(localized: "peppy.enrollment_invite_waiting_hint", table: "Peppy")).font(.footnote)
                if model.activity == .enrolling { ProgressView().accessibilityIdentifier("invite-waiting-progress") }
            }
            Section {
                Button(String(localized: "peppy.enrollment_invite_cancel_cta", table: "Peppy")) { cancelInvite() }
                    .accessibilityIdentifier("invite-waiting-cancel")
            }
        }
        .task(id: enrollment.inviteStage == .waiting && scenePhase == .active) { await pollVaultRequest() }
    }

    private var inviteApprovedSection: some View {
        Group {
            Section(String(localized: "peppy.enrollment_invite_approved_headline", table: "Peppy")) {
                Text(String(localized: "peppy.enrollment_invite_approved_body", table: "Peppy"))
                TextField(String(localized: "peppy.enrollment_username_label", table: "Peppy"), text: $enrollment.vaultUsername)
                    .textInputAutocapitalization(.never).textContentType(.username).accessibilityIdentifier("vault-username-input")
                SecureField("Password", text: $enrollment.vaultPassword).textContentType(.newPassword).accessibilityIdentifier("vault-password-input")
                SecureField("Confirm password", text: $enrollment.vaultPasswordConfirmation).textContentType(.newPassword).accessibilityIdentifier("vault-password-confirmation")
                Text(String(localized: "peppy.enrollment_invite_approved_secure_hint", table: "Peppy")).font(.footnote)
                if enrollment.requiresEnteredSecret {
                    SecureField("Vault shared secret", text: $enrollment.savedSecret)
                        .textContentType(.password)
                        .accessibilityIdentifier("vault-shared-secret-input")
                }
                if enrollment.savedSecretHintVisible {
                    Text("peppy.owner_phone_secret_saved_hint", tableName: "Peppy").font(.footnote)
                }
            }
            .onAppear { prepareFreshVaultSecret() }
            Section {
                Button(String(localized: "peppy.enrollment_create_vault_cta", table: "Peppy")) { submitCreateVault() }
                    .disabled(!enrollment.canSubmitVaultCreation || isUnavailable).accessibilityIdentifier("create-vault-submit")
            }
        }
    }

    private func inviteTerminalSection(denied: Bool) -> some View {
        Group {
            Section {
                Text(String(localized: denied ? "peppy.enrollment_invite_denied_headline" : "peppy.enrollment_invite_expired_headline", table: "Peppy"))
                    .accessibilityAddTraits(.isHeader).accessibilityIdentifier(denied ? "invite-denied-headline" : "invite-expired-headline")
                Text(String(localized: denied ? "peppy.enrollment_invite_denied_body" : "peppy.enrollment_invite_expired_body", table: "Peppy")).foregroundStyle(colors.Error)
            }
            Section { Button(String(localized: "peppy.enrollment_invite_restart_cta", table: "Peppy")) { restartEnrollment() }.accessibilityIdentifier("invite-restart") }
        }
    }

    private var serverURLField: some View {
        TextField("Server URL", text: $enrollment.origin)
            .textInputAutocapitalization(.never)
            .keyboardType(.URL)
            .accessibilityIdentifier("self-hosted-server-url")
    }

    private var modeButton: some View {
        Button(enrollment.joining ? "Set up a new server instead" : "Already have a server?") {
            enrollment.switchMode()
        }
        .disabled(model.activity != .idle)
    }

    var colors: PeppyColorScheme {
        PeppyTokens.colors(for: colorScheme)
    }

    private var isUnavailable: Bool {
        model.activity != .idle || isCheckingServer || isCheckingPendingSecret || isCancellingInvite || scenePhase != .active
    }

    @ViewBuilder var operationStatus: some View {
        if isCheckingServer || isCheckingPendingSecret {
            labeledProgress("peppy.production_pairing_checking", id: "self-hosted-enrollment-checking")
        } else if isCancellingInvite {
            labeledProgress("peppy.production_pairing_cancelling", id: "self-hosted-enrollment-cancelling")
        } else if model.activity == .enrolling {
            labeledProgress("peppy.production_pairing_connecting", id: "self-hosted-enrollment-progress")
        }
    }
}
