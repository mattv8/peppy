package dev.peppy.mobile.googlemessages

import android.content.Context
import dev.peppy.mobile.GatewayEnqueueCause
import dev.peppy.mobile.GatewayWork
import dev.peppy.mobile.gateway.NativeGateway
import uniffi.peppy_mobile_bindings.gatewayDecryptRcsAttachmentToFile
import uniffi.peppy_mobile_bindings.gatewayHasPendingRcsMediaCaption
import uniffi.peppy_mobile_bindings.gatewayMarkRcsMediaReferenceReady
import uniffi.peppy_mobile_bindings.gatewayMarkRcsMediaUploading
import uniffi.peppy_mobile_bindings.gatewayNextRcsMediaAttachment
import uniffi.peppy_mobile_bindings.gatewayRecordRcsMediaCaptionOutcome
import uniffi.peppy_mobile_bindings.gatewayRecordRcsMediaOutcome

/** Dispatches one media attachment or caption while the service retains ownership of its work queues. */
internal fun dispatchLinkMediaSend(
    context: Context,
    lease: LinkHandleLease,
    command: RcsNativeCommand,
    mediaFiles: () -> RcsMediaPrivateFiles,
    mediaQueue: () -> RcsMediaTransferQueue,
    now: () -> Long,
    sendAttachment: (RcsNativeCommand, UInt, () -> Unit) -> RcsNativeSendOutcome,
    sendCaption: (RcsNativeCommand, () -> Unit) -> RcsNativeSendOutcome,
    restart: () -> Unit,
) {
    val client = NativeGateway.open(context) ?: return
    val native = gatewayNextRcsMediaAttachment(client, command.commandId, now())
    val pendingCaption = if (native == null) gatewayHasPendingRcsMediaCaption(client, command.commandId) else false
    if (native == null && !pendingCaption) return
    val core = object : RcsMediaSendCore {
        override fun decrypt(attachmentId: String, destinationDir: String) = gatewayDecryptRcsAttachmentToFile(client, attachmentId, destinationDir)
        override fun markUploading(attachment: RcsMediaAttachment) = gatewayMarkRcsMediaUploading(client, attachment.commandId, attachment.attachmentIndex)
        override fun markReferenceReady(attachment: RcsMediaAttachment, mediaRef: String, uploadedAtMs: Long) =
            gatewayMarkRcsMediaReferenceReady(client, attachment.commandId, attachment.attachmentIndex, mediaRef, uploadedAtMs)
        override fun recordOutcome(attachment: RcsMediaAttachment, outcome: String, atMs: Long) =
            gatewayRecordRcsMediaOutcome(client, attachment.commandId, attachment.attachmentIndex, outcome, atMs)
        override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) =
            gatewayRecordRcsMediaCaptionOutcome(client, commandId, outcome, atMs)
    }
    val coordinator = RcsMediaSendCoordinator(
        mediaFiles(), mediaQueue(), core, RcsMediaSendGoAdapter(lease),
        sendAttachment,
        now,
        statusChanged = {
            GatewayWork.enqueueAfterCapture(context, GatewayEnqueueCause.RCS_MEDIA)
            // Continue only after the coordinator has durably settled this index or caption.
            restart()
        },
        rediscover = restart,
        sendCaption = sendCaption,
    )
    if (native != null) {
        val attachment = RcsMediaAttachment(
            command.commandId, command.conversationId, command.recipient, native.attachmentIndex,
            native.attachmentId, native.mime, native.name, native.size, native.uploadRequired,
        )
        coordinator.submit(attachment)
    } else {
        coordinator.submitCaption(command)
    }
}
