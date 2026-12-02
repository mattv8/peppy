package dev.peppy.mobile.mms

import android.app.PendingIntent
import android.content.Context
import android.net.Uri
import androidx.core.content.FileProvider
import dev.peppy.mobile.MmsCallbackIntents
import dev.peppy.mobile.diagnostics.BackgroundDiagnostics
import dev.peppy.mobile.diagnostics.CarrierWaitReason
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.MmsCallbackReconciler
import dev.peppy.mobile.MmsCallbackStore
import dev.peppy.mobile.mms.pdu.MmsFilePart
import dev.peppy.mobile.mms.pdu.MmsPduComposer
import dev.peppy.mobile.mms.pdu.MmsPduException
import dev.peppy.mobile.mms.pdu.MmsPduRequest
import dev.peppy.mobile.mms.pdu.MmsPduValidationException
import dev.peppy.mobile.mms.pdu.MmsRecipient
import dev.peppy.mobile.mms.pdu.MmsRecipientKind
import dev.peppy.mobile.sms.DispatchSummary
import dev.peppy.mobile.sms.SmsDispatcher
import dev.peppy.mobile.sms.isCarrierOnlyProofBlocked
import dev.peppy.mobile.telephony.SimRoute
import dev.peppy.mobile.telephony.SimRoutes
import dev.peppy.mobile.telephony.subscriptionSmsManager
import java.io.File
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeClientInterface
import uniffi.peppy_mobile_bindings.NativePermitState
import uniffi.peppy_mobile_bindings.NativeSendResult

interface MmsCarrier { fun send(subscriptionId: Int, pdu: Uri, sent: PendingIntent) }

class AndroidMmsCarrier(private val context: Context) : MmsCarrier {
    override fun send(subscriptionId: Int, pdu: Uri, sent: PendingIntent) {
        val manager = subscriptionSmsManager(context, subscriptionId)
        manager.sendMultimediaMessage(context, pdu, null, null, sent)
    }
}

/** Explicit-MMS carrier dispatch; all preflight work occurs before a durable permit. */
class MmsDispatcher internal constructor(
    private val context: Context, private val client: NativeClientInterface, private val carrier: MmsCarrier,
    private val routes: List<SimRoute>, private val sendPermissionGranted: Boolean, private val enabled: Boolean,
    private val limits: (Int) -> MmsLimits,
    private val callbacks: MmsCallbackStore = MmsCallbackStore(context),
    private val currentRoutes: () -> List<SimRoute> = { routes },
    private val mayIssueEffect: () -> Boolean = { true },
    /** Test seam: replaces the platform image encoder used by [MmsImageFitter]. Required, so the public constructor never competes with it. */
    private val fitEncoder: ((File, Int, Int, File) -> File)?,
) {
    constructor(
        context: Context, client: NativeClientInterface, carrier: MmsCarrier,
        routes: List<SimRoute>, sendPermissionGranted: Boolean, enabled: Boolean,
        limits: (Int) -> MmsLimits = { MmsLimits.forSubscription(context, it) },
        callbacks: MmsCallbackStore = MmsCallbackStore(context),
        currentRoutes: () -> List<SimRoute> = { routes },
        mayIssueEffect: () -> Boolean = { true },
    ) : this(context, client, carrier, routes, sendPermissionGranted, enabled, limits, callbacks, currentRoutes, mayIssueEffect, null)

    fun dispatch(limit: Int = SmsDispatcher.MAX_COMMANDS_PER_RUN, proofBlockedSink: MutableSet<String>? = null): DispatchSummary = synchronized(DISPATCH_LOCK) {
        var submitted = 0; var refused = 0; var waiting = 0; var permits = 0; var fitPreparations = 0; var more = false
        // A fit-budget exhaustion continues only when this dispatch changed something durable; see the return.
        var fitBudgetExhausted = false; var fitPrepared = false
        var carrierOnlyProofBlocked = 0
        val reasons = if (SyncDiagnostics.enabled) IntArray(CarrierWaitReason.SIZE) else null
        fun wait(reason: Int) { waiting++; if (reasons != null) reasons[reason]++ }
        var proofBlockedCommandIds: MutableSet<String>? = null
        val blockedThreads = mutableSetOf<String>()
        fun waitForEarlier(thread: String?, reason: Int) { wait(reason); thread?.let(blockedThreads::add) }
        try { for (pending in client.pendingCommands()) {
            if (!mayIssueEffect()) break
            if (pending.message.transport != "mms") continue
            if (permits >= limit) { more = true; break }
            val route = SimRoutes.resolve(pending.subscriptionId, currentRoutes())
            val thread = route?.let { "${it.subscriptionId}:${pending.message.recipients.sorted().joinToString(",")}" }
            if (thread != null && thread in blockedThreads) { wait(CarrierWaitReason.EARLIER_IN_THREAD); continue }
            if (!enabled || !sendPermissionGranted || route == null) { waitForEarlier(thread, if (!enabled) CarrierWaitReason.MMS_DISABLED else if (!sendPermissionGranted) CarrierWaitReason.PERMISSION_MISSING else CarrierWaitReason.ROUTE_UNRESOLVED); continue }
            val cap = limits(route.subscriptionId)
            if (!cap.enabled || pending.message.recipients.size !in 1..cap.maximumRecipients ||
                (pending.message.body.isEmpty() && pending.message.attachmentIds.isEmpty())) {
                val outcome = refuse(pending.commandId, pending.subscriptionId, route, reasons != null)
                if (outcome == 0) { refused++; permits++ } else {
                    if (outcome == CarrierWaitReason.PROOF_BLOCKED) {
                        carrierOnlyProofBlocked++
                        (proofBlockedCommandIds ?: mutableSetOf<String>().also { proofBlockedCommandIds = it }).add(pending.commandId)
                        proofBlockedSink?.add(pending.commandId)
                    }
                    wait(outcome)
                }
                continue
            }
            val directory = File(context.filesDir, "mms-pdu")
            if ((!directory.exists() && !directory.mkdirs()) || !directory.isDirectory || callbacks.contains(pending.commandId) || !callbacks.hasBudget(cap.maximumPduBytes)) {
                waitForEarlier(thread, CarrierWaitReason.PDU_UNAVAILABLE); continue
            }
            // The PDU carries the body the permit will carry, read before admission. It can quote a reply's target.
            val body = try {
                client.carrierSendBody(pending.commandId)
            } catch (_: MobileBindingsException.NotFound) {
                continue // no longer pending
            } catch (_: MobileBindingsException) {
                waitForEarlier(thread, CarrierWaitReason.BODY_UNREADABLE); continue
            }
            val output = File(directory, "${pending.commandId}.pdu")
            var fittingThisCommand = false
            var fitPreparationBudgetExhausted = false
            val prepared = try {
                compose(pending.commandId, pending.message, body, cap, output, onFitSaved = { if (fittingThisCommand) fitPrepared = true }) {
                    if (fittingThisCommand) true
                    else if (fitPreparations >= limit) {
                        fitPreparationBudgetExhausted = true
                        false
                    } else {
                        fittingThisCommand = true
                        fitPreparations++
                        true
                    }
                }
            }
            catch (error: MmsPduValidationException) {
                callbacks.deletePrepared(pending.commandId)
                if (error.message == "output directory does not exist" || error.message == "part is not a regular file") {
                    waitForEarlier(thread, CarrierWaitReason.PDU_UNAVAILABLE)
                } else {
                    val outcome = refuse(pending.commandId, pending.subscriptionId, route, reasons != null)
                    if (outcome == 0) { refused++; permits++ } else {
                        if (outcome == CarrierWaitReason.PROOF_BLOCKED) {
                            carrierOnlyProofBlocked++
                            (proofBlockedCommandIds ?: mutableSetOf<String>().also { proofBlockedCommandIds = it }).add(pending.commandId)
                            proofBlockedSink?.add(pending.commandId)
                        }
                        waitForEarlier(thread, outcome)
                    }
                }
                continue
            } catch (_: MmsPduException) { null } catch (_: MobileBindingsException) { null }
            if (prepared == null) {
                fitBudgetExhausted = fitBudgetExhausted || fitPreparationBudgetExhausted
                waitForEarlier(thread, CarrierWaitReason.PREPARATION_FAILED)
                continue
            } // transient media/IO failure: no permit
            val sent = try { MmsCallbackIntents.create(context, pending.commandId) } catch (_: RuntimeException) { callbacks.deletePrepared(pending.commandId); waitForEarlier(thread, CarrierWaitReason.PREPARATION_FAILED); continue }
            val uri = try { FileProvider.getUriForFile(context, "${context.packageName}.mms-files", output) }
            catch (_: IllegalArgumentException) { callbacks.deletePrepared(pending.commandId); waitForEarlier(thread, CarrierWaitReason.PDU_UNAVAILABLE); continue }
            // Preparation can take long enough for the default route to change. Do not issue a
            // permit or redirect the prepared PDU to a replacement route.
            val effectPermitted = mayIssueEffect()
            if (!effectPermitted || SimRoutes.resolve(pending.subscriptionId, currentRoutes()) != route) {
                callbacks.deletePrepared(pending.commandId)
                waitForEarlier(thread, if (!effectPermitted) CarrierWaitReason.EFFECT_NOT_PERMITTED else CarrierWaitReason.ROUTE_CHANGED)
                continue
            }
            val permit = client.beginSendAttempt(pending.commandId)
            val command = permit.command
            if (permit.state != NativePermitState.PERMIT || command?.commandId != pending.commandId) {
                // A text waiting on the link's carrier-only proof is reported so the link is asked for it.
                if (isCarrierOnlyProofBlocked(permit.state)) {
                    carrierOnlyProofBlocked++
                    (proofBlockedCommandIds ?: mutableSetOf<String>().also { proofBlockedCommandIds = it }).add(pending.commandId)
                    proofBlockedSink?.add(pending.commandId)
                }
                callbacks.deletePrepared(pending.commandId); waitForEarlier(thread, if (reasons != null) CarrierWaitReason.permit(permit.state) else 0); continue
            }
            permits++
            // The permit must carry the body the PDU was composed from. A reply target that arrived or
            // disappeared in between changes it: nothing has reached the OS, so this is a known refusal.
            if (command.message.body != body) {
                record(command.commandId, NativeSendResult.FAILED_BEFORE_SUBMISSION)
                callbacks.deletePrepared(command.commandId)
                refused++
                continue
            }
            if (!callbacks.register(command.commandId)) { record(command.commandId, NativeSendResult.FAILED_BEFORE_SUBMISSION); callbacks.deletePrepared(command.commandId); refused++; continue }
            try { carrier.send(route.subscriptionId, uri, sent) }
            catch (_: SecurityException) { failBeforeSubmission(command.commandId); refused++; continue }
            catch (_: IllegalArgumentException) { failBeforeSubmission(command.commandId); refused++; continue }
            catch (_: RuntimeException) { continue }
            record(command.commandId, NativeSendResult.SUBMITTED); submitted++
        } } finally {
            if (reasons != null) BackgroundDiagnostics.carrierDispatch(2, submitted, refused, waiting, reasons)
        }
        // A fit-budget exhaustion asks for another pass only when this dispatch made durable progress:
        // a submission or refusal, or a newly saved fit. A cached fit is reused by the next pass without
        // spending budget; a Transient or Impossible fit deletes its work and is not progress.
        val fitContinues = fitBudgetExhausted && (submitted + refused > 0 || fitPrepared)
        return DispatchSummary(submitted, refused, waiting, more || fitContinues, carrierOnlyProofBlocked, proofBlockedCommandIds.orEmpty())
    }
    private fun compose(
        commandId: String, message: uniffi.peppy_mobile_bindings.NativeMessage, body: String, cap: MmsLimits, output: File,
        onFitSaved: () -> Unit, beforePreparation: () -> Boolean,
    ): File {
        val handles = mutableListOf<uniffi.peppy_mobile_bindings.NativePlaintextHandle>()
        try {
            message.attachmentIds.forEach { handles += client.openNativePlaintextFile(it) }
            val parts = handles.zip(message.attachmentIds).map { (handle, id) ->
                val info = client.attachmentInfo(id)
                MmsFitPart(File(handle.nativePlaintextPath()), info.mediaType, info.displayName, id)
            }
            fun write(candidate: List<MmsFitPart>, destination: File, maximum: Long = cap.maximumPduBytes): Long = MmsPduComposer.compose(MmsPduRequest(
                "peppy-$commandId", message.recipients.map { MmsRecipient(it, MmsRecipientKind.TO) }, message.subject, body,
                candidate.map { MmsFilePart(it.file, it.mediaType, it.name, null) }, maximum, destination,
            )).byteSize
            try {
                write(parts, output)
            } catch (error: MmsPduValidationException) {
                if (error.message != "encoded PDU exceeds maximum size") throw error
                val fitter = MmsImageFitter(File(context.noBackupFilesDir, "mms-fit"), beforePreparation = beforePreparation, encoder = fitEncoder)
                val fingerprint = MmsImageFitter.fingerprint(parts, cap, "${message.recipients}|${message.subject}|$body")
                when (val fitted = fitter.fit(commandId, fingerprint, cap.maximumPduBytes, parts) { candidate ->
                    val trial = File(output.parentFile, ".mms-fit-$commandId.pdu")
                    try { write(candidate, trial, MmsPduComposer.MAX_PDU_BYTES) } finally { trial.delete() }
                }) {
                    // The fit is saved for the next pass before the final write, which can still fail on I/O.
                    is MmsFitResult.Fitted -> { onFitSaved(); write(fitted.parts, output) }
                    MmsFitResult.Impossible -> throw error
                    MmsFitResult.Transient -> throw MmsPduException("image fitting unavailable")
                }
            }
            return output
        } finally { handles.forEach { it.close() } }
    }
    private fun refuse(commandId: String, subscriptionId: String, route: SimRoute, diagnostics: Boolean): Int {
        if (!mayIssueEffect()) return CarrierWaitReason.EFFECT_NOT_PERMITTED
        if (SimRoutes.resolve(subscriptionId, currentRoutes()) != route) return CarrierWaitReason.ROUTE_CHANGED
        val permit = client.beginSendAttempt(commandId)
        if (isCarrierOnlyProofBlocked(permit.state)) return CarrierWaitReason.PROOF_BLOCKED
        if (permit.state != NativePermitState.PERMIT || permit.command?.commandId != commandId) return if (diagnostics) CarrierWaitReason.permit(permit.state) else CarrierWaitReason.PERMIT_INVALID
        record(commandId, NativeSendResult.FAILED_BEFORE_SUBMISSION); return 0
    }
    private fun failBeforeSubmission(id: String) {
        if (callbacks.record(id, NativeSendResult.FAILED_BEFORE_SUBMISSION)) {
            MmsCallbackReconciler.apply(client, callbacks, id, NativeSendResult.FAILED_BEFORE_SUBMISSION)
        }
    }
    private fun record(id: String, result: NativeSendResult) { try { client.recordSendResult(id, result) } catch (_: MobileBindingsException) {} }
    private companion object { val DISPATCH_LOCK = Any() }
}
