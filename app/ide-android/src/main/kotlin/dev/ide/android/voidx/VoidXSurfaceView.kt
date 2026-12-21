package dev.ide.android.voidx

import android.annotation.SuppressLint
import android.content.Context
import android.os.SystemClock
import android.text.InputType
import android.util.Log
import android.view.GestureDetector
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import kotlin.math.hypot

/**
 * Android `SurfaceView` backed by a native Vulkan `wgpu::Surface` inside `libvoidx.so`.
 *
 * Guarantees synchronous `ANativeWindow` detachment inside [surfaceDestroyed] and [detach]
 * before Android invalidates the underlying buffer queue.
 */
@SuppressLint("ViewConstructor")
class VoidXSurfaceView(
    context: Context,
    private val service: VoidXService,
) : SurfaceView(context), SurfaceHolder.Callback {

    private enum class TouchMode { NONE, SINGLE, MULTI }

    private var surfaceAttached = false
    private var touchMode = TouchMode.NONE
    private var activePointerId = MotionEvent.INVALID_POINTER_ID
    private var prevFocalX = 0f
    private var prevFocalY = 0f
    private var prevSpan = 0f

    // Phase 4a raw-route state (only used while `InputRoute.EguiRaw` is active).
    /** pointerId → last (x, y) sent as INPUT_PHASE_MOVE, to dedup stationary fingers. */
    private val lastSentPositions = HashMap<Int, Pair<Float, Float>>()

    /** The finger emulating the mouse pointer (first one down, egui-winit parity), if any. */
    private var emulatedPointerId: Int? = null

    /**
     * Phase 4c Bug C: true while egui's focused text edit wants the soft keyboard (driven by
     * [VoidXService.pumpIme] on the main thread). While true this view acts as Android's text
     * editor: focusable, `onCheckIsTextEditor`, and serving a [VoidXInputConnection].
     */
    @Volatile
    var imeEditing: Boolean = false
        private set

    private val density: Float
        get() = resources.displayMetrics.density.coerceAtLeast(1f)

    /**
     * Phase 4d Incremento A instrumentation: stable per-instance tag for the lifecycle logs, so
     * logcat shows exactly which view instance went through attach/detach/surface callbacks and
     * whether a surface ever arrived for it (the blue-screen bug's distinguishing signatures).
     */
    private val viewTag: String = "SV" + Integer.toHexString(System.identityHashCode(this))

    private val gestureDetector = GestureDetector(
        context,
        object : GestureDetector.SimpleOnGestureListener() {
            override fun onDoubleTap(e: MotionEvent): Boolean {
                if (touchMode != TouchMode.MULTI) {
                    service.sendPointer(VoidXJni.POINTER_DOUBLE_TAP, e.x, e.y)
                }
                return true
            }
        },
    )

    init {
        holder.addCallback(this)
        // Phase 4c Bug C: the soft keyboard needs a focusable view to attach its InputConnection
        // to. Focusable does not affect touch delivery (onTouchEvent keeps receiving events).
        isFocusable = true
        isFocusableInTouchMode = true
    }

    /**
     * Phase 4c Bug C: turn the soft keyboard on/off following egui's IME request (the egui-winit
     * equivalent: focus the editor view, `showSoftInput`, and feed keystrokes back through the
     * `InputConnection`). Main thread only; called by [VoidXService.pumpIme].
     */
    fun setImeEditing(active: Boolean) {
        if (imeEditing == active) return
        imeEditing = active
        Log.i("VoidXNative", "imeEditing=$active (egui text edit ${if (active) "wants" else "released"} the keyboard)")
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager ?: return
        if (active) {
            requestFocus()
            imm.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT)
        } else {
            imm.hideSoftInputFromWindow(windowToken, 0)
            clearFocus()
            inputConnection = null
        }
    }

    override fun onCheckIsTextEditor(): Boolean = imeEditing

    /**
     * The editor's input connection, reused while it keeps the keyboard. Android may call
     * [onCreateInputConnection] again during the IME animation (a resize or a focus change while
     * `WindowInsets.ime` animates); handing back the same connection keeps the IME's composing
     * state — and the keyboard — from resetting, which was the flicker. Cleared when editing
     * stops, so the next editing session starts from a fresh connection.
     */
    private var inputConnection: VoidXInputConnection? = null

    override fun onCreateInputConnection(outAttrs: EditorInfo?): InputConnection? {
        if (!imeEditing) {
            inputConnection = null
            return super.onCreateInputConnection(outAttrs)
        }
        // The IME reads this contract to decide how to type: without a text inputType Gboard
        // treats the SurfaceView as a non-text field and its composing flow degrades (measured:
        // the default keyboard composed nothing while Unexpected Keyboard — a direct committer —
        // and the translators' commitText did arrive). The standalone app proved the contract
        // matters: its NativeActivity path always had a proper text EditorInfo.
        outAttrs?.let { attrs ->
            attrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
            attrs.imeOptions = EditorInfo.IME_ACTION_NONE
        }
        return inputConnection ?: VoidXInputConnection(this, service).also { inputConnection = it }
    }

    /**
     * Phase 4c Bug C: forwards the Android composing contract to the render thread, which maps it
     * to egui events (see `voidx/crates/voidx-android/src/input.rs::ime_to_egui_events`):
     * setComposingText → Preedit, commitText → Commit, finishComposingText → Commit (what was
     * being composed REMAINS, as BaseInputConnection's default does — dropping it would lose the
     * word — and the engine's preedit ends with that commit), deleteSurroundingText (+ IME DEL)
     * → DeleteSurrounding, IME ENTER → Key(Enter).
     *
     * Every override also calls `super`, so BaseInputConnection keeps the composing-span state
     * the IME reads back (Gboard's composing flow depends on that contract).
     *
     * Character KeyEvents are forwarded as commits only when they do not duplicate what the IME
     * already handled: keyboards may deliver characters either way (the standalone app's
     * NativeActivity path proved the key-event route works), so a mirrored pair must not type
     * twice — a recent identical commitText suppresses it, and an active composition means the
     * IME is feeding the engine through setComposingText already.
     */
    private class VoidXInputConnection(
        view: View,
        private val service: VoidXService,
    ) : BaseInputConnection(view, false) {
        private var composing: String? = null

        /** The last text the IME committed, for the KeyEvent dedupe below. */
        private var lastCommitText: String? = null
        private var lastCommitMs = 0L

        override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
            composing = null
            val s = text?.toString().orEmpty()
            lastCommitText = s
            lastCommitMs = SystemClock.elapsedRealtime()
            super.commitText(text, newCursorPosition)
            service.sendIme(VoidXJni.IME_COMMIT, s)
            return true
        }

        override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
            composing = text?.toString()
            super.setComposingText(text, newCursorPosition)
            service.sendIme(VoidXJni.IME_PREEDIT, composing.orEmpty())
            return true
        }

        override fun finishComposingText(): Boolean {
            // Android finishes a composition by committing what was being composed.
            composing?.let { service.sendIme(VoidXJni.IME_COMMIT, it) }
            composing = null
            super.finishComposingText()
            return true
        }

        override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
            super.deleteSurroundingText(beforeLength, afterLength)
            service.sendIme(VoidXJni.IME_DELETE, "", beforeLength, afterLength)
            return true
        }

        override fun sendKeyEvent(event: android.view.KeyEvent?): Boolean {
            when (event?.keyCode) {
                KeyEvent.KEYCODE_DEL -> {
                    service.sendIme(VoidXJni.IME_DELETE, "", 1, 0)
                    return true
                }
                KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> {
                    service.sendIme(VoidXJni.IME_ENTER)
                    return true
                }
                else -> {}
            }
            val ev = event ?: return false
            if (ev.action != KeyEvent.ACTION_DOWN) return false
            val cp = ev.unicodeChar
            if (cp <= 0 || Character.isISOControl(cp.toChar())) return false
            // An active composition means the IME feeds the engine through setComposingText;
            // a character KeyEvent now would duplicate it.
            if (composing != null) return false
            val s = String(Character.toChars(cp))
            // A keyboard that mirrors its commitText as a KeyEvent must not type twice.
            val now = SystemClock.elapsedRealtime()
            if (s == lastCommitText && now - lastCommitMs < KEY_EVENT_DEDUPE_MS) return false
            service.sendIme(VoidXJni.IME_COMMIT, s)
            return true
        }

        private companion object {
            /** A mirrored commit/KeyEvent pair lands within milliseconds; 250 ms is generous. */
            const val KEY_EVENT_DEDUPE_MS = 250L
        }
    }

    // ---- Phase 4d Incremento A: lifecycle instrumentation (event-level, never per-frame) ----

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        Log.i("VoidXNative", "[$viewTag] onAttachedToWindow")
    }

    override fun onDetachedFromWindow() {
        Log.i("VoidXNative", "[$viewTag] onDetachedFromWindow")
        super.onDetachedFromWindow()
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        val w = width
        val h = height
        Log.i("VoidXNative", "[$viewTag] surfaceCreated ${w}x$h")
        if (w > 0 && h > 0 && !surfaceAttached) {
            surfaceAttached = service.attachSurface(this, holder.surface, w, h, density)
            Log.i("VoidXNative", "[$viewTag] initial attach ${if (surfaceAttached) "ok" else "FAILED"}")
        }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        if (width <= 0 || height <= 0) return
        Log.i("VoidXNative", "[$viewTag] surfaceChanged ${width}x${height}")
        if (!surfaceAttached) {
            surfaceAttached = service.attachSurface(this, holder.surface, width, height, density)
            Log.i("VoidXNative", "[$viewTag] late attach ${if (surfaceAttached) "ok" else "FAILED"}")
        } else {
            service.resizeSurface(width, height, density)
        }
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        Log.i("VoidXNative", "[$viewTag] surfaceDestroyed")
        detach()
    }

    fun detach() {
        if (surfaceAttached) {
            Log.i("VoidXNative", "[$viewTag] detach() -> nativeDetachSurface")
            surfaceAttached = false
            service.detachSurface(this)
        }
    }

    /**
     * Phase 4d Incremento B: rebuild the host surface after a renderer-side failure (status
     * `surfaceError`: a caught panic or an exhausted in-place recovery dropped the native side).
     * The SurfaceHolder surface is still valid — only the native Vulkan surface was dropped.
     * Runs on the main thread from the [VoidXMode] pump, under the service's bounded backoff.
     */
    fun recoverHostSurface() {
        val s = holder.surface ?: return
        if (width <= 0 || height <= 0) return
        service.detachSurface(this)
        surfaceAttached = service.attachSurface(this, s, width, height, density)
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (VoidXService.inputRoute == InputRoute.EguiRaw) {
            handleRawEguiEvent(event)
            return true
        }
        handleLegacySemanticEvent(event)
        return true
    }

    /**
     * Phase 4a: raw touch → JNI → egui events on the render thread — the original VoidXStudio
     * route. Replicates egui-winit's touch model (see `voidx/crates/voidx-android/src/input.rs`):
     * every finger emits a touch record, and the first finger down also emulates the mouse
     * pointer (press / move / release + gone) so egui widgets (toolbar, tabs, panels) and canvas
     * gestures (two-finger pan/zoom, double tap, long-press, pen pressure) behave exactly as in
     * the standalone app.
     *
     * The legacy semantic arbitration below stays untouched as a rollback (`InputRoute`); exactly
     * one route is active at a time, so a gesture can never reach the engine twice.
     */
    private fun handleRawEguiEvent(event: MotionEvent) {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                parent?.requestDisallowInterceptTouchEvent(true)
                lastSentPositions.clear()
                val id = event.getPointerId(event.actionIndex)
                emulatedPointerId = id
                sendRaw(event, event.actionIndex, id, VoidXJni.INPUT_PHASE_START, emulate = true)
            }

            MotionEvent.ACTION_POINTER_DOWN -> {
                val id = event.getPointerId(event.actionIndex)
                // egui-winit parity: only the first finger down emulates the pointer; later
                // fingers stay free for two-finger gestures (`gestos_tactiles` / MultiTouchInfo).
                if (emulatedPointerId == null) emulatedPointerId = id
                sendRaw(event, event.actionIndex, id, VoidXJni.INPUT_PHASE_START, emulate = emulatedPointerId == id)
            }

            MotionEvent.ACTION_MOVE -> {
                for (i in 0 until event.pointerCount) {
                    val id = event.getPointerId(i)
                    val x = event.getX(i)
                    val y = event.getY(i)
                    // Dedup: a finger that did not move emits nothing (winit parity, and the
                    // long-press/double-tap detectors count touch events per frame).
                    val last = lastSentPositions[id]
                    if (last == null || last.first != x || last.second != y) {
                        lastSentPositions[id] = x to y
                        sendRaw(event, i, id, VoidXJni.INPUT_PHASE_MOVE, emulate = id == emulatedPointerId)
                    }
                }
            }

            MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_UP -> {
                val id = event.getPointerId(event.actionIndex)
                val emulate = id == emulatedPointerId
                if (emulate) emulatedPointerId = null
                lastSentPositions.remove(id)
                sendRaw(event, event.actionIndex, id, VoidXJni.INPUT_PHASE_END, emulate)
            }

            MotionEvent.ACTION_CANCEL -> {
                // Every finger is cancelled; the emulated one sends PointerGone without a button
                // release (egui-winit parity — see input.rs).
                for (i in 0 until event.pointerCount) {
                    val id = event.getPointerId(i)
                    sendRaw(event, i, id, VoidXJni.INPUT_PHASE_CANCEL, emulate = id == emulatedPointerId)
                }
                lastSentPositions.clear()
                emulatedPointerId = null
            }
        }
    }

    private fun sendRaw(event: MotionEvent, index: Int, id: Int, phase: Int, emulate: Boolean) {
        service.sendInput(phase, id, event.getX(index), event.getY(index), event.getPressure(index), emulate)
    }

    /** Pre-4a semantic route (rollback via [InputRoute.LegacySemantic]): unchanged behavior. */
    private fun handleLegacySemanticEvent(event: MotionEvent) {
        gestureDetector.onTouchEvent(event)

        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                parent?.requestDisallowInterceptTouchEvent(true)
                touchMode = TouchMode.SINGLE
                activePointerId = event.getPointerId(0)
                service.sendPointer(VoidXJni.POINTER_DOWN, event.x, event.y)
            }

            MotionEvent.ACTION_POINTER_DOWN -> {
                if (event.pointerCount >= 2) {
                    if (touchMode == TouchMode.SINGLE) {
                        service.sendPointer(VoidXJni.POINTER_CANCEL, event.x, event.y)
                    }
                    touchMode = TouchMode.MULTI
                    activePointerId = MotionEvent.INVALID_POINTER_ID
                    captureMultiTouch(event)
                }
            }

            MotionEvent.ACTION_MOVE -> {
                when (touchMode) {
                    TouchMode.MULTI -> if (event.pointerCount >= 2) {
                        val (fx, fy, span) = measureTwoFingers(event)
                        val dx = fx - prevFocalX
                        val dy = fy - prevFocalY
                        val scale = if (prevSpan > 8f && span > 8f) span / prevSpan else 1f
                        prevFocalX = fx
                        prevFocalY = fy
                        prevSpan = span
                        service.sendPointer(
                            VoidXJni.POINTER_PAN_ZOOM,
                            fx,
                            fy,
                            dx,
                            dy,
                            scale,
                        )
                    }

                    TouchMode.SINGLE -> {
                        val idx = event.findPointerIndex(activePointerId)
                        if (idx >= 0) {
                            service.sendPointer(
                                VoidXJni.POINTER_MOVE,
                                event.getX(idx),
                                event.getY(idx),
                            )
                        }
                    }

                    TouchMode.NONE -> Unit
                }
            }

            MotionEvent.ACTION_POINTER_UP -> {
                if (touchMode == TouchMode.MULTI && event.pointerCount - 1 < 2) {
                    // End multi-touch cleanly without emitting a stray single-finger click/drag.
                    touchMode = TouchMode.NONE
                    activePointerId = MotionEvent.INVALID_POINTER_ID
                }
            }

            MotionEvent.ACTION_UP -> {
                if (touchMode == TouchMode.SINGLE) {
                    val idx = event.findPointerIndex(activePointerId).takeIf { it >= 0 } ?: 0
                    service.sendPointer(VoidXJni.POINTER_UP, event.getX(idx), event.getY(idx))
                }
                touchMode = TouchMode.NONE
                activePointerId = MotionEvent.INVALID_POINTER_ID
            }

            MotionEvent.ACTION_CANCEL -> {
                if (touchMode == TouchMode.SINGLE) {
                    service.sendPointer(VoidXJni.POINTER_CANCEL, event.x, event.y)
                }
                touchMode = TouchMode.NONE
                activePointerId = MotionEvent.INVALID_POINTER_ID
            }
        }
    }

    private fun captureMultiTouch(event: MotionEvent) {
        val (fx, fy, span) = measureTwoFingers(event)
        prevFocalX = fx
        prevFocalY = fy
        prevSpan = span
    }

    private fun measureTwoFingers(event: MotionEvent): Triple<Float, Float, Float> {
        val x0 = event.getX(0)
        val y0 = event.getY(0)
        val x1 = event.getX(1)
        val y1 = event.getY(1)
        return Triple(
            (x0 + x1) * 0.5f,
            (y0 + y1) * 0.5f,
            hypot((x1 - x0).toDouble(), (y1 - y0).toDouble()).toFloat(),
        )
    }
}
