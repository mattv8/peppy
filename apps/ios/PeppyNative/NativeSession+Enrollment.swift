import Foundation
import CryptoKit
#if canImport(PeppyBindings)
import PeppyBindings
#endif

/// What the UI may show. Opening the encrypted database does not imply the vault keys are unlocked.

extension NativeSession {
    public func prepareOwnerPromotion(passphrase: String) throws -> OwnerPromotionPrepared {
        guard let client, let record else { throw ClientError.notEnrolled }
        let request = try prepareOwnerPromotionRequest(
            origin: record.identity.origin, vaultId: record.identity.vaultId, deviceId: record.identity.deviceId,
            profileJson: record.profileJson, headerJson: record.headerJson,
            deviceToken: store.token(record.identity), vaultKeyPhrase: passphrase, nativeClient: client
        )
        let cache = try client.exportNativeKeyCacheForNativeStorage(epoch: record.keyEpoch)
        try store.saveKeyCache(cache, epoch: record.keyEpoch, for: record.identity)
        return OwnerPromotionPrepared(identity: record.identity, keyEpoch: record.keyEpoch, requestJson: request)
    }

    public func saveVerifiedPromotionSecret(_ passphrase: String, for identity: EnrollmentIdentity, keyEpoch: UInt32) throws {
        guard record?.identity == identity, record?.keyEpoch == keyEpoch else { throw ClientError.identityMismatch }
        try HostedProvisioningStorage.withLock {
            let secrets = VaultSecretStore(secure: store.secure)
            _ = try secrets.saveVerifiedBindingIfMissing(passphrase, for: identity)
            guard let stored = try store.secure.read(identity.account("vault-secret-v2")), !stored.isEmpty else {
                throw ClientError.missingSecret("vault shared secret")
            }
        }
    }

    public func postOwnerPromotion(prepared: OwnerPromotionPrepared, accountSession: String?) async throws -> OwnerPromotionHTTPResponse {
        guard record?.identity == prepared.identity, record?.keyEpoch == prepared.keyEpoch else { throw ClientError.identityMismatch }
        let server = try authenticatedServer(prepared.identity)
        var meter = RequestMeter(limit: 1)
        let response = try await server.postOwnerPromotion(json: Data(prepared.requestJson.utf8), accountSession: accountSession, meter: &meter)
        return OwnerPromotionHTTPResponse(status: response.status, body: response.body)
    }

    public func completeOwnerPromotion(rawBody: String, expectedIdentity: EnrollmentIdentity, expectedKeyEpoch: UInt32) throws -> (alreadyOwner: Bool, status: SessionStatus) {
        guard var updated = record, updated.identity == expectedIdentity, updated.keyEpoch == expectedKeyEpoch else { throw ClientError.identityMismatch }
        let verified = try verifyOwnerPromotionResponse(responseJson: rawBody, vaultId: expectedIdentity.vaultId, deviceId: expectedIdentity.deviceId)
        updated.role = "owner"
        try store.saveRecord(updated)
        record = updated
        status.role = "owner"
        return (verified.alreadyOwner, status)
    }

    public func refreshOwnerPromotionCapability() async throws -> SessionStatus {
        guard let current = record else { throw ClientError.notEnrolled }
        let verified = try await EnrollmentVerifier(transport: transport).verify(
            origin: try ServerOrigin(canonical: current.identity.origin, allowLoopbackHTTP: allowLoopbackHTTP),
            token: try store.token(current.identity), identity: current.identity
        )
        guard var updated = record, updated.identity == current.identity, updated.keyEpoch == current.keyEpoch,
              verified.keyEpoch == current.keyEpoch else { throw ClientError.identityMismatch }
        updated.ownerPromotionSupported = verified.ownerPromotionSupported
        if updated.role != "owner" { updated.role = verified.role }
        try store.saveRecord(updated)
        record = updated
        status.ownerPromotionSupported = updated.ownerPromotionSupported
        status.role = updated.role
        return status
    }

    // MARK: Enrollment

    /// Reads a credential file (bounded), verifies it against its server and persists it.
    public func importCredential(file: URL) async throws -> SessionStatus {
        let data: Data
        do {
            let handle = try FileHandle(forReadingFrom: file)
            defer { try? handle.close() }
            data = try handle.read(upToCount: DeviceCredential.maxFileBytes + 1) ?? Data()
        } catch {
            throw ClientError.invalidCredential("unreadable file")
        }
        return try await importCredential(data)
    }

    /// Imports a credential for a new enrollment, or replaces the token of the active one
    /// (same origin, vault and device). A different active enrollment must be disconnected first.
    public func importCredential(_ data: Data) async throws -> SessionStatus {
        let credential = try DeviceCredential.parse(data, allowLoopbackHTTP: allowLoopbackHTTP)
        return try await changeEnrollment {
            try self.requireAdoptable(credential.identity)
            var verified = try await EnrollmentVerifier(transport: self.transport)
                .verify(origin: credential.origin, token: credential.token, identity: credential.identity)
            // Re-checked after the await: another change may have completed meanwhile.
            try Task.checkCancellation()
            try self.requireAdoptable(credential.identity)
            // A profile below the anchor floor is stale: refuse it before anything is persisted.
            if let anchor = credential.anchor, verified.keyEpoch < anchor.epochFloor {
                throw ClientError.core(.InvalidProfile)
            }
            verified.epochFloor = credential.anchor?.epochFloor
            verified.profileFingerprint = credential.anchor?.profileFingerprint
            do {
                try self.store.activate(verified, token: credential.token)
                return try self.adopt(verified)
            } catch {
                // Activation may fail after replacing the durable record of an open identity.
                self.close()
                throw error
            }
        }
    }

    /// Re-reads the active enrollment's profile, epoch and role from the server with the stored token.
    public func refreshEnrollment() async throws -> SessionStatus {
        return try await changeEnrollment {
            guard let identity = try self.store.activeIdentity() else { throw ClientError.notEnrolled }
            let verified: EnrollmentRecord
            do {
                verified = try await EnrollmentVerifier(transport: self.transport).verify(
                    origin: try ServerOrigin(canonical: identity.origin, allowLoopbackHTTP: self.allowLoopbackHTTP),
                    token: try self.store.token(identity),
                    identity: identity
                )
            } catch {
                // A rejected credential ends the diagnostics grant even when the active pointer cannot be checked or cleared.
                if ClientError.wrap(error) == .unauthorized, (try? self.store.activeIdentity()).map({ $0 == identity }) ?? true {
                    await self.diagnosticsController?.wipeOnLifecycleEnd()
                }
                throw error
            }
            guard try self.store.activeIdentity() == identity else { throw ClientError.identityMismatch }
            try self.store.saveRecord(verified)
            return try self.adopt(verified)
        }
    }

    /// Claims an unowned community instance using Rust-generated request and
    /// identity objects. The credential is stored only after the verified root
    /// package has activated the native core.
    public func claimInstance(origin: String, setupToken: String, username: String, adminPassword: String, passphrase: String, deviceName: String) async throws -> SessionStatus {
        try await changeEnrollment {
            let serverOrigin = try ServerOrigin(canonical: origin, allowLoopbackHTTP: self.allowLoopbackHTTP)
            let producer = try NativeEnrollmentRequestProducer(origin: serverOrigin.serialized, deviceName: deviceName)
            let secrets = VaultSecretStore(secure: self.store.secure)
            // A stored pending secret wins, so a retry after a rejected claim never switches to a new secret.
            let secret = try secrets.candidatePendingSecret(origin: serverOrigin.serialized, entered: passphrase)
            try secrets.savePending(secret, origin: serverOrigin.serialized)
            let request = try producer.createOwnerRequest(setupToken: setupToken, username: username, adminPassword: adminPassword, passphrase: secret)
            let response = try await EnrollmentHost(origin: serverOrigin, transport: self.transport, accountSession: try await self.hostedSession(for: serverOrigin), attachmentRetention: self.attachmentRetentionHTTP).submitOwnerClaim(request)
            let enrollment = try producer.finishOwnerAdmission(response, passphrase: secret)
            return try self.activateVerifiedPhraseEnrollment(enrollment, phrase: secret)
        }
    }

    /// Discovers self-hosted first-claim policy before accepting policy-dependent credentials.
    public func discoverSelfHostedInstance(origin: String) async throws -> SelfHostedInstanceDiscovery {
        let serverOrigin = try ServerOrigin(canonical: origin, allowLoopbackHTTP: allowLoopbackHTTP)
        let response = try await EnrollmentHost(origin: serverOrigin, transport: transport, attachmentRetention: attachmentRetentionHTTP).discoverInstance()
        guard let instance = try? JSONDecoder().decode(InstanceDiscoveryResponse.self, from: Data(response.utf8)),
              instance.mode == "community" else {
            throw ClientError.invalidResponse("instance discovery")
        }
        return SelfHostedInstanceDiscovery(
            origin: serverOrigin.serialized,
            setupCodeRequired: instance.setupRequired != false,
            claimed: instance.claimed
        )
    }

    /// Completes direct manual shared-secret admission. The server never
    /// receives the secret: the generated client creates the proof locally.
    public func joinWithSharedSecret(origin: String, vaultID: String?, vaultOwner: String?, passphrase: String, deviceName: String) async throws -> SessionStatus {
        try await changeEnrollment {
            let serverOrigin = try ServerOrigin(canonical: origin, allowLoopbackHTTP: self.allowLoopbackHTTP)
            let producer = try NativeEnrollmentRequestProducer(origin: serverOrigin.serialized, deviceName: deviceName)
            let session = self.instanceSession?.origin == serverOrigin.serialized ? self.instanceSession?.token : nil
            let host = EnrollmentHost(origin: serverOrigin, transport: self.transport, accountSession: try await self.hostedSession(for: serverOrigin), instanceSession: session, attachmentRetention: self.attachmentRetentionHTTP)
            let secret = try VaultSecretStore(secure: self.store.secure).sharedSecretForJoin(origin: serverOrigin.serialized, entered: passphrase)
            let request = try producer.manualChallengeRequest(vaultID: vaultID, vaultOwner: vaultOwner)
            let challenge = try await host.requestManualChallenge(request)
            guard let id = (try JSONSerialization.jsonObject(with: Data(challenge.utf8)) as? [String: Any])?["enrollment_id"] as? String else {
                throw ClientError.invalidResponse("manual challenge")
            }
            let complete = try producer.completeManualChallengeRequest(challenge: challenge, passphrase: secret)
            let response = try await host.completeManualChallenge(id: id, request: complete)
            let enrollment = try producer.finishManualAdmission(response, passphrase: secret)
            return try self.activateVerifiedPhraseEnrollment(enrollment, phrase: secret)
        }
    }

    /// A Keychain read failure is propagated so callers can fail closed rather than enabling an empty submission.
    public func hasPendingVaultSecret(origin: String) throws -> Bool {
        let serverOrigin = try ServerOrigin(canonical: origin, allowLoopbackHTTP: allowLoopbackHTTP)
        return try VaultSecretStore(secure: store.secure).pendingSecret(origin: serverOrigin.serialized) != nil
    }

    /// Password login is scoped to one instance vault. It is kept in memory only and does not create a browser cookie.
    public func signIn(origin: String, username: String, password: String) async throws {
        let serverOrigin = try ServerOrigin(canonical: origin, allowLoopbackHTTP: allowLoopbackHTTP)
        let host = EnrollmentHost(origin: serverOrigin, transport: transport, attachmentRetention: attachmentRetentionHTTP)
        let response = try await host.signIn(username: username, password: password)
        guard let session = try JSONSerialization.jsonObject(with: Data(response.utf8)) as? [String: Any],
              let token = session["session_token"] as? String, !token.isEmpty else {
            throw ClientError.invalidResponse("instance login")
        }
        let accountHost = EnrollmentHost(origin: serverOrigin, transport: transport, instanceSession: token, attachmentRetention: attachmentRetentionHTTP)
        let account = try await accountHost.instanceAccount()
        guard let value = try JSONSerialization.jsonObject(with: Data(account.utf8)) as? [String: Any],
              let vaultID = value["vault_id"] as? String else { throw ClientError.invalidResponse("instance account") }
        instanceSession = (origin: serverOrigin.serialized, token: token, vaultID: vaultID)
    }

    /// Starts an invite request only after its opaque Rust checkpoint has been protected locally.
    public func beginVaultRequest(inviteLink: String, displayName: String, expectedOrigin: String?, deviceName: String) async throws -> VaultRequestProgress {
        let invite = try parseVaultInviteLink(link: inviteLink)
        let origin = try ServerOrigin(canonical: invite.origin, allowLoopbackHTTP: allowLoopbackHTTP)
        if let expectedOrigin, !expectedOrigin.isEmpty,
           try ServerOrigin(canonical: expectedOrigin, allowLoopbackHTTP: allowLoopbackHTTP).serialized != origin.serialized {
            throw ClientError.originMismatch
        }
        let producer = try restoredVaultRequestProducer(for: origin.serialized)
            ?? NativeEnrollmentRequestProducer(origin: origin.serialized, deviceName: deviceName)
        let request = try producer.beginVaultRequest(origin: origin.serialized, inviteToken: invite.inviteToken, displayName: displayName)
        try saveVaultRequestCheckpoint(producer, origin: origin.serialized)
        let host = EnrollmentHost(origin: origin, transport: transport, accountSession: try await hostedSession(for: origin), attachmentRetention: attachmentRetentionHTTP)
        do {
            let response = try await host.submitVaultRequest(request)
            try producer.acceptVaultRequestCreated(response)
            try saveVaultRequestCheckpoint(producer, origin: origin.serialized)
            return try vaultProgress(producer: producer, state: "pending")
        } catch {
            if isDefinitiveInviteSubmissionFailure(error) { try clearVaultRequest(origin: origin.serialized, producer: producer) }
            throw error
        }
    }

    public func vaultInviteOrigin(link: String) throws -> String {
        try ServerOrigin(canonical: parseVaultInviteLink(link: link).origin, allowLoopbackHTTP: allowLoopbackHTTP).serialized
    }

    public func pendingVaultRequest(origin: String) throws -> VaultRequestProgress? {
        let producer = try restoredVaultRequestProducer(for: origin)
        guard let producer, try producer.pendingVaultRequest() != nil else { return nil }
        return try vaultProgress(producer: producer, state: try producer.hasPreparedOwnerMaterial() ? "approved" : "pending")
    }

    /// Performs one foreground long-poll. The transport request timeout is 20 seconds while the server wait is 15.
    public func vaultRequestStatus(origin: String, knownState: String? = "pending") async throws -> VaultRequestProgress {
        let serverOrigin = try ServerOrigin(canonical: origin, allowLoopbackHTTP: allowLoopbackHTTP)
        guard let producer = try restoredVaultRequestProducer(for: serverOrigin.serialized),
              let pending = try producer.pendingVaultRequest() else { throw ClientError.notEnrolled }
        let host = EnrollmentHost(origin: serverOrigin, transport: transport, accountSession: try await hostedSession(for: serverOrigin), attachmentRetention: attachmentRetentionHTTP)
        if try !producer.vaultRequestAccepted() {
            let request = try producer.beginVaultRequest(origin: serverOrigin.serialized, inviteToken: "", displayName: "")
            try saveVaultRequestCheckpoint(producer, origin: serverOrigin.serialized)
            do {
                try producer.acceptVaultRequestCreated(await host.submitVaultRequest(request))
                try saveVaultRequestCheckpoint(producer, origin: serverOrigin.serialized)
            } catch {
                if isDefinitiveInviteSubmissionFailure(error) { try clearVaultRequest(origin: serverOrigin.serialized, producer: producer) }
                throw error
            }
        }
        let response: String
        do {
            response = try await host.vaultRequestStatus(id: pending.requestId, secret: try producer.vaultRequestHeader(), knownState: knownState)
        } catch {
            if case .server(404, "request_not_found") = ClientError.wrap(error) {
                try clearVaultRequest(origin: serverOrigin.serialized, producer: producer)
                return VaultRequestProgress(origin: pending.origin, requestID: pending.requestId, displayName: pending.displayName, state: "expired", accepted: false, hasPreparedOwnerMaterial: false)
            }
            throw error
        }
        let state = try producer.parseVaultRequestStatus(response)
        if state == "denied" || state == "expired" {
            let progress = try vaultProgress(producer: producer, state: state)
            try clearVaultRequest(origin: serverOrigin.serialized, producer: producer)
            return progress
        } else {
            try saveVaultRequestCheckpoint(producer, origin: serverOrigin.serialized)
        }
        return try vaultProgress(producer: producer, state: state)
    }

    /// The caller supplies the explicitly saved generated secret. Rust retains prepared material in the checkpoint,
    /// so retrying after a dropped response never silently creates a replacement secret.
    public func createVault(origin: String, username: String, adminPassword: String, passphrase: String) async throws -> SessionStatus {
        try await changeEnrollment {
            let serverOrigin = try ServerOrigin(canonical: origin, allowLoopbackHTTP: self.allowLoopbackHTTP)
            guard let producer = try self.restoredVaultRequestProducer(for: serverOrigin.serialized) else { throw ClientError.notEnrolled }
            let secrets = VaultSecretStore(secure: self.store.secure)
            let vaultSecret = try secrets.candidatePendingSecret(origin: serverOrigin.serialized, entered: passphrase)
            // The prepared owner material verifies the secret inside createVaultRequest, before any write or request.
            let request = try producer.createVaultRequest(username: username, adminPassword: adminPassword, passphrase: vaultSecret)
            try secrets.savePending(vaultSecret, origin: serverOrigin.serialized)
            try self.saveVaultRequestCheckpoint(producer, origin: serverOrigin.serialized)
            let host = EnrollmentHost(origin: serverOrigin, transport: self.transport, accountSession: try await self.hostedSession(for: serverOrigin), attachmentRetention: self.attachmentRetentionHTTP)
            let response = try await host.createVault(request)
            let enrollment = try producer.finishOwnerAdmission(response, passphrase: vaultSecret)
            let status = try self.activateVerifiedPhraseEnrollment(enrollment, phrase: vaultSecret)
            try self.clearVaultRequest(origin: serverOrigin.serialized, producer: producer)
            return status
        }
    }

    public func cancelVaultRequest(origin: String) throws {
        guard let producer = try restoredVaultRequestProducer(for: origin) else { return }
        guard try !producer.hasPreparedOwnerMaterial() else { return }
        try clearVaultRequest(origin: origin, producer: producer)
    }

    private func restoredVaultRequestProducer(for origin: String) throws -> NativeEnrollmentRequestProducer? {
        if vaultRequestOrigin == origin, let vaultRequestProducer { return vaultRequestProducer }
        guard let checkpoint = try store.secure.read(vaultRequestAccount(origin)) else { return nil }
        let producer = try NativeEnrollmentRequestProducer(checkpoint: checkpoint)
        guard let pending = try producer.pendingVaultRequest(), pending.origin == origin else {
            throw ClientError.invalidResponse("vault request checkpoint")
        }
        vaultRequestProducer = producer
        vaultRequestOrigin = origin
        return producer
    }

    private func saveVaultRequestCheckpoint(_ producer: NativeEnrollmentRequestProducer, origin: String) throws {
        try store.secure.upsert(vaultRequestAccount(origin), producer.checkpoint())
        vaultRequestProducer = producer
        vaultRequestOrigin = origin
    }

    private func clearVaultRequest(origin: String, producer: NativeEnrollmentRequestProducer) throws {
        try producer.clearVaultRequest()
        try store.secure.delete(vaultRequestAccount(origin))
        vaultRequestProducer = nil
        vaultRequestOrigin = nil
    }

    private func vaultProgress(producer: NativeEnrollmentRequestProducer, state: String) throws -> VaultRequestProgress {
        guard let pending = try producer.pendingVaultRequest() else { throw ClientError.notEnrolled }
        return VaultRequestProgress(
            origin: pending.origin,
            requestID: pending.requestId,
            displayName: pending.displayName,
            state: state,
            accepted: try producer.vaultRequestAccepted(),
            hasPreparedOwnerMaterial: try producer.hasPreparedOwnerMaterial(),
            hasStoredVaultSecret: try VaultSecretStore(secure: store.secure).pendingSecret(origin: pending.origin) != nil
        )
    }

    private func isDefinitiveInviteSubmissionFailure(_ error: Error) -> Bool {
        guard case let ClientError.server(status, _) = ClientError.wrap(error) else { return false }
        return (400..<500).contains(status) && status != 408 && status != 429
    }

    private func vaultRequestAccount(_ origin: String) -> String {
        let digest = SHA256.hash(data: Data(origin.utf8)).map { String(format: "%02x", $0) }.joined()
        return "vault-request:v1:\(digest)"
    }

    public func beginPhoneEnrollment(qrPayload: String, deviceName: String) async throws -> PhoneEnrollmentStatus {
        clearPhoneEnrollment()
        guard let payload = try? JSONSerialization.jsonObject(with: Data(qrPayload.utf8)) as? [String: Any],
              Set(payload.keys) == ["version", "purpose", "origin", "invitation_token", "transfer_public_key"],
              payload["version"] as? Int == 1, payload["purpose"] as? String == "connect_phone",
              let rawOrigin = payload["origin"] as? String else {
            throw ClientError.invalidCredential("phone enrollment QR")
        }
        let origin = try ServerOrigin(canonical: rawOrigin, allowLoopbackHTTP: allowLoopbackHTTP)
        let producer = try NativeEnrollmentRequestProducer(origin: origin.serialized, deviceName: deviceName)
        phoneProducer = producer
        do {
            let host = EnrollmentHost(origin: origin, transport: transport, accountSession: try await hostedSession(for: origin), attachmentRetention: attachmentRetentionHTTP)
            try Task.checkCancellation()
            guard phoneProducer === producer else { throw ClientError.canceled }
            let request = try producer.claimPhoneInvitationRequest(qr: qrPayload)
            let claim = try await host.claimPhoneInvitation(request)
            try Task.checkCancellation()
            guard phoneProducer === producer else { throw ClientError.canceled }
            try producer.consumePhoneClaim(claim)
            let context = try phoneContext(from: claim, expectedOrigin: origin.serialized, host: host)
            phoneClaimContext = context
            return try await phoneEnrollmentStatus()
        } catch {
            producer.cancelPhoneFlow()
            clearPhoneEnrollment(cancelProducer: false, matching: producer)
            throw error
        }
    }

    public func phoneEnrollmentStatus() async throws -> PhoneEnrollmentStatus {
        guard let producer = phoneProducer, let context = phoneClaimContext else {
            throw ClientError.notEnrolled
        }
        let descriptor = try validatedPhoneStatusDescriptor(producer: producer, context: context)
        let status = try await context.host.executePhoneStatusDescriptor(descriptor)
        try Task.checkCancellation()
        guard phoneProducer === producer,
              phoneClaimContext?.invitationID == context.invitationID else {
            throw ClientError.canceled
        }
        let state: String
        do {
            guard let object = try JSONSerialization.jsonObject(with: Data(status.utf8)) as? [String: Any],
                  let parsedState = object["state"] as? String else {
                throw ClientError.invalidResponse("phone invitation")
            }
            state = parsedState
        } catch {
            clearPhoneEnrollment(matching: producer)
            throw error
        }
        if ["expired", "denied", "consumed"].contains(state) {
            clearPhoneEnrollment()
            throw ClientError.server(status: 410, code: state)
        }
        let code: String
        do {
            code = try producer.phoneSAS(status: status)
        } catch {
            clearPhoneEnrollment(matching: producer)
            throw error
        }
        return PhoneEnrollmentStatus(
            verificationCode: code,
            awaitingOwner: state != "approved",
            requiresSharedSecret: context.method == .sharedSecret
        )
    }

    public func confirmPhoneEnrollment(sharedSecret: String?) async throws -> SessionStatus {
        try await changeEnrollment {
            guard let producer = self.phoneProducer,
                  let context = self.phoneClaimContext else {
                throw ClientError.notEnrolled
            }
            let request: String
            if let pending = self.phoneConfirmationRequest {
                request = pending
            } else {
                let descriptor = try self.validatedPhoneStatusDescriptor(producer: producer, context: context)
                let status = try await context.host.executePhoneStatusDescriptor(descriptor)
                try Task.checkCancellation()
                guard self.phoneProducer === producer,
                      self.phoneClaimContext?.invitationID == context.invitationID else {
                    throw ClientError.canceled
                }
                do {
                    request = try producer.confirmPhoneInvitationRequest(status: status, sharedSecret: sharedSecret)
                    self.phoneConfirmationRequest = request
                    if context.method == .sharedSecret, let sharedSecret, !sharedSecret.isEmpty {
                        self.phoneSharedSecret = sharedSecret
                    }
                } catch {
                    self.clearPhoneEnrollment(matching: producer)
                    throw error
                }
            }
            let response: String
            do {
                response = try await context.host.confirmPhoneInvitation(id: context.invitationID, request: request)
            } catch {
                if context.method == .sharedSecret,
                   case .some(.server(status: 401, code: "invitation_proof_mismatch")) = error as? ClientError,
                   self.phoneProducer === producer,
                   self.phoneClaimContext?.invitationID == context.invitationID,
                   self.phoneConfirmationRequest == request {
                    self.phoneConfirmationRequest = nil
                    self.phoneSharedSecret = nil
                }
                throw error
            }
            defer { self.clearPhoneEnrollment(cancelProducer: false, matching: producer) }
            try Task.checkCancellation()
            guard self.phoneProducer === producer,
                  self.phoneClaimContext?.invitationID == context.invitationID else {
                throw ClientError.canceled
            }
            let enrollment = try producer.finishedPhoneAdmission(response)
            switch context.method {
            case .transfer:
                return try self.activateVerifiedEnrollment(enrollment)
            case .sharedSecret:
                guard let phrase = self.phoneSharedSecret, !phrase.isEmpty else {
                    throw ClientError.missingSecret("vault shared secret")
                }
                return try self.activateVerifiedPhraseEnrollment(enrollment, phrase: phrase)
            }
        }
    }

    public func cancelPhoneEnrollment() {
        clearPhoneEnrollment()
    }

    public func ownerPhoneApprovalHost(deviceName: String) async throws -> OwnerPhoneApprovalHost {
        guard let record, record.role == "owner", status.keysUnlocked else { throw ClientError.notEnrolled }
        let origin = try ServerOrigin(canonical: record.identity.origin, allowLoopbackHTTP: allowLoopbackHTTP)
        let client = try newNativeExistingOwnerEnrollmentClient(
            origin: origin.serialized,
            kind: .ios,
            deviceName: deviceName,
            profileJson: record.profileJson,
            headerJson: record.headerJson
        )
        let accountSession = try await hostedSession(for: origin)
        let host = EnrollmentHost(origin: origin, transport: transport, accountSession: accountSession, attachmentRetention: attachmentRetentionHTTP)
        return OwnerPhoneApprovalHost(
            producer: NativeOwnerPhoneProducer(client: client),
            transport: EnrollmentOwnerPhoneTransport(host: host),
            secrets: VaultSecretStore(secure: store.secure),
            identity: record.identity,
            credential: try store.token(record.identity),
            isHosted: origin.serialized == "https://peppy.pro",
            accountSession: accountSession,
            recreateProducer: {
                NativeOwnerPhoneProducer(client: try newNativeExistingOwnerEnrollmentClient(
                    origin: origin.serialized,
                    kind: .ios,
                    deviceName: deviceName,
                    profileJson: record.profileJson,
                    headerJson: record.headerJson
                ))
            },
            shouldRotate: { stage, seconds, active, requested in
                let nativeStage: NativeOwnerPhoneStage
                switch stage {
                case .waiting: nativeStage = .waiting
                case .verify: nativeStage = .verify
                case .approved: nativeStage = .approved
                case .connected: nativeStage = .connected
                case .expired: nativeStage = .expired
                case .denied: nativeStage = .denied
                }
                return ownerPhoneShouldRotate(
                    stage: nativeStage,
                    expiresInSeconds: UInt32(clamping: seconds),
                    active: active == .transfer ? .transfer : .sharedSecret,
                    requested: requested == .transfer ? .transfer : .sharedSecret
                )
            }
        )
    }

    public func ownerComputerApprovalHost(deviceName: String) async throws -> OwnerComputerApprovalHost {
        guard let record, record.role == "owner", status.keysUnlocked, let nativeClient = client else {
            throw ClientError.notEnrolled
        }
        let origin = try ServerOrigin(canonical: record.identity.origin, allowLoopbackHTTP: allowLoopbackHTTP)
        let enrollmentClient = try newNativeExistingOwnerEnrollmentClient(
            origin: origin.serialized,
            kind: .ios,
            deviceName: deviceName,
            profileJson: record.profileJson,
            headerJson: record.headerJson
        )
        // The binding's generated existing-owner ID is not an enrolled credential. Always bind the
        // owner proof to the protected active device identity before scanning any QR.
        try enrollmentClient.configureOwnerComputerDevice(deviceId: record.identity.deviceId)
        let accountSession = try await hostedSession(for: origin)
        let host = EnrollmentHost(origin: origin, transport: transport, accountSession: accountSession, attachmentRetention: attachmentRetentionHTTP)
        return OwnerComputerApprovalHost(
            producer: NativeOwnerComputerProducer(client: enrollmentClient, nativeClient: nativeClient),
            transport: EnrollmentOwnerComputerTransport(host: host),
            secrets: VaultSecretStore(secure: store.secure),
            identity: record.identity,
            credential: try store.token(record.identity),
            isHosted: origin.serialized == "https://peppy.pro",
            accountSession: accountSession
        )
    }

    public func ownerVaultSecret() throws -> String {
        guard let record else { throw ClientError.notEnrolled }
        let secrets = VaultSecretStore(secure: store.secure)
        if let secret = try secrets.read(record.identity) {
            // A previous repair may have stored the binding before cleanup failed. Retry cleanup,
            // but never make an already verified binding unavailable to reveal.
            _ = try? repairHostedVaultSecret(record: record)
            return secret
        }
        return try repairHostedVaultSecret(record: record)
    }

    private func repairHostedVaultSecret(record: EnrollmentRecord) throws -> String {
        let checkpointAccount = HostedProvisioningStorage.checkpointAccount(origin: record.identity.origin)
        guard let checkpoint = try HostedProvisioningStorage.withLock({ try store.secure.read(checkpointAccount) }) else {
            throw ClientError.missingSecret("vault shared secret")
        }
        let provisioning: NativeHostedProvisioning
        do {
            provisioning = try restoreHostedProvisioningForIdentity(
                checkpointBytes: checkpoint,
                expectedOrigin: record.identity.origin,
                expectedVaultId: record.identity.vaultId,
                expectedDeviceId: record.identity.deviceId
            )
        } catch {
            throw ClientError.wrap(error)
        }
        let scope = HostedProvisioningStorage.pendingScope(
            origin: record.identity.origin,
            accountID: try provisioning.view().accountId
        )
        let secrets = VaultSecretStore(secure: store.secure)
        let snapshot = try HostedProvisioningStorage.withLock { () -> (pending: Data?, binding: Data?) in
            guard try store.secure.read(checkpointAccount) == checkpoint else { throw ClientError.identityMismatch }
            return (
                try secrets.pendingData(origin: scope),
                try store.secure.read(record.identity.account("vault-secret-v2"))
            )
        }
        if let pending = snapshot.pending, let binding = snapshot.binding, pending != binding {
            throw ClientError.identityMismatch
        }
        let candidateData = snapshot.binding ?? snapshot.pending
        guard let candidateData, !candidateData.isEmpty,
              let candidate = String(data: candidateData, encoding: .utf8), !candidate.isEmpty else {
            throw ClientError.missingSecret("vault shared secret")
        }
        let verifier: NativeEnrollmentClient
        do {
            verifier = try newNativeExistingOwnerEnrollmentClient(
                origin: record.identity.origin,
                kind: .ios,
                deviceName: "Peppy iOS",
                profileJson: record.profileJson,
                headerJson: record.headerJson
            )
            guard try verifier.ownerPassphraseMatches(passphrase: candidate) else {
                throw ClientError.core(.WrongPassphrase)
            }
        } catch {
            throw ClientError.wrap(error)
        }
        guard self.record?.identity == record.identity else { throw ClientError.identityMismatch }
        try HostedProvisioningStorage.withLock {
            guard try store.secure.read(checkpointAccount) == checkpoint,
                  try secrets.pendingData(origin: scope) == snapshot.pending,
                  try store.secure.read(record.identity.account("vault-secret-v2")) == snapshot.binding else {
                throw ClientError.identityMismatch
            }
            if snapshot.binding == nil {
                guard try secrets.saveVerifiedBindingIfMissing(candidate, for: record.identity) else {
                    throw ClientError.identityMismatch
                }
            }
            guard try secrets.read(record.identity) == candidate else { throw ClientError.identityMismatch }
            if snapshot.pending == candidateData {
                try secrets.deletePending(origin: scope)
                guard try secrets.pendingData(origin: scope) == nil else { throw ClientError.identityMismatch }
            }
            guard try store.secure.read(checkpointAccount) == checkpoint else { throw ClientError.identityMismatch }
            try store.secure.delete(checkpointAccount)
        }
        return candidate
    }

    /// A network confirmation failure may retain Rust's prepared request for one deliberate retry.
    public func phoneEnrollmentCanRetryConfirmation() -> Bool {
        phoneProducer != nil && phoneClaimContext != nil && phoneConfirmationRequest != nil
    }

    private func phoneContext(
        from claim: String,
        expectedOrigin: String,
        host: EnrollmentHost
    ) throws -> PhoneClaimContext {
        guard let object = try JSONSerialization.jsonObject(with: Data(claim.utf8)) as? [String: Any],
              let invitationID = object["invitation_id"] as? String,
              UUID(uuidString: invitationID)?.uuidString.lowercased() == invitationID,
              object["origin"] as? String == expectedOrigin,
              let rawMethod = object["method"] as? String else {
            throw ClientError.invalidResponse("phone invitation claim")
        }
        let method: EnrollmentMethod
        switch rawMethod {
        case "transfer": method = .transfer
        case "shared_secret": method = .sharedSecret
        default: throw ClientError.invalidResponse("phone invitation claim")
        }
        return PhoneClaimContext(origin: expectedOrigin, invitationID: invitationID, method: method, host: host)
    }

    private func validatedPhoneStatusDescriptor(
        producer: NativeEnrollmentRequestProducer,
        context: PhoneClaimContext
    ) throws -> String {
        let descriptor = try producer.phoneStatusRequest()
        guard let object = try JSONSerialization.jsonObject(with: Data(descriptor.utf8)) as? [String: Any],
              object["method"] as? String == "GET",
              object["path"] as? String == "/v1/enrollment/invitations/\(context.invitationID)",
              context.origin == phoneClaimContext?.origin else {
            clearPhoneEnrollment()
            throw ClientError.invalidResponse("phone status descriptor")
        }
        return descriptor
    }

    private func clearPhoneEnrollment(cancelProducer: Bool = true, matching producer: NativeEnrollmentRequestProducer? = nil) {
        guard producer == nil || phoneProducer === producer else { return }
        if cancelProducer { phoneProducer?.cancelPhoneFlow() }
        phoneProducer = nil
        phoneClaimContext = nil
        phoneConfirmationRequest = nil
        phoneSharedSecret = nil
    }

    /// Revokes server access and deactivates the local enrollment. The encrypted database,
    /// keys and unacknowledged outbox remain archived, but the revoked credential cannot
    /// pass enrollment verification again. Rejoining requires pairing as a new device.
    public func disconnect() async throws -> SessionStatus {
        try await changeEnrollment {
            let storedIdentity = try self.store.activeIdentity()
            guard let active = self.record?.identity ?? storedIdentity else {
                self.close(); return self.status
            }
            let server = try self.authenticatedServer(active)
            var meter = RequestMeter(limit: 2)
            do {
                let response = try await server.exchange("POST", "/v1/devices/\(active.deviceId)/revoke", body: Data("{}".utf8), contentType: "application/json", limit: ServerClient.maxSmallBytes, meter: &meter)
                guard (200..<300).contains(response.status) else { throw ClientError.server(status: response.status, code: nil) }
            } catch ClientError.unauthorized {
                // A 401 for this identity is already proof its credential is unusable; archive it.
            }
            guard try self.store.activeIdentity() == active else { throw ClientError.identityMismatch }
            try? self.retireRelayWakeContexts()
            self.close()
            try self.store.deactivate()
            await self.diagnosticsController?.wipeOnDeviceRemoval()
            return self.status
        }
    }

    /// Explicit offline escape hatch. It archives local state without revoking server access.
    /// Re-import can reopen that archive while the credential remains valid on the server.
    public func disconnectLocalOnly() async throws -> SessionStatus {
        try await changeEnrollment {
            let storedIdentity = try self.store.activeIdentity()
            let expected = self.record?.identity ?? storedIdentity
            guard expected == nil || storedIdentity == expected else { throw ClientError.identityMismatch }
            try? self.retireRelayWakeContexts()
            self.close()
            try self.store.deactivate()
            await self.diagnosticsController?.wipeOnDeviceRemoval()
            return self.status
        }
    }

    public func devices() async throws -> [DeviceRosterItem] {
        guard let record else { throw ClientError.notEnrolled }
        var meter = RequestMeter(limit: 2)
        let server = try authenticatedServer(record.identity)
        let response = try await server.exchange("GET", "/v1/devices", limit: ServerClient.maxSmallBytes, meter: &meter)
        let result = (try? JSONSerialization.jsonObject(with: response.body)) as? [String: Any]
        if response.status == 409, result?["code"] as? String == "resync_required" {
            throw ClientError.resyncRequired(reason: result?["reason"] as? String ?? "unknown")
        }
        guard (200..<300).contains(response.status) else {
            throw ClientError.server(status: response.status, code: result?["code"] as? String)
        }
        guard let result else { throw ClientError.invalidResponse("/v1/devices body") }
        return try result.objects("devices").map { item in
            let id = try item.string("device_id")
            guard UUID(uuidString: id) != nil,
                  let epoch = UInt32(exactly: try item.integer("key_epoch")) else { throw ClientError.invalidResponse("device roster") }
            let name = (item["name"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
            let kind = (item["kind"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
            return DeviceRosterItem(id: id, role: try item.string("role"), revoked: item["revoked"] as? Bool ?? false, keyEpoch: epoch, name: name.flatMap { $0.isEmpty ? nil : $0 }, kind: kind.flatMap { $0.isEmpty ? nil : $0 })
        }
    }

    /// Reads Rust's display-only capability projection through this actor. It never creates a
    /// carrier permit or starts a send attempt.
    public func googleMessagesLinkStatuses(
        for devices: [DeviceRosterItem],
        currentDeviceID: String?
    ) -> [String: GoogleMessagesLinkPresentation] {
        guard let client else { return [:] }
        let nowMs = Int64(Date().timeIntervalSince1970 * 1_000)

        var values: [String: GoogleMessagesLinkPresentation] = [:]
        for device in devices where (device.role == "gateway" || device.role == "owner") && !device.revoked && device.id != currentDeviceID {
            let status = try? client.rcsLinkStatus(gatewayDeviceId: device.id, nowMs: nowMs)
            if let presentation = GoogleMessagesLinkPresentation.presentation(
                for: device,
                currentDeviceID: currentDeviceID,
                status: status
            ) {
                values[device.id] = presentation
            }
        }
        return values
    }

    public func revokeDevice(_ deviceId: String) async throws -> SessionStatus {
        guard UUID(uuidString: deviceId) != nil else { throw ClientError.invalidCredential("device id") }
        return try await changeEnrollment {
            guard let record = self.record else { throw ClientError.notEnrolled }
            var meter = RequestMeter(limit: 2)
            let server = try self.authenticatedServer(record.identity)
            do {
                let response = try await server.exchange("POST", "/v1/devices/\(deviceId)/revoke", body: Data("{}".utf8), contentType: "application/json", limit: ServerClient.maxSmallBytes, meter: &meter)
                guard (200..<300).contains(response.status) else { throw ClientError.server(status: response.status, code: nil) }
            } catch ClientError.unauthorized where deviceId == record.identity.deviceId {
                // Only self-revocation can treat an already-invalid credential as terminal.
            }
            if deviceId == record.identity.deviceId {
                guard self.record?.identity == record.identity, try self.store.activeIdentity() == record.identity else { throw ClientError.identityMismatch }
                self.close()
                do {
                    try self.store.deactivate()
                } catch {
                    // The server confirmed the revocation, so diagnostics are wiped even when the local pointer cannot be removed.
                    await self.diagnosticsController?.wipeOnDeviceRemoval()
                    throw error
                }
                await self.diagnosticsController?.wipeOnDeviceRemoval()
            }
            return self.status
        }
    }

    public func deleteVault(vaultId: String) async throws -> SessionStatus {
        try await changeEnrollment {
            guard let record = self.record else {
                try self.retryVaultBindingCleanup()
                return self.status
            }
            var meter = RequestMeter(limit: 2)
            let server = try self.authenticatedServer(record.identity)
            let response = try await server.exchange("DELETE", "/v1/vault", body: try JSONSerialization.data(withJSONObject: ["vault_id": vaultId]), contentType: "application/json", limit: ServerClient.maxSmallBytes, meter: &meter)
            guard (200..<300).contains(response.status) else { throw ClientError.server(status: response.status, code: nil) }
            // The vault is gone, so a normal device revoke cannot be retried. The durable relay
            // retirement queue survives a lost cleanup response and drains after deactivation.
            var cleanupError: ClientError?
            try self.store.markVaultBindingCleanup(record.identity)
            do {
                try self.retireRelayWakeContexts()
            } catch {
                cleanupError = ClientError.wrap(error)
            }
            guard try self.store.activeIdentity() == record.identity else { throw ClientError.identityMismatch }
            do {
                // A successful vault deletion is an explicit, irreversible local teardown. Unlike
                // a revoked credential, this cannot be used to recover or re-enroll the deleted vault.
                try VaultSecretStore(secure: self.store.secure).deleteBinding(for: record.identity)
                try self.clearVaultBindingCleanupIfResolved(record.identity)
            } catch let error as ClientError {
                cleanupError = error
            }
            self.close()
            try self.store.deactivate()
            await self.diagnosticsController?.wipeOnDeviceRemoval()
            if let cleanupError { throw cleanupError }
            return self.status
        }
    }

    private func retryVaultBindingCleanup() throws {
        guard let identity = try store.pendingVaultBindingCleanup() else { throw ClientError.notEnrolled }
        try retireOrphanedRelayWakeContexts(for: identity)
        try VaultSecretStore(secure: store.secure).deleteBinding(for: identity)
        try clearVaultBindingCleanupIfResolved(identity)
    }

    private func retireOrphanedRelayWakeContexts(for identity: EnrollmentIdentity) throws {
        if try store.activeIdentity() == identity { throw ClientError.identityMismatch }
        var contexts = try relayWakeContexts()
        for index in contexts.indices where contexts[index].identity.origin == identity.origin &&
            contexts[index].identity.vaultId == identity.vaultId && contexts[index].identity.deviceId == identity.deviceId {
            contexts[index].retiring = true
        }
        try saveRelayWakeContexts(contexts)
    }

    private func clearVaultBindingCleanupIfResolved(_ identity: EnrollmentIdentity) throws {
        guard try VaultSecretStore(secure: store.secure).read(identity) == nil else { return }
        let contexts = try relayWakeContexts()
        guard !contexts.contains(where: {
            $0.identity.origin == identity.origin && $0.identity.vaultId == identity.vaultId && $0.identity.deviceId == identity.deviceId
        }) else { return }
        guard try store.pendingVaultBindingCleanup() == identity else { return }
        try store.clearVaultBindingCleanup()
    }

    func retryPendingVaultBindingCleanup() {
        guard let identity = try? store.pendingVaultBindingCleanup() else { return }
        do {
            try VaultSecretStore(secure: store.secure).deleteBinding(for: identity)
            try store.clearVaultBindingCleanup()
        } catch {
            // The durable marker retains the explicit confirmed-delete intent for a later retry.
        }
    }

    /// Authenticated server publication deliberately receives only the route ID and wake
    /// credential; provider/manage credentials remain in the relay Keychain record.
    public func publishWakeRoute(routeId: String, wakeCredential: String) async throws {
        try await capturedRelayWakeRoutePublisher().publish(routeId: routeId, wakeCredential: wakeCredential)
    }

    /// Hosted-only policy and push-config parsing live in the generated Rust facade. Native code
    /// supplies device authentication and rejects a relay/APNs environment mismatch.
    public func hostedWakeConfiguration(environment: String) async throws -> HostedWakeConfiguration? {
        guard let record, let relay = hostedWakeRelayUrl(origin: record.identity.origin) else { return nil }
        var meter = RequestMeter(limit: 2)
        let server = try authenticatedServer(record.identity)
        let response = try await server.exchange("GET", "/v1/devices/self/push-config", limit: ServerClient.maxSmallBytes, meter: &meter)
        // An old server is an unavailable capability; every other non-success is a transient
        // transport/server failure that callers must surface as retryable rather than silently
        // treating it as an unsupported app.
        guard response.status != 404 else { return nil }
        guard (200..<300).contains(response.status) else {
            throw ClientError.server(status: response.status, code: nil)
        }
        guard let json = String(data: response.body, encoding: .utf8) else {
            throw ClientError.invalidResponse("push config")
        }
        let config = try parsePushConfig(json: json)
        guard config.available, config.providers.contains("apns"), config.apnsEnvironment == environment else { return nil }
        return HostedWakeConfiguration(relayOrigin: relay, environment: environment)
    }

    public func isHostedWakeEligible(origin: String) -> Bool {
        hostedWakeRelayUrl(origin: origin) != nil
    }

    /// Probes only the pinned relay origin. Relay capability requests deliberately carry no
    /// device credential: a relay must never receive server authentication.
    public func relayWakeSupportsCandidates(origin: ServerOrigin) async throws -> Bool {
        let response = try await transport.send(HTTPRequest(
            method: "GET", url: origin.url("/v1/capabilities"), headers: ["Accept": "application/json"],
            body: nil, maxResponseBytes: ServerClient.maxSmallBytes
        ))
        guard origin.contains(response.url) else { throw ClientError.originMismatch }
        guard response.status != 404 else { return false }
        guard (200..<300).contains(response.status) else {
            throw ClientError.server(status: response.status, code: nil)
        }
        guard let value = try? JSONSerialization.jsonObject(with: response.body) as? [String: Any],
              let supported = value["confirm_candidates"] as? Bool else {
            return false
        }
        return supported
    }

    /// Captures the current identity's authenticated server transport before an asynchronous
    /// relay operation starts. The publisher remains valid for cleanup after this session closes.
    public func capturedRelayWakeRoutePublisher() throws -> CapturedRelayWakeRoutePublisher {
        guard let record else { throw ClientError.notEnrolled }
        return CapturedRelayWakeRoutePublisher(server: try authenticatedServer(record.identity))
    }

    public func registerRelayWakeContext(identity: RelayWakeIdentity, relayOrigin: String) throws {
        guard let record, record.identity.origin == identity.origin, record.identity.vaultId == identity.vaultId,
              record.identity.deviceId == identity.deviceId else { throw ClientError.identityMismatch }
        var contexts = try relayWakeContexts()
        let context = RelayWakeCleanupContext(identity: identity, relayOrigin: relayOrigin,
                                              deviceCredential: try store.token(record.identity), retiring: false)
        // Replacing this bound context also retires its own retiring duplicate: the actor's durable
        // cleanup queue for this namespace is now owned by the live client's retryCleanup. Other
        // identities or relays keep their retiring contexts until their own drain completes.
        contexts.removeAll { $0.identity == identity && $0.relayOrigin == relayOrigin }
        contexts.append(context)
        try saveRelayWakeContexts(contexts)
    }

    public func retireRelayWakeContexts() throws {
        var contexts = try relayWakeContexts()
        let activeIdentity = try store.activeIdentity()
        guard let identity = record?.identity ?? activeIdentity else { return }
        for index in contexts.indices where contexts[index].identity.origin == identity.origin &&
            contexts[index].identity.vaultId == identity.vaultId && contexts[index].identity.deviceId == identity.deviceId {
            contexts[index].retiring = true
        }
        try saveRelayWakeContexts(contexts)
    }

    public func retiringRelayWakeContexts() throws -> [RelayWakeCleanupContext] {
        try relayWakeContexts().filter(\.retiring)
    }

    public func completeRetiringRelayWakeContext(_ context: RelayWakeCleanupContext) throws {
        var contexts = try relayWakeContexts()
        contexts.removeAll { $0 == context && $0.retiring }
        try saveRelayWakeContexts(contexts)
    }

    /// Drains protected retiring routes without requiring an active enrollment or enabled
    /// preference. Calling `revoke` first captures active/pending route proofs into the actor's
    /// durable queue; only an empty queue authorizes removal of this credential context.
    public func drainRetiringRelayWakeContexts(
        relayTransport: any HTTPTransport, secure: any SecureStore
    ) async {
        guard let contexts = try? retiringRelayWakeContexts() else { return }
        for context in contexts {
            guard let relayOrigin = try? ServerOrigin(canonical: context.relayOrigin, allowLoopbackHTTP: false),
                  let publisher = try? capturedRelayWakeRoutePublisher(context: context) else { continue }
            let client = RelayWakeClient(origin: relayOrigin, transport: relayTransport, secure: secure,
                                         publisher: publisher, identity: context.identity)
            await client.revoke()
            if (try? await client.hasPendingCleanup()) == false {
                try? completeRetiringRelayWakeContext(context)
                try? clearVaultBindingCleanupIfResolved(EnrollmentIdentity(
                    origin: context.identity.origin, vaultId: context.identity.vaultId, deviceId: context.identity.deviceId
                ))
            }
        }
    }

    public func capturedRelayWakeRoutePublisher(context: RelayWakeCleanupContext) throws -> CapturedRelayWakeRoutePublisher {
        CapturedRelayWakeRoutePublisher(server: ServerClient(
            origin: try ServerOrigin(canonical: context.identity.origin, allowLoopbackHTTP: allowLoopbackHTTP),
            token: context.deviceCredential, transport: transport
        ))
    }

    private func relayWakeContexts() throws -> [RelayWakeCleanupContext] {
        guard let data = try store.secure.read("relay-wake-cleanup-contexts-v1") else { return [] }
        return try JSONDecoder().decode([RelayWakeCleanupContext].self, from: data)
    }

    private func saveRelayWakeContexts(_ contexts: [RelayWakeCleanupContext]) throws {
        try store.secure.upsert("relay-wake-cleanup-contexts-v1", try JSONEncoder().encode(contexts))
    }

    /// A route ID fences delayed cleanup so it cannot remove a later enrollment for this device.
    public func removeWakeRoute(routeId: String) async throws {
        try await capturedRelayWakeRoutePublisher().remove(routeId: routeId)
    }

    /// Every enrollment change (disconnect, self-revoke, vault deletion, claim, phone enrollment) runs here.
    /// When it succeeds and the active identity is no longer the one it started with, that vault's
    /// too-large marker is cleared: the marker belongs to the enrollment being left.
    private func changeEnrollment(_ body: () async throws -> SessionStatus) async throws -> SessionStatus {
        guard !changingEnrollment else { throw ClientError.enrollmentChangeInProgress }
        changingEnrollment = true
        defer { changingEnrollment = false }
        let leaving = record?.identity ?? (try? store.activeIdentity())
        do {
            let status = try await body()
            if let leaving, (try? store.activeIdentity()) != leaving {
                snapshotTooLargeStore.clear(vaultID: leaving.vaultId)
            }
            return status
        } catch {
            throw ClientError.wrap(error)
        }
    }

    private func hostedSession(for origin: ServerOrigin) async throws -> String? {
        guard origin.serialized == "https://peppy.pro" else { return nil }
        return try await HostedAccountClient(transport: transport).enrollmentSessionBearer()
    }

    /// The identity may become (or stay) active: nothing else is active and its database, if one
    /// was ever created, still exists.
    private func requireAdoptable(_ identity: EnrollmentIdentity) throws {
        if let active = try store.activeIdentity(), active != identity { throw ClientError.alreadyEnrolled }
        if let open = record?.identity, open != identity { throw ClientError.alreadyEnrolled }
        if try store.databaseWasCreated(identity), !databaseExists(identity) { throw ClientError.localDatabaseMissing }
    }

    /// Applies a verified handoff identity to the native core.
    private func activateVerifiedEnrollment(_ enrollment: NativeEnrollmentIdentity) throws -> SessionStatus {
        try activateEnrollment(enrollment) { client, _, _, _ in
            try enrollment.activateInto(nativeClient: client)
            return nil
        }
    }

    /// Phrase-based admissions verify the phrase before persisting the credential.
    private func activateVerifiedPhraseEnrollment(_ enrollment: NativeEnrollmentIdentity, phrase: String) throws -> SessionStatus {
        try activateEnrollment(enrollment) { client, profile, header, epoch in
            try client.unlock(profileJson: profile, headerJson: header, passphrase: phrase)
            try client.activateVerifiedEpoch(epoch: epoch)
            return phrase
        }
    }

    private func activateEnrollment(
        _ enrollment: NativeEnrollmentIdentity,
        applyKeys: (NativeClient, String, String, UInt32) throws -> String?
    ) throws -> SessionStatus {
        let metadata = enrollment.metadata()
        let identity = EnrollmentIdentity(origin: metadata.origin, vaultId: metadata.vaultId, deviceId: metadata.deviceId)
        guard UUID(uuidString: identity.vaultId)?.uuidString.lowercased() == identity.vaultId,
              UUID(uuidString: identity.deviceId)?.uuidString.lowercased() == identity.deviceId,
              try ServerOrigin(canonical: identity.origin, allowLoopbackHTTP: allowLoopbackHTTP).serialized == identity.origin,
              let profile = try JSONSerialization.jsonObject(with: Data(metadata.profileJson.utf8)) as? [String: Any],
              let epoch = UInt32(exactly: profile["key_epoch"] as? Int ?? 0), epoch > 0
        else { throw ClientError.invalidResponse("verified enrollment metadata") }
        try requireAdoptable(identity)
        let nativeClient = try openClient(identity)
        do {
            // A failed handoff activation must not make its only credential unrecoverable.
            let credential = try enrollment.credentialForNativeSecureStore()
            let phrase = try applyKeys(nativeClient, metadata.profileJson, metadata.headerJson, epoch)
            let record = EnrollmentRecord(identity: identity, role: metadata.role, keyEpoch: epoch, profileJson: metadata.profileJson, headerJson: metadata.headerJson)
            try store.activate(record, token: credential)
            let persisted = try store.record(identity)
            try store.saveKeyCache(nativeClient.exportNativeKeyCacheForNativeStorage(epoch: epoch), epoch: epoch, for: identity)
            if let phrase {
                _ = VaultSecretStore(secure: store.secure).storeBinding(phrase, for: identity, origin: identity.origin)
            }
            client = nativeClient
            self.record = persisted
            reachability.bind(identity)
            status = SessionStatus(identity: identity, role: persisted.role, keyEpoch: persisted.keyEpoch, databaseOpen: true, keysUnlocked: true)
            refreshCount()
            return status
        } catch {
            try? nativeClient.dispose()
            throw error
        }
    }

    /// Applies a verified record to the open client, or opens it. A credential's epoch anchor is set
    /// on the client before any key cache is restored.
    private func adopt(_ verified: EnrollmentRecord) throws -> SessionStatus {
        let verified = try store.record(verified.identity)
        if record?.identity != verified.identity { snapshotTooLargeStore.clear(vaultID: verified.identity.vaultId) }
        guard let client, record?.identity == verified.identity else { return try openActive() }
        do {
            try applyEpochAnchor(verified.epochAnchor, to: client)
        } catch {
            close()
            throw error
        }
        if record?.epochAnchor != verified.epochAnchor { status.keysUnlocked = false }
        let epochChanged = record?.keyEpoch != verified.keyEpoch
        record = verified
        status.role = verified.role
        status.keyEpoch = verified.keyEpoch
        status.ownerPromotionSupported = verified.ownerPromotionSupported
        if epochChanged {
            // Keys for a new epoch come only from its cache or from unlocking with the passphrase.
            status.keysUnlocked = false
            if let cache = try store.keyCache(verified.identity, epoch: verified.keyEpoch) {
                status.keysUnlocked = (try? client.importNativeKeyCacheFromNativeStorage(bytes: cache)) != nil
            }
        }
        refreshCount()
        return status
    }
}
