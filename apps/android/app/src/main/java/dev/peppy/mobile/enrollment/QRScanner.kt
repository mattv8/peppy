package dev.peppy.mobile.enrollment

import android.annotation.SuppressLint
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.google.mlkit.vision.barcode.BarcodeScannerOptions
import com.google.mlkit.vision.barcode.BarcodeScanning
import com.google.mlkit.vision.barcode.common.Barcode
import java.util.concurrent.Executors
import java.util.concurrent.ExecutorService
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicBoolean

/** CameraX viewfinder that owns and closes its analyzer when it leaves composition. */
@SuppressLint("UnsafeOptInUsageError")
@Composable
internal fun QRScanner(modifier: Modifier = Modifier, onCode: (String) -> Unit, onUnavailable: () -> Unit = {}) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val mainExecutor = remember(context) { ContextCompat.getMainExecutor(context) }
    val scanner = remember {
        BarcodeScanning.getClient(BarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build())
    }
    val cameraProvider = remember { ProcessCameraProvider.getInstance(context) }
    val previewView = remember(context) { PreviewView(context) }
    val currentOnCode by rememberUpdatedState(onCode)
    val currentOnUnavailable by rememberUpdatedState(onUnavailable)

    DisposableEffect(cameraProvider, lifecycleOwner, previewView) {
        val disposed = AtomicBoolean(false)
        val analyzerExecutor = Executors.newSingleThreadExecutor()
        var boundAnalysis: ImageAnalysis? = null
        val listener = Runnable {
            if (disposed.get()) return@Runnable
            try {
                val provider = cameraProvider.get()
                val preview = Preview.Builder().build().also { it.setSurfaceProvider(previewView.surfaceProvider) }
                val analysis = ImageAnalysis.Builder()
                    .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                    .build()
                boundAnalysis = analysis
                analysis.setAnalyzer(analyzerExecutor) { image ->
                    if (disposed.get()) {
                        image.close()
                        return@setAnalyzer
                    }
                    val mediaImage = image.image
                    if (mediaImage == null) {
                        image.close()
                        return@setAnalyzer
                    }
                    val input = com.google.mlkit.vision.common.InputImage.fromMediaImage(mediaImage, image.imageInfo.rotationDegrees)
                    scanner.process(input)
                        .addOnSuccessListener(mainExecutor) { codes ->
                            if (!disposed.get()) {
                                codes.firstOrNull { it.format == Barcode.FORMAT_QR_CODE && !it.rawValue.isNullOrBlank() }
                                    ?.rawValue?.let { currentOnCode(it) }
                            }
                        }
                        .addOnCompleteListener { image.close() }
                }
                provider.unbindAll()
                provider.bindToLifecycle(lifecycleOwner, CameraSelector.DEFAULT_BACK_CAMERA, preview, analysis)
            } catch (_: Exception) {
                currentOnUnavailable()
            }
        }
        cameraProvider.addListener(listener, mainExecutor)
        onDispose {
            disposeAnalyzer(disposed, analyzerExecutor, { boundAnalysis?.clearAnalyzer() }, {
                if (cameraProvider.isDone) {
                    try { cameraProvider.get().unbindAll() } catch (_: Exception) {}
                }
            }) { scanner.close() }
        }
    }

    AndroidView(
        factory = { previewView },
        modifier = modifier.testTag("qr-viewfinder"),
    )
}

internal fun disposeAnalyzer(
    disposed: AtomicBoolean,
    executor: ExecutorService,
    clearAnalyzer: () -> Unit,
    unbind: () -> Unit,
    closeScanner: () -> Unit,
) {
    disposed.set(true)
    clearAnalyzer()
    unbind()
    try {
        executor.execute { try { closeScanner() } catch (_: Exception) {} }
    } catch (_: RejectedExecutionException) {
        try { closeScanner() } catch (_: Exception) {}
    }
    executor.shutdown()
}
