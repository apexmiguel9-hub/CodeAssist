package dev.ide.android.voidx

import android.annotation.SuppressLint
import android.content.Context
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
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

    private val density: Float
        get() = resources.displayMetrics.density.coerceAtLeast(1f)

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
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        val w = width
        val h = height
        if (w > 0 && h > 0 && !surfaceAttached) {
            surfaceAttached = service.attachSurface(this, holder.surface, w, h, density)
        }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        if (width <= 0 || height <= 0) return
        if (!surfaceAttached) {
            surfaceAttached = service.attachSurface(this, holder.surface, width, height, density)
        } else {
            service.resizeSurface(width, height, density)
        }
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        detach()
    }

    fun detach() {
        if (surfaceAttached) {
            surfaceAttached = false
            service.detachSurface(this)
        }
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
