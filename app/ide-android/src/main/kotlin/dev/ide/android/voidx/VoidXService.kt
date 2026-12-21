package dev.ide.android.voidx

import android.content.Context
import android.content.res.Configuration
import android.os.SystemClock
import android.util.Log
import android.view.Surface
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import org.json.JSONObject
import java.io.File

data class VoidXSessionStatus(
    val loadStatus: VoidXJni.LoadStatus = VoidXJni.LoadStatus.NotLoaded,
    val initialized: Boolean = false,
    val activeFile: String? = null,
    val documentName: String = "",
    val docUid: Long = 0L,
    val nodeCount: Int = 0,
    val selectionCount: Int = 0,
    val tool: String = "move",
    val zoom: Double = 1.0,
    val cx: Double = 0.0,
    val cy: Double = 0.0,
    val undoDepth: Int = 0,
    val documentsOpen: Int = 0,
    val frameCount: Long = 0L,
    val lastRenderMs: Double = 0.0,
    val lastWork: String = "",
    val adapterName: String? = null,
    val backendName: String? = null,
    val surfaceFormat: String? = null,
    val hasSurface: Boolean = false,
    val paused: Boolean = false,
    val error: String? = null,
    /** Phase 4c Bug C: egui's focused text edit wants the soft keyboard this frame. */
    val imeRequested: Boolean = false,
    /**
     * Phase 4d Incremento B: the render thread hit a fatal surface event (caught panic or
     * exhausted in-place recovery). The pump re-attaches the still-valid SurfaceHolder surface.
     */
    val surfaceError: Boolean = false,
)

/**
 * Phase 4a transition switch for the touch input route.
 *
 * [EguiRaw] (default): raw MotionEvent samples go through [VoidXService.sendInput] to the render
 * thread, which feeds them to egui — the original VoidXStudio route (widgets + canvas gestures,
 * including two-finger pan/zoom, double tap, long-press and pen pressure).
 *
 * [LegacySemantic]: the pre-4a route (Kotlin gesture arbitration → `sendPointer` → engine). Kept
 * intact as a one-line rollback in case device validation finds a regression; the two routes are
 * mutually exclusive at runtime, so a gesture can never reach the engine twice. Once device
 * evidence proves parity, a later authorized increment removes the legacy route entirely.
 */
enum class InputRoute {
    EguiRaw,
    LegacySemantic,
}

/**
 * Process-scoped service owning the persistent Rust `SessionHost`.
 *
 * Survives Compose recompositions and editor view-mode transitions (`Code -> VoidX -> Preview ->
 * Split -> VoidX`) while detaching/reattaching `ANativeWindow` cleanly per `SurfaceView` lifecycle.
 */
object VoidXService {
    private val lock = Any()

    @Volatile
    private var sessionHandle: Long = 0L

    /**
     * The `VoidXSurfaceView` that currently owns the native surface (Phase 4c, Bug A).
     *
     * Compose disposes the previous view asynchronously when the editor switches modes: the new
     * view's `surfaceCreated` → attach can run BEFORE the old view's `surfaceDestroyed` /
     * `onRelease` → detach. Without ownership, that late detach killed the NEW view's surface —
     * the visual editor then rendered nothing (bare background) until an app minimize/restore
     * forced a full surface cycle. A detach from a non-owner is a no-op.
     */
    @Volatile
    private var surfaceOwner: Any? = null

    /** Active touch input route (Phase 4a). Default: the original egui route. */
    @Volatile
    var inputRoute: InputRoute = InputRoute.EguiRaw

    /** The night mode last reported to the native side ([syncNightMode]), for change detection. */
    @Volatile
    private var lastNightMode: Boolean? = null

    var status by mutableStateOf(VoidXSessionStatus())
        private set

    fun ensureInitialized(context: Context): Boolean {
        if (sessionHandle != 0L) {
            syncNightMode(context)
            return true
        }
        synchronized(lock) {
            if (sessionHandle != 0L) return true
            val load = VoidXJni.ensureLoaded(context.applicationContext)
            if (load !is VoidXJni.LoadStatus.Loaded) {
                status = status.copy(loadStatus = load, initialized = false)
                return false
            }
            val dataDir = File(context.applicationContext.filesDir, "voidx").apply { mkdirs() }.absolutePath
            val handle = VoidXJni.nativeInit(dataDir)
            if (handle == 0L) {
                status = status.copy(
                    loadStatus = load,
                    initialized = false,
                    error = "VoidXJni.nativeInit returned null handle",
                )
                return false
            }
            sessionHandle = handle
            status = status.copy(loadStatus = load, initialized = true, error = null)
        }
        syncNightMode(context)
        refreshStatus()
        return true
    }

    /**
     * Reports Android's night mode to the native side so a "system" theme in the visual editor
     * follows it (the default theme is dark; this is the fallback for an explicit "system"
     * choice). Called after init and on every [ensureInitialized] pass — the Compose side calls
     * that per composition — so a night-mode change lands on the next frame even without an
     * activity recreation; the JNI call only goes out when the value changed.
     */
    private fun syncNightMode(context: Context) {
        val handle = sessionHandle
        if (handle == 0L) return
        val config = context.resources.configuration
        val night = (config.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
        if (lastNightMode == night) return
        lastNightMode = night
        VoidXJni.nativeSetNightMode(handle, night)
    }

    fun activateFile(filePath: String, text: String?) {
        if (sessionHandle == 0L) return
        val params = JSONObject()
            .put("path", filePath)
            .put("text", text ?: "")
            .toString()
        execute("voidx.setActiveFile", params)
    }

    fun attachSurface(owner: Any, surface: Surface, width: Int, height: Int, density: Float): Boolean {
        val handle = sessionHandle
        if (handle == 0L || width <= 0 || height <= 0) return false
        val ok = VoidXJni.nativeAttachSurface(handle, surface, width, height, density)
        if (ok) {
            surfaceOwner = owner
        }
        refreshStatus()
        return ok
    }

    fun resizeSurface(width: Int, height: Int, density: Float) {
        val handle = sessionHandle
        if (handle == 0L || width <= 0 || height <= 0) return
        VoidXJni.nativeResize(handle, width, height, density)
        refreshStatus()
    }

    /**
     * Detaches the native surface — but ONLY if [owner] is the view that currently owns it.
     * A late detach from a superseded SurfaceView (mode switch race, Bug A) is ignored so it
     * cannot destroy the surface a newer view already attached.
     */
    fun detachSurface(owner: Any) {
        if (surfaceOwner !== owner) return
        surfaceOwner = null
        val handle = sessionHandle
        if (handle == 0L) return
        VoidXJni.nativeDetachSurface(handle)
        status = status.copy(hasSurface = false)
    }

    /**
     * Native-level pause (JNI + status mirror). Phase 4d Incremento A: callers use
     * [setLifecyclePaused]/[setHostCovered]; this stays the single choke point that reaches the
     * render thread.
     */
    fun setPaused(paused: Boolean) {
        val handle = sessionHandle
        if (handle == 0L) return
        VoidXJni.nativeSetPaused(handle, paused)
        status = status.copy(paused = paused)
    }

    /** Phase 4d Incremento A: activity-lifecycle pause source. */
    fun setLifecyclePaused(paused: Boolean) {
        lifecyclePaused = paused
        applyPauseState()
    }

    /**
     * Phase 4d Incremento A: persistent-host coverage source. While covered (another editor mode
     * is on screen), the render thread stays paused: the SurfaceView's surface PERSISTS (never
     * detached across mode switches — the blue-screen fix), but no frames are produced, the soft
     * keyboard belongs to the covering mode, and the pumps idle. Uncovering resumes everything.
     */
    fun setHostCovered(covered: Boolean) {
        if (hostCovered == covered) return
        hostCovered = covered
        Log.i("VoidXNative", "voidx: host covered=$covered -> ${if (covered) "pausing render" else "resuming render"}")
        applyPauseState()
    }

    /** The render thread is paused when EITHER source holds. */
    private fun applyPauseState() {
        setPaused(lifecyclePaused || hostCovered)
        if (hostCovered) {
            // A covered host must not own the keyboard.
            surfaceView?.setImeEditing(false)
        }
    }

    fun sendPointer(
        action: Int,
        x: Float,
        y: Float,
        dx: Float = 0f,
        dy: Float = 0f,
        scaleFactor: Float = 1f,
    ) {
        val handle = sessionHandle
        if (handle == 0L) return
        VoidXJni.nativePointer(handle, action, x, y, dx, dy, scaleFactor)
        if (action == VoidXJni.POINTER_UP ||
            action == VoidXJni.POINTER_DOUBLE_TAP ||
            action == VoidXJni.POINTER_PAN_ZOOM
        ) {
            refreshStatus()
        }
    }

    /**
     * Phase 4a: forward one raw touch sample to the render thread (converted to egui events
     * there). Mirrors [sendPointer]'s status refresh: after a finger lifts or is cancelled, the
     * Compose HUD/top bar re-sync with the session snapshot on the next read.
     */
    fun sendInput(
        phase: Int,
        pointerId: Int,
        x: Float,
        y: Float,
        pressure: Float,
        emulate: Boolean,
    ) {
        val handle = sessionHandle
        if (handle == 0L) return
        VoidXJni.nativeInput(handle, phase, pointerId, x, y, pressure, emulate)
        if (phase == VoidXJni.INPUT_PHASE_END || phase == VoidXJni.INPUT_PHASE_CANCEL) {
            refreshStatus()
        }
    }

    /**
     * Phase 4c Bug C: forward one IME record (from the SurfaceView's `InputConnection`) to the
     * render thread, which converts it to egui IME/Key events. Fire-and-forget; egui repaints on
     * its own after the edit changes (its repaint callback wakes the loop).
     */
    fun sendIme(kind: Int, text: String = "", before: Int = 0, after: Int = 0) {
        val handle = sessionHandle
        if (handle == 0L) return
        VoidXJni.nativeIme(handle, kind, text, before, after)
    }

    fun execute(command: String, paramsJson: String = "{}"): Boolean {
        val handle = sessionHandle
        if (handle == 0L) return false
        val raw = VoidXJni.nativeExecute(handle, command, paramsJson)
        return applyResponse(raw)
    }

    /**
     * The live [VoidXSurfaceView] while the visual editor mode is on screen (Phase 4c Bug C).
     * egui reports its keyboard need through the status snapshot (`imeRequested`); the render
     * thread never calls JNI, so the Kotlin side polls that snapshot ([pumpIme]) and drives
     * Android's `InputMethodManager`. Main thread only.
     */
    @Volatile
    private var surfaceView: VoidXSurfaceView? = null

    // ---- Phase 4d Incremento A: the two pause sources of the render thread ----
    /** Activity lifecycle paused (VoidXMode's ON_PAUSE/ON_RESUME observer). */
    @Volatile
    private var lifecyclePaused = false

    /**
     * The VoidX pane is composed but COVERED by another editor mode's surface (persistent host).
     * The surface itself stays alive — that is the point of the host — but the render thread is
     * paused so the covered pane consumes no GPU/CPU work and owns no keyboard.
     */
    @Volatile
    private var hostCovered = false

    fun attachView(view: VoidXSurfaceView) {
        surfaceView = view
    }

    /** Mode exit / view disposal: hide the keyboard, forget the view, detach the surface. */
    fun releaseView(view: VoidXSurfaceView) {
        if (surfaceView === view) {
            surfaceView = null
            view.setImeEditing(false)
        }
        view.detach()
    }

    /**
     * Sync the soft keyboard with egui's IME request. Called on a ~150 ms cadence while the VoidX
     * mode is composed ([VoidXMode]); [refreshStatus] picks up the newest rendered frame's
     * snapshot, so the keyboard follows the editor within one poll even if the tap frame had not
     * published yet when the touch ended.
     */
    fun pumpIme() {
        // Phase 4d Incremento A: while the host is covered, the keyboard belongs to the active
        // editor mode — never show the VoidX one.
        if (hostCovered) return
        refreshStatus()
        val view = surfaceView ?: return
        val want = status.imeRequested
        if (want != view.imeEditing) {
            view.setImeEditing(want)
        }
    }

    @Volatile
    private var lastRecoveryAttemptMs = 0L

    @Volatile
    private var recoveryBackoffMs = 1_000L

    /**
     * Phase 4d Incremento B: renderer-side surface-failure recovery. The render thread sets
     * `surfaceError` when a caught panic invalidated the surface or the in-place recovery was
     * exhausted; the pump (main thread, same ~150 ms cadence as [pumpIme]) re-attaches the
     * still-valid SurfaceHolder surface. Exponential backoff (1 s doubling to 8 s) so a stuck
     * render thread can never turn the pump into a jank loop — [attachSurface] has its own
     * bounded ACK timeout, and the main thread never blocks indefinitely on the renderer.
     */
    fun pumpSurfaceRecovery() {
        if (!status.surfaceError) {
            recoveryBackoffMs = 1_000L
            return
        }
        // Phase 4d Incremento A: defer healing while covered — recoverHostSurface runs a bounded
        // synchronous attach on the main thread, and the user is working in the covering mode.
        // The failure heals on uncover (the pump resumes with this increment).
        if (hostCovered) return
        val view = surfaceView ?: return
        // The host still holds a surface: its in-place recovery (try_recover) is running.
        if (status.hasSurface) return
        val now = SystemClock.elapsedRealtime()
        if (now - lastRecoveryAttemptMs < recoveryBackoffMs) return
        lastRecoveryAttemptMs = now
        recoveryBackoffMs = (recoveryBackoffMs * 2).coerceAtMost(8_000L)
        Log.w("VoidXNative", "pumpSurfaceRecovery: re-attaching surface after renderer failure (backoff ${recoveryBackoffMs} ms)")
        view.recoverHostSurface()
    }

    fun refreshStatus() {
        val handle = sessionHandle
        if (handle == 0L) return
        val raw = VoidXJni.nativeExecute(handle, "voidx.status", "{}")
        applyResponse(raw)
    }

    fun shutdown() {
        synchronized(lock) {
            val handle = sessionHandle
            if (handle != 0L) {
                sessionHandle = 0L
                VoidXJni.nativeDestroy(handle)
            }
            status = VoidXSessionStatus(loadStatus = VoidXJni.currentStatus())
        }
    }

    private fun applyResponse(raw: String): Boolean {
        if (raw.isBlank()) return false
        return runCatching {
            val root = JSONObject(raw)
            val ok = root.optBoolean("ok", false)
            if (!ok) {
                val err = root.optString("error", "Unknown VoidX error")
                status = status.copy(error = err)
                return false
            }
            val data = root.optJSONObject("data") ?: return true
            val snapshot = data.optJSONObject("status") ?: data
            val selArray = snapshot.optJSONArray("selection")
            status = status.copy(
                initialized = true,
                activeFile = snapshot.optString("activeFile", status.activeFile ?: "").takeIf { it.isNotEmpty() },
                documentName = snapshot.optString("document", status.documentName),
                docUid = snapshot.optLong("docUid", status.docUid),
                nodeCount = snapshot.optInt("nodeCount", status.nodeCount),
                selectionCount = selArray?.length() ?: status.selectionCount,
                tool = snapshot.optString("tool", status.tool),
                zoom = snapshot.optDouble("zoom", status.zoom),
                cx = snapshot.optDouble("cx", status.cx),
                cy = snapshot.optDouble("cy", status.cy),
                undoDepth = snapshot.optInt("undo", status.undoDepth),
                documentsOpen = snapshot.optInt("documents", status.documentsOpen),
                frameCount = snapshot.optLong("frameCount", status.frameCount),
                lastRenderMs = snapshot.optDouble("lastRenderMs", status.lastRenderMs),
                lastWork = snapshot.optString("lastWork", status.lastWork),
                adapterName = snapshot.optString("adapterName", "").takeIf { it.isNotEmpty() },
                backendName = snapshot.optString("backendName", "").takeIf { it.isNotEmpty() },
                surfaceFormat = snapshot.optString("surfaceFormat", "").takeIf { it.isNotEmpty() },
                hasSurface = snapshot.optBoolean("hasSurface", status.hasSurface),
                paused = snapshot.optBoolean("paused", status.paused),
                error = snapshot.optString("lastError", "").takeIf { it.isNotEmpty() },
                imeRequested = snapshot.optBoolean("imeRequested", status.imeRequested),
                surfaceError = snapshot.optBoolean("surfaceError", status.surfaceError),
            )
            true
        }.getOrElse {
            status = status.copy(error = it.message)
            false
        }
    }
}
