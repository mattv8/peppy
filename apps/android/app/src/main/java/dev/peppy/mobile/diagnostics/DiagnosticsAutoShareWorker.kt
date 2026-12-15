package dev.peppy.mobile.diagnostics

import android.content.Context
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ListenableWorker.Result
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CancellationException

/**
 * Periodic Auto-share drain. It always reports success: a failed upload is retried by the next periodic window
 * (with the controller's backoff), never by an immediate WorkManager retry that could loop.
 */
internal class DiagnosticsAutoShareWorker(appContext: Context, params: WorkerParameters) : CoroutineWorker(appContext, params) {
    override suspend fun doWork(): Result {
        try {
            DiagnosticsController.flushSpoolOnce(applicationContext)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            // Local state stays intact; the next periodic window tries again.
        }
        return Result.success()
    }

    companion object {
        private const val UNIQUE_NAME = "peppy-diagnostics-auto-share"
        private const val PERIOD_MINUTES = 15L

        fun schedule(context: Context) {
            val request = PeriodicWorkRequestBuilder<DiagnosticsAutoShareWorker>(PERIOD_MINUTES, TimeUnit.MINUTES)
                .setConstraints(
                    Constraints.Builder()
                        .setRequiredNetworkType(NetworkType.CONNECTED)
                        .setRequiresBatteryNotLow(true)
                        .build(),
                )
                .build()
            try {
                WorkManager.getInstance(context).enqueueUniquePeriodicWork(UNIQUE_NAME, ExistingPeriodicWorkPolicy.KEEP, request)
            } catch (_: IllegalStateException) {
                // WorkManager is not initialized (pure unit tests); nothing is scheduled.
            }
        }

        fun cancel(context: Context) {
            try {
                WorkManager.getInstance(context).cancelUniqueWork(UNIQUE_NAME)
            } catch (_: IllegalStateException) {
                // WorkManager is not initialized (pure unit tests); nothing is scheduled.
            }
        }
    }
}
