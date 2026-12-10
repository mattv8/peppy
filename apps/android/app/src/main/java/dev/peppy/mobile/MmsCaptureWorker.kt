package dev.peppy.mobile

import android.content.Context
import androidx.work.CoroutineWorker
import androidx.work.ListenableWorker
import androidx.work.WorkerParameters
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext


class MmsCaptureWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result = PASS.withLock {
        withContext(Dispatchers.IO) {
            val job = currentCoroutineContext()[kotlinx.coroutines.Job]
            var more = false
            val result = MmsCaptureWork.runWorkerPass(
                applicationContext,
                inputData,
                onSuccess = { more = it.more },
                run = { manualRecheck, providerChanged ->
                    MmsCaptureWork.runner.run(applicationContext, manualRecheck, providerChanged).also {
                        job?.ensureActive()
                    }
                },
            )
            if (result == ListenableWorker.Result.success() && PhoneReadCaptureWork.shouldRun(more)) {
                try {
                    PhoneReadCaptureWork.run(applicationContext)
                } catch (error: CancellationException) {
                    throw error
                } catch (error: Exception) {
                    if (!MmsCaptureWork.isHintData(inputData)) throw error
                    MmsCaptureWork.recordHintFailure(MmsCaptureWork.HINT_FAILURE_POSTPROCESS)
                }
            }
            result
        }
    }

    private companion object { val PASS = Mutex() }
}
