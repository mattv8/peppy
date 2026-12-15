import SwiftUI
import UIKit
#if canImport(PeppyNative)
import PeppyNative
#endif

/// Real native hosted enrollment with production account client and GoogleHostedSignIn SDK.
/// Presents phases: sign-in, billing, passphrase generation, confirmation, and vault provisioning.
/// Keeps secrets transient in String bindings; never logs passphrases or generated values.

@MainActor extension HostedEnrollmentView {
    // MARK: - Logic
    
    func initialize() async {
        do {
            let client = try HostedAccountClient()
            await client.setDiagnostics(model.diagnostics.recorder)
            await client.setDiagnosticsController(model.diagnostics)
            self.client = client
            await refreshAccount()
        } catch {
            self.error = error as? HostedAccountClientError ?? .unavailable
            phase = .error
        }
    }
    
    func refreshAccount() async {
        guard let client else { return }
        phase = .checking
        error = nil
        
        do {
            let gen = uiGeneration
            let acct = try await client.account()
            guard gen == uiGeneration else { return }
            let pending = try await client.pendingProvisioning()
            guard gen == uiGeneration else { return }
            self.provisioning = pending
            
            if let pending, let vaultID = acct.vaultId {
                phase = vaultID == (try pending.view().vaultId) ? .confirm : .existing
            } else if pending != nil {
                phase = .confirm
            } else if acct.vaultId != nil {
                phase = .existing
            } else if acct.access == "read_write" {
                // An orphaned pending secret (checkpoint write failed, or the app died before it)
                // fails closed against any other phrase, so it is reused and never regenerated.
                // A storage error throws to the error phase rather than generating over it.
                let protected = try await client.candidatePendingSecret()
                guard gen == uiGeneration else { return }
                pendingSecretProtected = protected != nil
                if let protected {
                    generatedPassphrase = protected
                } else if generatedPassphrase.isEmpty {
                    generatedPassphrase = generateHostedPassphrase()
                }
                phase = .passphrase
            } else {
                phase = .billing
            }
        } catch let err as HostedAccountClientError {
            self.error = err
            if err == .sessionExpired {
                phase = .signIn
            } else {
                phase = .error
            }
        } catch {
            self.error = .unavailable
            phase = .error
        }
    }
    
    func signInWithGoogle() async {
        guard let client else { return }
        let gen = uiGeneration
        error = nil
        
        do {
            let googleSignIn = GoogleHostedSignIn()
            guard let viewController = UIApplication.shared.connectedScenes
                .compactMap({ $0 as? UIWindowScene })
                .flatMap({ $0.windows })
                .first(where: { $0.isKeyWindow })?
                .rootViewController else {
                throw GoogleHostedSignIn.Error.unavailable
            }
            
            _ = try await googleSignIn.signIn(client: client, presenting: viewController)
            guard gen == uiGeneration else { return }
            
            phase = .checking
            await refreshAccount()
        } catch let err as GoogleHostedSignIn.Error {
            guard gen == uiGeneration else { return }
            if err == .cancelled {
                phase = .signIn
            } else {
                error = .unavailable
                phase = .error
            }
        } catch {
            guard gen == uiGeneration else { return }
            self.error = .unavailable
            phase = .error
        }
    }
    
    func openBillingPage() {
        if let url = URL(string: "https://peppy.pro/account/subscribe") {
            UIApplication.shared.open(url)
        }
        refreshWhenActive = true
    }
    
    func advancePassphrase() {
        guard !generatedPassphrase.isEmpty, isValidPassphrase(), acknowledgement else { return }
        localError = nil
        phase = .confirm
        confirmationPassphrase = ""
    }
    
    func confirmPassphrase() {
        let phrase = confirmationPassphrase
        guard !phrase.isEmpty else {
            localError = "passphrase_mismatch"
            return
        }
        guard provisioning != nil || phrase == generatedPassphrase else {
            localError = "passphrase_mismatch"
            return
        }
        localError = nil
        confirmationPassphrase = ""
        phase = .provisioning
        launchTask { await provisionVault(passphrase: phrase) }
    }
    
    private func provisionVault(passphrase phrase: String) async {
        guard let client, !phrase.isEmpty else { return }
        let gen = uiGeneration
        error = nil
        
        do {
            _ = try await client.prepareVault(passphrase: phrase)
            guard gen == uiGeneration else { return }
            
            let data = try await client.completeVault(passphrase: phrase)
            guard gen == uiGeneration else { return }
            
            let imported = try await model.session.importCredential(data)
            guard gen == uiGeneration,
                  let identity = imported.identity else {
                throw HostedAccountClientError.invalidResponse
            }
            
            try await model.unlockHostedEnrollmentAndBind(passphrase: phrase, client: client, identity: identity)
            try await client.acknowledgeEnrollment(identity: identity, passphrase: phrase)
            await model.load()
            guard gen == uiGeneration else { return }
            clearSecrets()
            dismiss()
        } catch let err as HostedAccountClientError {
            guard gen == uiGeneration else { return }
            self.error = err
            if err == .wrongPassphrase {
                confirmationPassphrase = ""
                localError = "passphrase_mismatch"
                phase = .confirm
            } else if err == .sessionExpired {
                phase = .signIn
            } else if err == .entitlementRequired {
                phase = .billing
            }
        } catch {
            guard gen == uiGeneration else { return }
            self.error = .unavailable
        }
    }
    
    func cancel() {
        uiGeneration &+= 1
        task?.cancel()
        clearSecrets()
        dismiss()
    }

    var switchAccountButton: some View {
        Button { launchTask { await switchAccount() } } label: {
            Text("peppy.settings_server_sign_out", tableName: "Peppy")
        }
        .accessibilityIdentifier("enrollment-switch-account")
        .disabled(task != nil)
    }

    private func switchAccount() async {
        uiGeneration &+= 1
        do {
            try await client?.signOut()
            clearSecrets()
            provisioning = nil
            error = nil
            phase = .signIn
        } catch {
            self.error = .unavailable
            phase = .error
        }
    }

    func launchTask(_ operation: @escaping @MainActor () async -> Void) {
        taskGeneration &+= 1
        let generation = taskGeneration
        task = Task {
            defer { if taskGeneration == generation { task = nil } }
            await operation()
        }
    }
    
    func clearSecrets() {
        generatedPassphrase = ""
        confirmationPassphrase = ""
        acknowledgement = false
        revealPassphrase = false
        pendingSecretProtected = false
        passphrasePasswordSaveState.reset()
    }
    
    func isValidPassphrase() -> Bool {
        let value = generatedPassphrase
        return !value.isEmpty && hostedPassphraseAcceptable(passphrase: value)
    }
    
    func errorMessage(_ error: HostedAccountClientError) -> String {
        switch error {
        case .sessionExpired:
            return NSLocalizedString("peppy.production_session_expired", tableName: "Peppy", bundle: .main, comment: "")
        case .unavailable:
            return NSLocalizedString("peppy.production_hosted_unavailable", tableName: "Peppy", bundle: .main, comment: "")
        case .wrongAccount:
            return NSLocalizedString("peppy.production_account_mismatch", tableName: "Peppy", bundle: .main, comment: "")
        case .wrongPassphrase:
            return NSLocalizedString("peppy.passphrase_mismatch", tableName: "Peppy", bundle: .main, comment: "")
        case .entitlementRequired:
            return NSLocalizedString("peppy.production_billing_pending", tableName: "Peppy", bundle: .main, comment: "")
        case .provisioningInProgress:
            return NSLocalizedString("peppy.production_provision_resume", tableName: "Peppy", bundle: .main, comment: "")
        case .invalidResponse:
            return NSLocalizedString("peppy.production_provision_retry", tableName: "Peppy", bundle: .main, comment: "")
        }
    }
}
