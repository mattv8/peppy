import SwiftUI
import UIKit

/// Native first-owner and direct shared-secret admission. The generated Rust
/// client owns every request, proof, root import, and device credential.

@MainActor extension SelfHostedEnrollmentView {
    func submitJoin() {
        let origin = enrollment.origin
        let secret = enrollment.sharedSecret
        let vaultOwner = enrollment.vaultOwner.isEmpty ? nil : enrollment.vaultOwner
        Task {
            await model.joinWithSharedSecret(origin: origin, vaultID: nil, vaultOwner: vaultOwner, passphrase: secret)
            finishIfReady()
        }
    }

    func submitSignIn() {
        let origin = enrollment.origin
        let username = enrollment.signInUsername
        let password = enrollment.signInPassword
        Task {
            guard await model.signIn(origin: origin, username: username, password: password) else { return }
            enrollment.signInPassword = ""
            enrollment.signingIn = false
            enrollment.joining = true
        }
    }

    func submitOwnerClaim() {
        let origin = enrollment.origin
        let setupToken = enrollment.setupToken
        let username = enrollment.ownerUsername
        let adminPassword = enrollment.adminPassword
        let passphrase = enrollment.generatedSecret
        Task {
            await model.claimInstance(
                origin: origin,
                setupToken: setupToken,
                username: username,
                adminPassword: adminPassword,
                passphrase: passphrase
            )
            finishIfReady()
        }
    }

    func discoverServer() {
        guard !isCheckingServer else { return }
        let requestedOrigin = enrollment.origin
        let epoch = enrollment.beginDiscovery()
        isCheckingServer = true
        Task {
            defer { isCheckingServer = false }
            guard let discovery = await model.discoverSelfHostedInstance(origin: requestedOrigin), !enrollment.joining else { return }
            if discovery.claimed {
                enrollment.origin = discovery.origin
                enrollment.claimedChooserActive = true
                if let pending = await model.pendingVaultRequest(origin: discovery.origin) {
                    enrollment.displayName = pending.displayName
                    if pending.hasPreparedOwnerMaterial {
                        enrollment.applyPreparedOwnerMaterial(storedSecret: pending.hasStoredVaultSecret)
                        enrollment.inviteStage = .approved
                    } else {
                        enrollment.inviteStage = .waiting
                    }
                }
                return
            }
            enrollment.applyDiscovery(
                canonicalOrigin: discovery.origin,
                setupCodeRequired: discovery.setupCodeRequired,
                requestedOrigin: requestedOrigin,
                epoch: epoch
            )
        }
    }

    private func finishIfReady() {
        guard model.status.identity != nil else { return }
        enrollment.clearSecrets()
        isPresented = false
    }

    func submitInviteRequest() {
        let link = enrollment.inviteLink
        let name = enrollment.displayName
        let expectedOrigin = enrollment.origin.isEmpty ? nil : enrollment.origin
        let epoch = enrollment.inviteEpoch
        Task {
            guard let progress = await model.beginVaultRequest(inviteLink: link, displayName: name, expectedOrigin: expectedOrigin), enrollment.isCurrentInviteEpoch(epoch) else { return }
            enrollment.origin = progress.origin
            enrollment.inviteStage = .waiting
        }
    }

    func pollVaultRequest() async {
        var delay: UInt64 = 1
        let epoch = enrollment.inviteEpoch
        while enrollment.inviteStage == .waiting && scenePhase == .active && !Task.isCancelled {
            guard let progress = await model.vaultRequestStatus(origin: enrollment.origin) else {
                guard !Task.isCancelled, enrollment.isCurrentInviteEpoch(epoch), enrollment.inviteStage == .waiting, scenePhase == .active else { return }
                try? await Task.sleep(for: .seconds(delay))
                delay = min(delay == 1 ? 2 : delay == 2 ? 5 : 10, 10)
                continue
            }
            guard !Task.isCancelled, enrollment.isCurrentInviteEpoch(epoch), enrollment.inviteStage == .waiting, scenePhase == .active else { return }
            switch progress.state {
            case "approved":
                enrollment.inviteStage = .approved
            case "completed" where progress.hasPreparedOwnerMaterial:
                enrollment.applyPreparedOwnerMaterial(storedSecret: progress.hasStoredVaultSecret)
                enrollment.inviteStage = .approved
            case "completed":
                model.vaultRequestRecoveryRequired()
                enrollment.inviteStage = .expired
            case "denied": enrollment.inviteStage = .denied
            case "expired": enrollment.inviteStage = .expired
            default: break
            }
        }
    }

    func submitCreateVault() {
        let origin = enrollment.origin
        let username = enrollment.vaultUsername
        let password = enrollment.vaultPassword
        let secret = vaultSecretForSubmission()
        Task {
            await model.createVault(origin: origin, username: username, adminPassword: password, passphrase: secret)
            finishIfReady()
        }
    }

    /// Stored secrets are resolved natively (empty value). A prepared request without a stored copy uses the re-entered secret.
    private func vaultSecretForSubmission() -> String {
        if enrollment.requiresEnteredSecret { return enrollment.savedSecret }
        if enrollment.requiresSavedSecret { return "" }
        prepareFreshVaultSecret()
        return enrollment.generatedSecret
    }

    /// A fresh approved invite generates its vault secret up front so the create button can enable.
    /// Resumed requests keep their stored or re-entered material.
    func prepareFreshVaultSecret() {
        guard !enrollment.vaultSecretPrepared, !enrollment.requiresSavedSecret, !enrollment.requiresEnteredSecret else { return }
        enrollment.prepareVaultSecret(using: generateHostedPassphrase)
    }

    func cancelInvite() {
        if enrollment.vaultSecretPrepared || enrollment.requiresSavedSecret {
            model.vaultRequestRecoveryRetained()
            return
        }
        guard !isCancellingInvite else { return }
        let origin = enrollment.origin
        isCancellingInvite = true
        Task {
            let didCancel = await model.cancelVaultRequest(origin: origin)
            guard !Task.isCancelled else { return }
            isCancellingInvite = false
            if didCancel { restartEnrollment() }
        }
    }

    func restartEnrollment() {
        enrollment.clearInvite()
        enrollment.claimedChooserActive = !enrollment.origin.isEmpty
    }

    func cancel() {
        enrollment.clearSecrets()
        isPresented = false
    }

    func labeledProgress(_ key: String, id: String) -> some View {
        HStack {
            if reduceMotion {
                Image(systemName: "hourglass").accessibilityHidden(true)
            } else {
                ProgressView().accessibilityHidden(true)
            }
            Text(NSLocalizedString(key, tableName: "Peppy", comment: ""))
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel(Text(NSLocalizedString(key, tableName: "Peppy", comment: "")))
        .accessibilityIdentifier(id)
    }
}
