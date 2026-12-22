import Foundation
import Observation
#if canImport(LocalAuthentication)
import LocalAuthentication
#endif
#if canImport(UIKit)
import UIKit
#endif
#if canImport(PeppyNative)
import PeppyNative
#endif

/// Main-actor UI state over the `NativeSession` actor. Holds no secrets: the passphrase lives
/// only in the SecureField binding until it is handed to the core once.

@MainActor extension AppModel {
    /// Non-destructive: the encrypted database, keys and queued work stay archived on this device.
    func disconnect() async {
        await prepareIdentityTeardown()
        await run(.disconnecting) { try await $0.disconnect() }
        await finishIdentityTeardownIfGone()
        await refreshDiagnosticsState()
    }

    func disconnectLocalOnly() async {
        await prepareIdentityTeardown()
        await run(.disconnecting) { try await $0.disconnectLocalOnly() }
        await finishIdentityTeardownIfGone()
        await refreshDiagnosticsState()
        if status.identity == nil {
            lastError = "Signed out locally only. This device credential may remain active on the server until it can be revoked."
        }
    }

    func unlock(passphrase: String) async {
        await run(.unlocking) { try await $0.unlock(passphrase: passphrase) }
    }

    func unlockHostedEnrollmentAndBind(passphrase: String, client: HostedAccountClient, identity: EnrollmentIdentity) async throws {
        activity = .unlocking
        defer { activity = .idle }
        let unlocked = try await session.unlock(passphrase: passphrase)
        guard unlocked.identity == identity, unlocked.keysUnlocked else { throw ClientError.identityMismatch }
        try await client.bindVerifiedEnrollmentSecret(passphrase, identity: identity)
        setStatus(unlocked)
    }

    func claimInstance(origin: String, setupToken: String, username: String, adminPassword: String, passphrase: String) async {
        activity = .enrolling
        defer { activity = .idle }
        do {
            let claimed = try await session.claimInstance(
                origin: origin,
                setupToken: setupToken,
                username: username,
                adminPassword: adminPassword,
                passphrase: passphrase,
                deviceName: UIDevice.current.name
            )
            setStatus(claimed)
            lastError = nil
        } catch {
            let failure = error as? ClientError
            lastError = setupErrorMessage(for: failure) ?? failure?.userMessage ?? "Unexpected error."
        }
    }

    func discoverSelfHostedInstance(origin: String) async -> SelfHostedInstanceDiscovery? {
        activity = .enrolling
        defer { activity = .idle }
        do {
            let discovery = try await session.discoverSelfHostedInstance(origin: origin)
            lastError = nil
            return discovery
        } catch {
            lastError = setupErrorMessage(for: error as? ClientError) ?? "Could not check this server. Verify the URL and try again."
            return nil
        }
    }

    func joinWithSharedSecret(origin: String, vaultID: String?, vaultOwner: String?, passphrase: String) async {
        await run(.enrolling) {
            try await $0.joinWithSharedSecret(
                origin: origin,
                vaultID: vaultID,
                vaultOwner: vaultOwner,
                passphrase: passphrase,
                deviceName: UIDevice.current.name
            )
        }
    }

    /// Pending-secret availability is intentionally all the UI learns; the secret never enters UI state.
    func hasPendingVaultSecret(origin: String) async -> Bool {
        (try? await session.hasPendingVaultSecret(origin: origin)) ?? false
    }

    func signIn(origin: String, username: String, password: String) async -> Bool {
        activity = .enrolling
        defer { activity = .idle }
        do {
            try await session.signIn(origin: origin, username: username, password: password)
            lastError = nil
            return true
        } catch {
            lastError = (error as? ClientError)?.userMessage ?? "Could not sign in to this server."
            return false
        }
    }

    func beginVaultRequest(inviteLink: String, displayName: String, expectedOrigin: String?) async -> VaultRequestProgress? {
        activity = .enrolling
        defer { activity = .idle }
        do {
            let progress = try await session.beginVaultRequest(inviteLink: inviteLink, displayName: displayName, expectedOrigin: expectedOrigin, deviceName: UIDevice.current.name)
            lastError = nil
            return progress
        } catch {
            lastError = (error as? ClientError)?.userMessage ?? "Could not send the vault request."
            return nil
        }
    }

    func pendingVaultRequest(origin: String) async -> VaultRequestProgress? {
        do { return try await session.pendingVaultRequest(origin: origin) }
        catch { lastError = (error as? ClientError)?.userMessage; return nil }
    }

    func vaultRequestStatus(origin: String) async -> VaultRequestProgress? {
        do { return try await session.vaultRequestStatus(origin: origin) }
        catch is CancellationError { return nil }
        catch ClientError.canceled { return nil }
        catch { lastError = (error as? ClientError)?.userMessage ?? "Could not check the vault request."; return nil }
    }

    func createVault(origin: String, username: String, adminPassword: String, passphrase: String) async {
        await run(.enrolling) {
            try await $0.createVault(origin: origin, username: username, adminPassword: adminPassword, passphrase: passphrase)
        }
    }

    func cancelVaultRequest(origin: String) async -> Bool {
        activity = .enrolling
        defer { activity = .idle }
        do {
            try await session.cancelVaultRequest(origin: origin)
            lastError = nil
            return true
        } catch {
            lastError = (error as? ClientError)?.userMessage ?? "Could not cancel the vault request."
            return false
        }
    }

    func vaultRequestRecoveryRequired() {
        lastError = "This vault request completed, but its local recovery material is unavailable. Ask the server admin for a new invite."
    }

    func vaultRequestRecoveryRetained() {
        lastError = "Your prepared vault request is kept securely on this device. Return with the shared secret you saved to finish creating the vault."
    }

    func beginPhoneEnrollment(qr: String) async -> PhoneEnrollmentStatus? {
        lastError = nil
        activity = .enrolling
        defer { activity = .idle }
        do { return try await session.beginPhoneEnrollment(qrPayload: qr, deviceName: UIDevice.current.name) }
        catch { lastError = (error as? ClientError)?.userMessage ?? "Could not scan this enrollment code."; return nil }
    }

    func isVaultInviteLink(_ value: String) async -> Bool {
        (try? await session.vaultInviteOrigin(link: value)) != nil
    }

    func phoneEnrollmentStatus() async -> PhoneEnrollmentStatus? {
        do { return try await session.phoneEnrollmentStatus() }
        catch { lastError = (error as? ClientError)?.userMessage ?? "Pairing expired or was denied."; return nil }
    }

    func confirmPhoneEnrollment(sharedSecret: String?, requiresSharedSecret: Bool) async -> PhoneEnrollmentAttemptCoordinator.ConfirmationOutcome {
        lastError = nil
        activity = .enrolling
        defer { activity = .idle }
        do {
            setStatus(try await session.confirmPhoneEnrollment(sharedSecret: sharedSecret))
            lastError = nil
            await reconcileWakeRegistration()
            return .succeeded
        } catch is CancellationError {
            return .canceled
        } catch ClientError.canceled {
            return .canceled
        } catch {
            let failure = error as? ClientError
            lastError = failure?.userMessage ?? "Unexpected error."
            let retainedRequest = await session.phoneEnrollmentCanRetryConfirmation()
            if requiresSharedSecret, !retainedRequest,
               case .some(.server(status: 401, code: "invitation_proof_mismatch")) = failure { return .phraseReentry }
            if retainedRequest, case .some(.network) = failure { return .retryableFailure }
            if retainedRequest, case let .some(.server(status, _)) = failure, status >= 500 { return .retryableFailure }
            return .terminalFailure
        }
    }

    func cancelPhoneEnrollment() {
        lastError = nil
        Task { await session.cancelPhoneEnrollment() }
    }

    func ownerPhoneApprovalHost() async -> OwnerPhoneApprovalHost? {
        do {
            return try await session.ownerPhoneApprovalHost(deviceName: UIDevice.current.name)
        } catch {
            lastError = (error as? ClientError)?.userMessage ?? "Could not prepare phone approval."
            return nil
        }
    }

    func ownerComputerApprovalHost() async -> OwnerComputerApprovalHost? {
        do {
            return try await session.ownerComputerApprovalHost(deviceName: UIDevice.current.name)
        } catch {
            lastError = (error as? ClientError)?.userMessage ?? "Could not prepare computer approval."
            return nil
        }
    }

    func ownerPromotionHost() async -> OwnerPromotionHost? {
        guard let identity = status.identity else { return nil }
        let hosted = identity.origin == "https://peppy.pro"
        let session = self.session
        return OwnerPromotionHost(
            hosted: hosted,
            accountSessionProvider: { try? await HostedAccountClient().enrollmentSessionBearer() },
            prepareRequest: { try await session.prepareOwnerPromotion(passphrase: $0) },
            saveVerifiedSecret: { phrase, identity, epoch in
                try await session.saveVerifiedPromotionSecret(phrase, for: identity, keyEpoch: epoch)
            },
            sendRequest: { prepared, accountSession in
                try await session.postOwnerPromotion(prepared: prepared, accountSession: accountSession)
            },
            completePromotion: { [weak self] body, identity, epoch in
                let result = try await session.completeOwnerPromotion(rawBody: body, expectedIdentity: identity, expectedKeyEpoch: epoch)
                await self?.applyPromotedOwnerStatus(result.status)
                return result.alreadyOwner
            }
        )
    }

    func refreshOwnerPromotionCapability() async {
        if let updated = try? await session.refreshOwnerPromotionCapability() {
            setStatus(updated)
        }
    }

    func reauthorizeHostedAccountForEnrollment() async -> Bool {
        guard status.identity?.origin == "https://peppy.pro", GoogleHostedSignIn.isAvailable(),
              let window = UIApplication.shared.connectedScenes
                .compactMap({ $0 as? UIWindowScene })
                .flatMap({ $0.windows })
                .first(where: { $0.isKeyWindow }),
              var presenter = window.rootViewController else { return false }
        while let presented = presenter.presentedViewController { presenter = presented }
        do {
            let client = try HostedAccountClient()
            _ = try await GoogleHostedSignIn().signIn(client: client, presenting: presenter)
            return true
        } catch {
            return false
        }
    }

    private func applyPromotedOwnerStatus(_ updated: SessionStatus) async {
        setStatus(updated)
        await refreshDevices()
    }

    enum OwnerVaultSecretRevealOutcome {
        case revealed(String)
        case cancelled
        case unavailable
        case failed
    }

    func revealOwnerVaultSecret() async -> OwnerVaultSecretRevealOutcome {
        #if canImport(LocalAuthentication)
        let context = LAContext()
        do {
            guard context.canEvaluatePolicy(.deviceOwnerAuthentication, error: nil) else {
                return .unavailable
            }
            try await context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: String(localized: "peppy.owner_phone_secret_reveal_cta", table: "Peppy"))
            return .revealed(try await session.ownerVaultSecret())
        } catch {
            if let error = error as? LAError,
               [.userCancel, .appCancel, .systemCancel].contains(error.code) {
                return .cancelled
            }
            return .failed
        }
        #else
        return .unavailable
        #endif
    }
}
