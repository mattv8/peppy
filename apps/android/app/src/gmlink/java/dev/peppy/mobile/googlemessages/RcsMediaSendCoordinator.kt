package dev.peppy.mobile.googlemessages

import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkEvent
import java.io.File
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.MobileBindingsException

/** Per-attachment outgoing media flow. Candidate discovery is deliberately outside this coordinator. */
internal class RcsMediaSendCoordinator(
    private val files: RcsMediaPrivateFiles,
    private val queue: RcsMediaTransferQueue,
    private val core: RcsMediaSendCore,
    private val go: RcsMediaSendGo,
    private val send: (RcsNativeCommand, UInt, () -> Unit) -> RcsNativeSendOutcome,
    private val nowMs: () -> Long,
    private val statusChanged: () -> Unit = {},
    /**
     * Restarts candidate discovery when a duplicate wake arrived while this identity was active. That wake is consumed
     * once; it cannot loop, because the fresh listing filters the commands a phone rule holds.
     */
    private val rediscover: () -> Unit = {},
    private val sendCaption: (RcsNativeCommand, () -> Unit) -> RcsNativeSendOutcome,
) {
    fun submit(attachment: RcsMediaAttachment): Boolean {
        return queue.submit(attachment.identity, rediscover) { lease ->
            if (!lease.isCurrent()) return@submit
            if (!attachment.uploadRequired) {
                runNative(lease, attachment)
                return@submit
            }
            val plaintext = try { core.decrypt(attachment.attachmentId, files.rootDirectory().absolutePath) } catch (_: Throwable) {
                publish(lease, attachment, "failed"); return@submit
            }
            try {
                val path = files.safePath(File(plaintext)) ?: run {
                    publish(lease, attachment, "failed")
                    return@submit
                }
                try {
                    core.markUploading(attachment)
                } catch (_: MobileBindingsException.RuleHeld) {
                    // A phone rule holds the attachment before any upload: nothing is recorded and it waits.
                    return@submit
                } catch (_: Throwable) {
                    publish(lease, attachment, "failed")
                    return@submit
                }
                if (!lease.isCurrent()) return@submit
                val upload = try {
                    go.upload(path, attachment)
                } catch (_: Throwable) {
                    publish(lease, attachment, "failed")
                    return@submit
                }
                if (upload.code != "ok" || upload.mediaRef == null) {
                    publish(lease, attachment, uploadOutcome(upload))
                    return@submit
                }
                core.markReferenceReady(attachment, upload.mediaRef, nowMs())
                if (!lease.isCurrent()) return@submit
                runNative(lease, attachment)
            } finally {
                files.delete(File(plaintext))
            }
        }
    }

    fun submitCaption(command: RcsNativeCommand): Boolean {
        return queue.submit("${command.commandId}/caption", rediscover) { lease ->
            if (!lease.isCurrent()) return@submit
            var refusalSettled = false
            val outcome = try {
                sendCaption(command) {
                    refusalSettled = true
                    lease.afterRelease(statusChanged)
                }
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
                RcsNativeSendOutcome.OUTCOME_UNKNOWN
            } catch (_: Exception) {
                RcsNativeSendOutcome.OUTCOME_UNKNOWN
            }
            when (outcome) {
                RcsNativeSendOutcome.SUBMITTED -> lease.afterRelease(statusChanged)
                RcsNativeSendOutcome.OUTCOME_UNKNOWN -> publishCaption(lease, command.commandId, "outcome_unknown")
                RcsNativeSendOutcome.MEMBERS_CHANGED -> if (!refusalSettled) publishCaption(lease, command.commandId, "members_changed")
                RcsNativeSendOutcome.REFUSED, RcsNativeSendOutcome.HELD, RcsNativeSendOutcome.CARRIER_ONLY -> Unit
            }
        }
    }

    private fun runNative(lease: RcsMediaTransferQueue.Lease, attachment: RcsMediaAttachment) {
        var refusalSettled = false
        val outcome = try {
            send(RcsNativeCommand(attachment.commandId, attachment.conversationId, attachment.recipient), attachment.attachmentIndex) {
                refusalSettled = true
                lease.afterRelease(statusChanged)
            }
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            RcsNativeSendOutcome.OUTCOME_UNKNOWN
        } catch (_: Exception) { RcsNativeSendOutcome.OUTCOME_UNKNOWN }
        when (outcome) {
            RcsNativeSendOutcome.SUBMITTED -> lease.afterRelease(statusChanged)
            RcsNativeSendOutcome.OUTCOME_UNKNOWN -> publish(lease, attachment, "outcome_unknown")
            RcsNativeSendOutcome.MEMBERS_CHANGED -> if (!refusalSettled) publish(lease, attachment, "members_changed")
            RcsNativeSendOutcome.REFUSED, RcsNativeSendOutcome.HELD, RcsNativeSendOutcome.CARRIER_ONLY -> Unit
        }
    }

    /** A phone rule that holds the attachment refuses the outcome write: nothing changes and the attachment waits. */
    private fun publish(lease: RcsMediaTransferQueue.Lease, attachment: RcsMediaAttachment, outcome: String) {
        val published = try {
            lease.publish { core.recordOutcome(attachment, outcome, nowMs()) }
        } catch (_: MobileBindingsException.RuleHeld) {
            return
        }
        if (published) lease.afterRelease(statusChanged)
    }

    private fun publishCaption(lease: RcsMediaTransferQueue.Lease, commandId: String, outcome: String) {
        val published = try {
            lease.publish { core.recordCaptionOutcome(commandId, outcome, nowMs()) }
        } catch (_: MobileBindingsException.RuleHeld) {
            return
        } catch (_: MobileBindingsException) {
            recordGoogleMessagesLinkEvent("link", "persist_failed", 0)
            return
        }
        if (published) lease.afterRelease(statusChanged)
    }

    private fun uploadOutcome(upload: RcsMediaUploadResult): String = when (upload.code) {
        "invalid_request", "not_found" -> "rejected"
        "failed", "busy", "unknown", "rejected", "not_allowed_mime", "too_large" -> upload.code
        else -> "failed"
    }
}

internal data class RcsMediaAttachment(val commandId: String, val conversationId: String, val recipient: String, val attachmentIndex: UInt, val attachmentId: String, val mime: String, val name: String, val size: ULong, val uploadRequired: Boolean = true) {
    val identity: String get() = "$commandId/$attachmentIndex"
}
internal data class RcsMediaUploadResult(val code: String, val mediaRef: String?)
internal interface RcsMediaSendCore {
    fun decrypt(attachmentId: String, destinationDir: String): String
    fun markUploading(attachment: RcsMediaAttachment)
    fun markReferenceReady(attachment: RcsMediaAttachment, mediaRef: String, uploadedAtMs: Long)
    fun recordOutcome(attachment: RcsMediaAttachment, outcome: String, atMs: Long)
    fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long)
}
internal interface RcsMediaSendGo {
    fun upload(path: File, attachment: RcsMediaAttachment): RcsMediaUploadResult
}

/** LinkHandle adapter for the upload-only half of a media send. Sending stays in RcsNativeSendCoordinator. */
internal class RcsMediaSendGoAdapter(private val lease: LinkHandleLease) : RcsMediaSendGo {
    override fun upload(path: File, attachment: RcsMediaAttachment): RcsMediaUploadResult {
        val request = JSONObject()
            .put("path", path.absolutePath)
            .put("mime", attachment.mime)
            .put("name", attachment.name)
            .put("size", attachment.size.toLong())
            .toString()
        val response = LinkRuntime.withCapturedLinkOperation(lease) { it.uploadRcsMedia(request) }
            ?: return RcsMediaUploadResult("rejected", null)
        val parsed = JSONObject(response)
        return RcsMediaUploadResult(parsed.optString("code", "failed"), parsed.optString("media_ref").takeIf(String::isNotEmpty))
    }
}
