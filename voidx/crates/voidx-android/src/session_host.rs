//! Dedicated render thread and synchronized session host — concurrency "Model 2".
//!
//! ALL UI/GPU state lives EXCLUSIVELY on the render thread:
//! `VoidXWorkspace` (owns `FigApp`, which owns the single `Session`) + `egui::Context` +
//! `GpuPresenter`. `SharedState` holds NO `FigApp`, NO `Session` and NO `egui::Context`, so it is
//! `Send + Sync` and can cross into the render thread. JNI (main thread) communicates only through
//! a command queue (`mpsc::Sender<Command>`) and a `Send + Sync` status snapshot
//! (`Arc<Mutex<Value>>`). `FigApp` is `!Send`, so it never leaves the render thread.
//!
//! egui-wgpu is the single presentation path (A1): there is no separate canvas rasterizer path.

use std::any::Any;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use egui::{Context, RawInput};
use egui_wgpu::ScreenDescriptor;
use serde_json::{Value, json};
use voidx_core::engine::PointerKind;
use voidx_render::engine_render::RENDER_STACK;

use crate::input::{ime_to_egui_events, record_to_egui_events, ImeKindSend, InputRecord};
use crate::renderer::{GpuPresenter, OwnedNativeWindow, PresentOutcome, SurfaceState};
use crate::voidx_egui_host::VoidXBackend;
use crate::voidx_workspace::VoidXWorkspace;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerAction {
    Down = 0,
    Move = 1,
    Up = 2,
    Cancel = 3,
    DoubleTap = 4,
    PanZoom = 5,
}

impl PointerAction {
    pub fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::Down),
            1 => Some(Self::Move),
            2 => Some(Self::Up),
            3 => Some(Self::Cancel),
            4 => Some(Self::DoubleTap),
            5 => Some(Self::PanZoom),
            _ => None,
        }
    }
}

/// JNI (main thread) → render thread commands. Every variant is `Send` (strings + `Copy`/float
/// payloads); no `FigApp`/`Session`/`egui::Context` crosses the boundary.
enum Command {
    Execute { command: String, params_json: String },
    Pointer { action: PointerAction, x_px: f32, y_px: f32, dx_px: f32, dy_px: f32, scale_factor: f32 },
    /// Phase 4a: one raw Android touch sample. `Send + Copy`; the render thread converts it to
    /// `egui::Event`s (px → points) and feeds `RawInput::events` before `run_ui`.
    Input { record: InputRecord },
    /// Phase 4c Bug C: one IME record from the Kotlin `InputConnection` (soft keyboard). The
    /// render thread converts it to `egui::Event::Ime`/`Event::Key` and feeds `RawInput::events`
    /// like touch events. `Send` (String + primitives + `Copy` enum).
    Ime { kind: ImeKindSend, text: String, before: u32, after: u32 },
}

enum SurfaceOp {
    Attach { window: OwnedNativeWindow, width: u32, height: u32, ack: mpsc::SyncSender<Result<(), String>> },
    /// Incremento B: fire-and-forget (NO ack) — the main thread must never block on a resize
    /// (that synchronous ACK was the Bug B ANR chain). Consecutive Resizes are coalesced
    /// render-side; the render loop applies the latest dims before its next frame.
    Resize { width: u32, height: u32 },
    Detach { ack: mpsc::SyncSender<()> },
    Shutdown,
}

/// Incremento B (Bug B): bounded wait for render-thread surface ACKs. The main thread must
/// NEVER wait indefinitely: on timeout the op is reported as failed and (for detach) the
/// render thread keeps its ANativeWindow reference until it processes the op (refcounted —
/// no use-after-free window).
const SURFACE_ACK_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct RenderControl {
    pending_ops: Vec<SurfaceOp>,
    dirty: bool,
    paused: bool,
    density: f32,
    shutdown: bool,
}

#[derive(Default, Clone)]
struct RenderTelemetry {
    frame_count: u64,
    last_render_ms: f64,
    last_work: String,
    adapter_name: Option<String>,
    backend_name: Option<String>,
    surface_format: Option<String>,
    has_surface: bool,
    paused: bool,
    last_error: Option<String>,
    /// Incremento B (Bug B): the render thread hit a fatal surface event (caught panic or
    /// exhausted recovery). The Kotlin pump reads it and re-attaches the still-valid
    /// SurfaceHolder surface. Cleared on a successful attach.
    surface_error: bool,
}

/// Shared between JNI (main thread) and the render thread. Contains NO `FigApp`, NO `Session` and
/// NO `egui::Context` — those are render-thread exclusive. All fields are `Send + Sync`, so
/// `Arc<SharedState>` can move into the render thread and be shared with JNI.
struct SharedState {
    control: Mutex<RenderControl>,
    wake: Condvar,
    telemetry: Mutex<RenderTelemetry>,
    /// JNI → render command queue.
    command_tx: mpsc::Sender<Command>,
    /// render → JNI status snapshot (`serde_json::Value` is `Send + Sync`).
    status: Arc<Mutex<Value>>,
}

/// Owns the persistent render thread. `VoidXWorkspace` (FigApp + Session) lives exclusively there.
pub struct SessionHost {
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<()>>,
}

impl SessionHost {
    pub fn new() -> Result<Self, String> {
        let (command_tx, command_rx) = mpsc::channel::<Command>();
        let shared = Arc::new(SharedState {
            control: Mutex::new(RenderControl { density: 1.0, ..Default::default() }),
            wake: Condvar::new(),
            telemetry: Mutex::new(RenderTelemetry::default()),
            command_tx,
            status: Arc::new(Mutex::new(json!({}))),
        });

        let thread_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("voidx-render".to_string())
            .stack_size(RENDER_STACK)
            .spawn(move || render_loop(thread_shared, command_rx))
            .map_err(|e| format!("failed to spawn voidx-render thread: {e}"))?;

        Ok(Self { shared, worker: Some(worker) })
    }

    pub fn attach_surface(
        &self,
        window: OwnedNativeWindow,
        width: u32,
        height: u32,
        density: f32,
    ) -> Result<(), String> {
        let safe_density = if density.is_finite() && density > 0.0 { density } else { 1.0 };
        let w = width.max(1);
        let h = height.max(1);

        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        {
            let mut ctrl = self
                .shared
                .control
                .lock()
                .map_err(|_| "render control poisoned".to_string())?;
            ctrl.density = safe_density;
            ctrl.pending_ops.push(SurfaceOp::Attach { window, width: w, height: h, ack: ack_tx });
            ctrl.dirty = true;
            self.shared.wake.notify_all();
        }

        // Incremento B (Bug B): BOUNDED wait. The old unbounded `recv()` hung the main thread
        // whenever the render thread died or stalled — the ANR chain. On timeout/disconnect we
        // report the failure; the view retries on the next surfaceChanged (or the Kotlin pump).
        let t0 = Instant::now();
        let res = match ack_rx.recv_timeout(SURFACE_ACK_TIMEOUT) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "attach ACK timed out after {} ms (render thread busy or recovering); retry on next surfaceChanged",
                SURFACE_ACK_TIMEOUT.as_millis()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(
                "render thread ack channel closed (thread dead or panicked)".to_string(),
            ),
        };
        log::info!(
            "voidx: attach op {} in {} ms",
            if res.is_ok() { "ok" } else { "FAILED" },
            t0.elapsed().as_millis()
        );
        if let Err(e) = &res {
            log::error!("voidx: attach failed: {e}");
        }
        res
    }

    /// Incremento B (Bug B): FIRE-AND-FORGET. The old synchronous ACK let a slow/failed render
    /// thread block the MAIN thread inside `surfaceChanged` → ANR (keyboard resize storm). The
    /// render loop applies the resize before its next frame; consecutive Resizes coalesce.
    pub fn resize(&self, width: u32, height: u32, density: f32) {
        let safe_density = if density.is_finite() && density > 0.0 { density } else { 1.0 };
        let w = width.max(1);
        let h = height.max(1);

        if let Ok(mut ctrl) = self.shared.control.lock() {
            ctrl.density = safe_density;
            ctrl.pending_ops.push(SurfaceOp::Resize { width: w, height: h });
            ctrl.dirty = true;
            self.shared.wake.notify_all();
        }
    }

    pub fn detach_surface(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if let Ok(mut ctrl) = self.shared.control.lock() {
            ctrl.pending_ops.push(SurfaceOp::Detach { ack: ack_tx });
            self.shared.wake.notify_all();
        } else {
            return;
        }
        // Incremento B (Bug B): bounded wait. On timeout/disconnect we LOG and return — Android
        // may proceed with surface destruction; the render thread still holds its own
        // ANativeWindow reference until it processes the Detach (refcounted: no use-after-free).
        // The resource lifetime order is preserved: request → render thread stops using →
        // release (in the render thread, surface before window) → ack.
        let t0 = Instant::now();
        match ack_rx.recv_timeout(SURFACE_ACK_TIMEOUT) {
            Ok(()) => log::info!("voidx: detach ack ok in {} ms", t0.elapsed().as_millis()),
            Err(mpsc::RecvTimeoutError::Timeout) => log::warn!(
                "voidx: detach ACK timed out after {} ms; the render thread will release the \
                 ANativeWindow when it processes the op (reference held until then)",
                SURFACE_ACK_TIMEOUT.as_millis()
            ),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                log::warn!("voidx: detach ack channel closed (render thread dead?)")
            }
        }
    }

    pub fn set_paused(&self, paused: bool) {
        let mut changed = false;
        if let Ok(mut ctrl) = self.shared.control.lock() {
            changed = ctrl.paused != paused;
            ctrl.paused = paused;
            if !paused {
                ctrl.dirty = true;
            }
            self.shared.wake.notify_all();
        }
        if let Ok(mut tel) = self.shared.telemetry.lock() {
            tel.paused = paused;
        }
        // Phase 4d Incremento A instrumentation: transition-only log (lifecycle + host coverage
        // both funnel here); distinguishes "renderer paused by design" from "renderer stuck".
        if changed {
            log::info!(
                "voidx: render loop {}",
                if paused { "PAUSED" } else { "RESUMED" }
            );
        }
    }

    pub fn request_render(&self) {
        if let Ok(mut ctrl) = self.shared.control.lock() {
            ctrl.dirty = true;
            self.shared.wake.notify_all();
        }
    }

    /// JNI pointer → command queue. The render thread applies it to the session (px→dp conversion
    /// happens there, where the current density is known).
    pub fn pointer(
        &self,
        action: PointerAction,
        x_px: f32,
        y_px: f32,
        dx_px: f32,
        dy_px: f32,
        scale_factor: f32,
    ) {
        let _ = self.shared.command_tx.send(Command::Pointer { action, x_px, y_px, dx_px, dy_px, scale_factor });
        self.request_render();
    }

    /// Phase 4a: JNI touch record → command queue. The render thread converts it to `egui::Event`s
    /// with the current density and feeds `RawInput::events`, so the original VoidXStudio input
    /// code (widgets + canvas gestures) receives touches exactly as egui-winit would deliver them.
    /// Never blocks: fire-and-forget through the same channel as every other command.
    pub fn input(&self, record: InputRecord) {
        let _ = self.shared.command_tx.send(Command::Input { record });
        self.request_render();
    }

    /// Phase 4c Bug C: JNI IME record → command queue. The render thread converts it to
    /// `egui::Event::Ime`/`Key` and feeds `RawInput::events`, so egui's text edits receive the
    /// soft keyboard exactly as egui-winit would deliver it. Never blocks (fire-and-forget).
    pub fn ime(&self, kind: ImeKindSend, text: String, before: u32, after: u32) {
        let _ = self.shared.command_tx.send(Command::Ime { kind, text, before, after });
        self.request_render();
    }

    /// JNI execute. `voidx.status` reads the render-thread snapshot synchronously (fast, no session
    /// access from this thread); other commands are queued (fire-and-forget) and applied on the
    /// render thread. Returns the JSON string Kotlin expects.
    pub fn execute(&self, command: &str, params_json: &str) -> String {
        if command == "voidx.status" {
            let mut data = self
                .shared
                .status
                .lock()
                .map(|s| s.clone())
                .unwrap_or_else(|_| json!({}));
            let tel = self
                .shared
                .telemetry
                .lock()
                .map(|t| t.clone())
                .unwrap_or_default();
            attach_telemetry(&mut data, &tel);
            return json!({ "ok": true, "data": data }).to_string();
        }

        let _ = self
            .shared
            .command_tx
            .send(Command::Execute { command: command.to_string(), params_json: params_json.to_string() });
        self.request_render();
        json!({ "ok": true, "data": { "queued": true } }).to_string()
    }
}

impl Drop for SessionHost {
    fn drop(&mut self) {
        if let Ok(mut ctrl) = self.shared.control.lock() {
            ctrl.shutdown = true;
            ctrl.pending_ops.push(SurfaceOp::Shutdown);
            self.shared.wake.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn attach_telemetry(val: &mut Value, tel: &RenderTelemetry) {
    if let Some(obj) = val.as_object_mut() {
        obj.insert("frameCount".into(), json!(tel.frame_count));
        obj.insert("lastRenderMs".into(), json!(tel.last_render_ms));
        obj.insert("lastWork".into(), json!(tel.last_work));
        obj.insert("adapterName".into(), json!(tel.adapter_name));
        obj.insert("backendName".into(), json!(tel.backend_name));
        obj.insert("surfaceFormat".into(), json!(tel.surface_format));
        obj.insert("hasSurface".into(), json!(tel.has_surface));
        obj.insert("paused".into(), json!(tel.paused));
        obj.insert("lastError".into(), json!(tel.last_error));
        obj.insert("surfaceError".into(), json!(tel.surface_error));
    }
}

/// Incremento B: extract a readable payload from a caught panic (last-resort barrier logs).
fn log_panic_payload(context: &str, payload: &Box<dyn Any + Send>) {
    let msg = payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<non-string panic payload>".to_string());
    log::error!("voidx: PANIC caught in {context} — render thread survives; {msg}");
}

/// Incremento B: collapse consecutive Resize ops (an IME animation burst delivers several
/// surfaceChanged per transition; only the LAST dims matter). Attach/Detach/Shutdown are never
/// coalesced and FIFO order of everything else is preserved.
fn coalesce_resizes(ops: Vec<SurfaceOp>) -> Vec<SurfaceOp> {
    let drop_idx: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(i, op)| {
            matches!(op, SurfaceOp::Resize { .. })
                && ops.get(*i + 1).is_some_and(|n| matches!(n, SurfaceOp::Resize { .. }))
        })
        .map(|(i, _)| i)
        .collect();
    if drop_idx.is_empty() {
        return ops;
    }
    log::info!("voidx: coalesced {} redundant resize op(s)", drop_idx.len());
    ops.into_iter()
        .enumerate()
        .filter(|(i, _)| !drop_idx.contains(i))
        .map(|(_, op)| op)
        .collect()
}

fn render_loop(shared: Arc<SharedState>, mut command_rx: mpsc::Receiver<Command>) {
    let mut presenter = GpuPresenter::new();
    let egui_ctx = Context::default();

    // Defensive: install fonts before the first ui() (figcraft-android does the same to avoid a
    // startup abort when the theme names a font family before fonts are installed).
    figcraft_ui_egui::theme::install_fonts(&egui_ctx, false, 0);

    // VoidXWorkspace (owns FigApp → Session) lives EXCLUSIVELY here, on the render thread.
    let mut workspace = VoidXWorkspace::new(Box::new(VoidXBackend));

    // Repaint callback: wakes the render loop when egui — or a render_worker background thread —
    // requests a repaint (progressive canvas). Captures ONLY the Send+Sync wake mechanism; never
    // the !Send VoidXWorkspace/FigApp/Session/Context.
    let shared_cb = Arc::clone(&shared);
    egui_ctx.set_request_repaint_callback(Box::new(move |_info| {
        if let Ok(mut ctrl) = shared_cb.control.lock() {
            ctrl.dirty = true;
            shared_cb.wake.notify_all();
        }
    }));

    let mut egui_renderer_ready = false;

    // Phase 4a: egui events accumulated from `Command::Input` this frame (converted px → points
    // with the density in effect when the command was drained). Assigned to `RawInput::events`
    // before `run_ui`; cleared on resize/detach, where the pixel coordinates would be stale.
    let mut pending_egui_events: Vec<egui::Event> = Vec::new();

    loop {
        let (ops, should_render, density) = {
            let mut ctrl = match shared.control.lock() {
                Ok(c) => c,
                Err(poisoned) => poisoned.into_inner(),
            };
            while !ctrl.shutdown
                && ctrl.pending_ops.is_empty()
                && !(ctrl.dirty && !ctrl.paused && presenter.has_surface())
            {
                if presenter.recovery_pending() {
                    // Incremento B: surface recovery in flight and nothing else to do — sleep
                    // until the retry deadline (sliced at 250 ms so notifies stay responsive),
                    // then BREAK OUT so the iteration body runs `try_recover`. Without the
                    // explicit break this loop would never exit while recovery is pending.
                    let slice = presenter.recovery_wait_slice();
                    ctrl = match shared.wake.wait_timeout(ctrl, slice) {
                        // wait_timeout returns (MutexGuard, WaitTimeoutResult); the poisoned
                        // guard wraps the same tuple.
                        Ok((c, _result)) => c,
                        Err(poisoned) => poisoned.into_inner().0,
                    };
                    if presenter.recovery_retry_due() {
                        break;
                    }
                    // Early wake (deadline not reached): re-check the while condition; a
                    // notify with real work exits via the condition itself.
                    continue;
                }
                ctrl = match shared.wake.wait(ctrl) {
                    Ok(c) => c,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            let ops = std::mem::take(&mut ctrl.pending_ops);
            let should_render = ctrl.dirty && !ctrl.paused;
            if should_render {
                ctrl.dirty = false;
            }
            (ops, should_render, ctrl.density.max(0.5))
        };

        // Incremento B: collapse consecutive Resizes (an IME animation burst delivers several
        // surfaceChanged per transition; only the last dims matter).
        let ops = coalesce_resizes(ops);

        // Incremento B (Bug B): last-resort barrier — a panic while processing ops must NOT
        // kill the render thread. Ops move into the closure; on panic the unprocessed ops
        // (with their ack senders) drop during the unwind, so the main thread's bounded recv
        // returns Disconnected instead of hanging forever.
        let mut saw_shutdown = false;
        let ops_outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut local_exit = false;
            for op in ops {
                match op {
                    SurfaceOp::Attach { window, width, height, ack } => {
                        let t0 = Instant::now();
                        log::info!("voidx: attach op start {width}x{height}");
                        let res = presenter.attach_surface(window, width, height);
                        match res {
                            Ok(()) => {
                                let d = f64::from(density);
                                workspace.set_viewport_logical(f64::from(width) / d, f64::from(height) / d);
                                if !egui_renderer_ready {
                                    match presenter.init_egui_renderer() {
                                        Ok(()) => egui_renderer_ready = true,
                                        Err(e) => {
                                            log::error!("voidx init_egui_renderer error: {e}");
                                            if let Ok(mut tel) = shared.telemetry.lock() {
                                                tel.last_error = Some(e);
                                            }
                                        }
                                    }
                                }
                                if let Ok(mut tel) = shared.telemetry.lock() {
                                    let (adapter, backend, format) = presenter.info();
                                    tel.adapter_name = adapter.map(str::to_string);
                                    tel.backend_name = backend.map(str::to_string);
                                    tel.surface_format = format.map(str::to_string);
                                    tel.has_surface = true;
                                    tel.last_error = None;
                                    tel.surface_error = false; // successful attach clears the recovery flag
                                }
                            }
                            Err(ref e) => {
                                log::error!("voidx attach_surface error: {e}");
                                if let Ok(mut tel) = shared.telemetry.lock() {
                                    tel.last_error = Some(e.clone());
                                    // Phase 4d Incremento A: with the persistent host, the FIRST
                                    // attach can happen while the pane is covered (code mode) — a
                                    // failure there must arm the Kotlin pump's healing path
                                    // (surfaceError), deferred until the pane is uncovered.
                                    tel.surface_error = true;
                                }
                            }
                        }
                        log::info!(
                            "voidx: attach op {} in {} ms (gen {})",
                            if res.is_ok() { "ok" } else { "FAILED" },
                            t0.elapsed().as_millis(),
                            presenter.surface_gen()
                        );
                        let _ = ack.send(res);
                    }
                    SurfaceOp::Resize { width, height } => {
                        let t0 = Instant::now();
                        let res = presenter.resize(width, height);
                        let d = f64::from(density);
                        workspace.set_viewport_logical(f64::from(width) / d, f64::from(height) / d);
                        // Stale pixel coordinates: drop any queued touch events.
                        pending_egui_events.clear();
                        match res {
                            Ok(()) => {}
                            Err(e) => {
                                // configure failed: surface is Invalid; the recovery step below
                                // retries with backoff. surfaceError is set only on panic or
                                // exhausted recovery (Kotlin re-attach path).
                                log::warn!("voidx: resize op failed: {e}");
                            }
                        }
                        log::debug!("voidx: resize op done in {} ms", t0.elapsed().as_millis());
                    }
                    SurfaceOp::Detach { ack } => {
                        pending_egui_events.clear();
                        presenter.detach_surface();
                        if let Ok(mut tel) = shared.telemetry.lock() {
                            tel.has_surface = false;
                        }
                        log::info!("voidx: detach op done");
                        let _ = ack.send(());
                    }
                    SurfaceOp::Shutdown => {
                        saw_shutdown = true; // BEFORE the risky call, so a panic here still exits
                        presenter.detach_surface();
                        local_exit = true;
                    }
                }
            }
            local_exit
        }));
        let exit = match ops_outcome {
            Ok(local_exit) => local_exit,
            Err(payload) => {
                log_panic_payload("render ops", &payload);
                presenter.invalidate_after_panic();
                if let Ok(mut tel) = shared.telemetry.lock() {
                    tel.has_surface = false;
                    tel.surface_error = true;
                }
                saw_shutdown
            }
        };
        if exit {
            break;
        }

        // Drain JNI commands → workspace (render thread applies them to the session).
        // Incremento B: barrier'd too — a panic inside an engine command must not kill the
        // render thread.
        let cmd_outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            while let Ok(cmd) = command_rx.try_recv() {
                match cmd {
                    Command::Execute { command, params_json } => {
                        if let Err(e) = workspace.execute(&command, &params_json) {
                            log::warn!("voidx execute({command}) failed: {e}");
                        }
                    }
                    Command::Pointer { action, x_px, y_px, dx_px, dy_px, scale_factor } => {
                        let d = f64::from(density);
                        let result = match action {
                            PointerAction::Down => workspace.pointer(PointerKind::Down, f64::from(x_px) / d, f64::from(y_px) / d),
                            PointerAction::Move => workspace.pointer(PointerKind::Move, f64::from(x_px) / d, f64::from(y_px) / d),
                            PointerAction::Up => workspace.pointer(PointerKind::Up, f64::from(x_px) / d, f64::from(y_px) / d),
                            PointerAction::Cancel => {
                                workspace.cancel_gesture();
                                Ok(())
                            }
                            PointerAction::DoubleTap => workspace.pointer(PointerKind::DoubleClick, f64::from(x_px) / d, f64::from(y_px) / d),
                            PointerAction::PanZoom => {
                                workspace.cancel_gesture();
                                workspace.pan_zoom(
                                    f64::from(dx_px) / d,
                                    f64::from(dy_px) / d,
                                    f64::from(scale_factor),
                                    f64::from(x_px) / d,
                                    f64::from(y_px) / d,
                                )
                            }
                        };
                        if let Err(err) = result {
                            log::warn!("voidx pointer({action:?}) failed: {err}");
                        }
                    }
                    Command::Input { record } => {
                        // Same density snapshot the pointer path uses, so touch points and
                        // `screen_rect` share one coordinate space. Channel order = event order.
                        pending_egui_events.extend(record_to_egui_events(record, density));
                    }
                    Command::Ime { kind, text, before, after } => {
                        // Phase 4c Bug C: soft-keyboard events join the same per-frame egui stream,
                        // in arrival order relative to touch events.
                        pending_egui_events.extend(ime_to_egui_events(kind, &text, before, after));
                    }
                }
            }
        }));
        if let Err(payload) = cmd_outcome {
            log_panic_payload("command drain", &payload);
        }

        // Incremento B: surface recovery — retry a failed configure with backoff while the
        // surface is Invalid; on exhaustion the presenter drops it and `recovery_gave_up`
        // flips `surfaceError`, which makes the Kotlin pump re-attach a fresh surface.
        if presenter.surface_state() == SurfaceState::Invalid {
            presenter.try_recover();
        }
        if presenter.recovery_gave_up() {
            if let Ok(mut tel) = shared.telemetry.lock() {
                if !tel.surface_error {
                    tel.surface_error = true;
                    log::error!("voidx: surface recovery exhausted; requesting Kotlin re-attach (surfaceError)");
                }
                // The presenter dropped the surface — mirror that so the Kotlin pump's
                // `hasSurface` guard does not skip the re-attach.
                tel.has_surface = false;
            }
        }

        if !should_render || !presenter.has_surface() || !egui_renderer_ready {
            continue;
        }
        // Incremento B: never render/present on a surface that is not Ready (a failed
        // configure leaves the swapchain state unknown).
        if presenter.surface_state() != SurfaceState::Ready {
            continue;
        }

        let Some((surf_w, surf_h)) = presenter.surface_size() else {
            continue;
        };

        // egui RawInput: surface size in points + device density as native pixels_per_point.
        let ppp = density.max(0.5);
        let mut raw_input = RawInput {
            viewport_id: egui::ViewportId::ROOT,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(surf_w as f32 / ppp, surf_h as f32 / ppp),
            )),
            ..Default::default()
        };
        raw_input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        // Phase 4a: this frame's Android touches, converted to egui events. Empty when no touch
        // arrived; egui widgets and canvas gestures consume them exactly as in the original app.
        raw_input.events = std::mem::take(&mut pending_egui_events);

        // Incremento B (Bug B): the frame is barrier'd — a panic inside egui/VoidXStudio or the
        // presenter must not kill the render thread. On panic: the surface is invalidated (state
        // unknown), `surfaceError` is set (the Kotlin pump re-attaches), and the loop continues.
        let frame_outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Run the egui frame. FigApp uses its own self.session internally (Strategy A:
            // FigApp owns Session). The closure captures only `workspace.fig_app`.
            let t0 = Instant::now();
            let full_output = egui_ctx.run_ui(raw_input, |ui| {
                workspace.fig_app.ui(ui);
            });

            // Publish the status snapshot for JNI (Send + Sync). Phase 4c Bug C: `imeRequested`
            // reports whether egui's focused text edit wants the soft keyboard this frame; the
            // Kotlin side polls the snapshot and drives Android's InputMethodManager (the render
            // thread never calls JNI, so there is no upcall and no !Send crossing).
            let mut status = workspace.status_json();
            let ime_requested = full_output.platform_output.ime.is_some();
            if let Some(obj) = status.as_object_mut() {
                obj.insert("imeRequested".into(), json!(ime_requested));
            }
            if let Ok(mut s) = shared.status.lock() {
                *s = status;
            }

            // A1 render: tessellate + present via egui-wgpu (single presentation path).
            let clipped = egui_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
            let screen_descriptor = ScreenDescriptor {
                size_in_pixels: [surf_w, surf_h],
                pixels_per_point: full_output.pixels_per_point,
            };
            let outcome = presenter.present(&clipped, &screen_descriptor, &full_output.textures_delta);
            (outcome, t0)
        }));
        match frame_outcome {
            Ok((outcome, t0)) => match outcome {
                Err(err) => {
                    log::error!("voidx present error: {err}");
                    if let Ok(mut tel) = shared.telemetry.lock() {
                        tel.last_error = Some(err);
                    }
                }
                Ok(PresentOutcome::NeedsRedraw) => {
                    if let Ok(mut ctrl) = shared.control.lock() {
                        ctrl.dirty = true;
                    }
                }
                Ok(PresentOutcome::Presented) => {
                    if let Ok(mut tel) = shared.telemetry.lock() {
                        tel.frame_count += 1;
                        tel.last_render_ms = t0.elapsed().as_secs_f64() * 1000.0;
                        tel.has_surface = true;
                        tel.last_error = None;
                    }
                }
            },
            Err(payload) => {
                log_panic_payload("render frame", &payload);
                presenter.invalidate_after_panic();
                if let Ok(mut tel) = shared.telemetry.lock() {
                    tel.has_surface = false;
                    tel.surface_error = true;
                }
            }
        }
    }
}