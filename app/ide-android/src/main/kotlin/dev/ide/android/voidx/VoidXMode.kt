package dev.ide.android.voidx

import android.util.Log
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleOwner
import dev.ide.ui.ext.ViewModeContext
import kotlinx.coroutines.delay

/** Phase 4c Bug C: status-snapshot polling cadence for the soft-keyboard pump (ms). */
private const val IME_POLL_MS = 150L

/**
 * Compose shell for VoidX mode inside CodeAssist's editor (Phase 4b).
 *
 * Now that the original VoidXStudio egui interface is interactive (Phase 4a: Android touches flow
 * into `egui::RawInput`), this shell provides ONLY what CodeAssist must supply:
 *
 * - native library initialization ([VoidXService.ensureInitialized]);
 * - opening the file being edited as the VoidX document ([VoidXService.activateFile]);
 * - the [VoidXSurfaceView] lifecycle (attach/detach of the `ANativeWindow` per surface);
 * - pause/resume of the render thread;
 * - the "native engine unavailable" notice for ABI/load failures.
 *
 * ALL editing UI — toolbar, tool flyouts, menus, tab bar, layers, properties, canvas gestures —
 * is VoidXStudio's own egui interface inside the SurfaceView. The provisional Compose chrome from
 * the U1.1 prototype was removed in Phase 4b: the duplicated tool top bar (Move/Hand/+Rect/
 * +Circle/Undo/Fit chips), the placeholder layers and inspector panels, and the telemetry HUD
 * (the "doc=… · nodes=… · frames=… · ms" overlay). Session status remains available
 * programmatically through [VoidXService.status] (used by the unavailable notice) and
 * `voidx.status` over JNI.
 *
 * The session lives in the process-scoped singleton [VoidXService]: recompositions and view-mode
 * transitions (Code -> VoidX -> Preview/Split -> VoidX) neither recreate it nor detach its
 * surface; only the SurfaceView lifecycle attaches/detaches the `ANativeWindow`.
 */
@Composable
fun VoidXMode(context: ViewModeContext) {
    val androidContext = LocalContext.current
    val ready = remember(androidContext) { VoidXService.ensureInitialized(androidContext) }
    val status = VoidXService.status

    LaunchedEffect(ready, context.filePath) {
        if (ready) {
            VoidXService.activateFile(context.filePath, context.text)
        }
    }

    // Phase 4c Bug C + Phase 4d Incremento B: while the visual editor is on screen, poll the
    // status snapshot so (a) the soft keyboard follows egui's IME request and (b) a renderer-side
    // surface failure (`surfaceError`: caught panic / exhausted recovery) triggers a re-attach of
    // the still-valid SurfaceHolder surface. Model 2 holds: the render thread never calls JNI —
    // it publishes flags in the snapshot and this loop acts on the main thread. 150 ms keeps both
    // in step with negligible overhead (the recovery pump adds its own 1→8 s backoff).
    LaunchedEffect(ready) {
        if (!ready) return@LaunchedEffect
        while (true) {
            VoidXService.pumpIme()
            VoidXService.pumpSurfaceRecovery()
            delay(IME_POLL_MS)
        }
    }

    val lifecycleOwner = androidContext as? LifecycleOwner
    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                // Phase 4d Incremento A: the activity lifecycle is now ONE of two pause sources;
                // the persistent-host coverage is the other (see setHostCovered below). The
                // service pauses the render thread when either holds.
                Lifecycle.Event.ON_PAUSE -> VoidXService.setLifecyclePaused(true)
                Lifecycle.Event.ON_RESUME -> VoidXService.setLifecyclePaused(false)
                else -> Unit
            }
        }
        lifecycleOwner?.lifecycle?.addObserver(observer)
        onDispose {
            lifecycleOwner?.lifecycle?.removeObserver(observer)
            VoidXService.setLifecyclePaused(false)
            VoidXService.setHostCovered(false)
        }
    }

    // Phase 4d Incremento A (persistent host): while the editor shows another mode, this pane
    // stays COMPOSED but covered by that mode's opaque surface. Report the coverage so the
    // service pauses the render thread (no invisible GPU work, keyboard released, pumps idle);
    // uncovering resumes it. The SurfaceView is never detached across mode switches — its
    // surface survives, which is what eliminates the blue-screen bug.
    // (LaunchedEffect, idempotent + instrumented: setHostCovered early-returns on unchanged
    // state; a LaunchedEffect avoids DisposableEffect's DisposableEffectResult contract.)
    LaunchedEffect(context.hostCovered, context.filePath) {
        VoidXService.setHostCovered(context.hostCovered)
        Log.i("VoidXNative", "voidx host: covered=${context.hostCovered} file=${context.filePath}")
    }

    Box(modifier = Modifier.fillMaxSize().background(Color(0xFF141720))) {
        CanvasZone(ready = ready, status = status)
    }
}

/** Canvas zone: Vulkan SurfaceView when ready, unavailable notice otherwise. */
@Composable
private fun CanvasZone(
    ready: Boolean,
    status: VoidXSessionStatus,
) {
    if (!ready) {
        Box(
            modifier = Modifier.fillMaxSize(),
            contentAlignment = Alignment.Center,
        ) {
            VoidXUnavailableNotice(
                loadStatus = status.loadStatus,
                error = status.error,
            )
        }
    } else {
        AndroidView(
            modifier = Modifier.fillMaxSize(),
            factory = { ctx -> VoidXSurfaceView(ctx, VoidXService).also { VoidXService.attachView(it) } },
            // releaseView hides the keyboard, forgets the view (Bug A ownership guard) and
            // detaches the surface — in that order, on mode exit or view disposal.
            onRelease = { view -> VoidXService.releaseView(view) },
        )
    }
}

@Composable
private fun VoidXUnavailableNotice(
    loadStatus: VoidXJni.LoadStatus,
    error: String?,
    modifier: Modifier = Modifier,
) {
    val detail = when (loadStatus) {
        is VoidXJni.LoadStatus.UnsupportedAbi ->
            "This PoC ships libvoidx.so for ${VoidXJni.REQUIRED_ABI} only. Device ABIs: ${loadStatus.deviceAbis.joinToString()}."
        is VoidXJni.LoadStatus.MissingBinary ->
            "libvoidx.so was not found in ${loadStatus.nativeLibraryDir}."
        is VoidXJni.LoadStatus.LoadFailed ->
            "Failed to load libvoidx.so: ${loadStatus.message}."
        else -> error ?: "VoidX native library is not loaded."
    }
    Surface(
        modifier = modifier.padding(24.dp),
        shape = RoundedCornerShape(12.dp),
        color = Color(0xFF1E222D),
    ) {
        Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(
                text = "VoidX Native Engine Unavailable",
                style = MaterialTheme.typography.titleSmall,
                color = Color(0xFFF2F5FA),
            )
            Text(
                text = detail,
                style = MaterialTheme.typography.bodySmall,
                color = Color(0xFF9FB0CE),
            )
        }
    }
}