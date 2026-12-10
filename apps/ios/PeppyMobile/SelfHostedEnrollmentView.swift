import SwiftUI
import UIKit

/// Native first-owner and direct shared-secret admission. The generated Rust
/// client owns every request, proof, root import, and device credential.
@MainActor
struct SelfHostedEnrollmentView: View {
    let model: AppModel
    @Binding var isPresented: Bool
    @Environment(\.scenePhase) var scenePhase
    @Environment(\.colorScheme) var colorScheme
    @State var enrollment = SelfHostedEnrollmentState()
    @State var isCheckingServer = false
    @State var isCheckingPendingSecret = false
    @State var isCancellingInvite = false
    @State private var pendingSecretRequestID: UUID?
    @Environment(\.accessibilityReduceMotion) var reduceMotion

    init(model: AppModel, isPresented: Binding<Bool>, inviteLink: String? = nil) {
        self.model = model
        _isPresented = isPresented
        var state = SelfHostedEnrollmentState()
        if let inviteLink { state.beginInviteRequest(link: inviteLink) }
        _enrollment = State(initialValue: state)
    }

    var body: some View {
        NavigationStack {
            Form {
                if enrollment.inviteStage != .none {
                    inviteSection
                } else if enrollment.claimedChooserActive {
                    claimedChooserSection
                } else if enrollment.signingIn {
                    signInSection
                } else if enrollment.joining {
                    joinSection
                } else if enrollment.ownerStep == .credentials {
                    ownerCredentialsSection
                } else {
                    ownerSecretSection
                }

                if let error = model.lastError {
                    Text(error)
                        .foregroundStyle(colors.Error)
                        .accessibilityIdentifier("self-hosted-enrollment-error")
                }
                operationStatus
            }
            .navigationTitle(enrollment.joining ? "Connect to Peppy" : "Set up Peppy")
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("Cancel") { cancel() }
                }
            }
        }
        .accessibilityIdentifier("self-hosted-enrollment-screen")
        .task(id: enrollment.joining ? enrollment.origin : "") {
            enrollment.hasPendingSecretForJoin = false
            guard enrollment.joining, !enrollment.origin.isEmpty else { return }
            let requestID = UUID()
            pendingSecretRequestID = requestID
            isCheckingPendingSecret = true
            defer {
                if pendingSecretRequestID == requestID {
                    isCheckingPendingSecret = false
                }
            }
            let hasPendingSecret = await model.hasPendingVaultSecret(origin: enrollment.origin)
            guard !Task.isCancelled, pendingSecretRequestID == requestID else { return }
            enrollment.hasPendingSecretForJoin = hasPendingSecret
        }
        .onDisappear { enrollment.clearSecrets() }
    }
}
