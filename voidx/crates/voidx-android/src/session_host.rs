//! Dedicated render thread and synchronized `VoidXWorkspace` session host.
//!
//! Keeps `VoidXWorkspace` (and its `figcraft_engine::Session`) alive across `SurfaceView`
//! destruction/recreation, mode switches (`Code <-> VoidX <-> Preview <-> Split`), rotation,
//! and pause/resume lifecycle events.

use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Instant;

use serde_json::{Value, json};
use voidx_core::VoidXWorkspace;
use voidx_core::engine::PointerKind;
use voidx_render::{CanvasRasterizer, View, engine_render::RENDER_STACK};

use crate::renderer::{GpuPresenter, OwnedNativeWindow, PresentOutcome};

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

enum SurfaceOp {
    Attach {
        window: OwnedNativeWindow,
        width: u32,
        height: u32,
        ack: mpsc::SyncSender<Result<(), String>>,
    },
    Resize {
        width: u32,
        height: u32,
        ack: mpsc::SyncSender<()>,
    },
    Detach {
        ack: mpsc::SyncSender<()>,
    },
    Shutdown,
}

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
}

struct SharedState {
    workspace: Mutex<VoidXWorkspace>,
    control: Mutex<RenderControl>,
    wake: Condvar,
    telemetry: Mutex<RenderTelemetry>,
}

/// Owns the persistent `VoidXWorkspace` and the dedicated 8 MiB-stack Vulkan/tiny-skia render thread.
pub struct SessionHost {
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<()>>,
}

impl SessionHost {
    pub fn new() -> Result<Self, String> {
        let shared = Arc::new(SharedState {
            workspace: Mutex::new(VoidXWorkspace::new()),
            control: Mutex::new(RenderControl {
                density: 1.0,
                ..Default::default()
            }),
            wake: Condvar::new(),
            telemetry: Mutex::new(RenderTelemetry::default()),
        });

        let thread_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("voidx-render".to_string())
            .stack_size(RENDER_STACK)
            .spawn(move || render_loop(thread_shared))
            .map_err(|e| format!("failed to spawn voidx-render thread: {e}"))?;

        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    pub fn attach_surface(
        &self,
        window: OwnedNativeWindow,
        width: u32,
        height: u32,
        density: f32,
    ) -> Result<(), String> {
        let safe_density = if density.is_finite() && density > 0.0 {
            density
        } else {
            1.0
        };
        let w = width.max(1);
        let h = height.max(1);
        if let Ok(mut ws) = self.shared.workspace.lock() {
            ws.set_viewport_logical(f64::from(w) / f64::from(safe_density), f64::from(h) / f64::from(safe_density));
        }

        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        {
            let mut ctrl = self
                .shared
                .control
                .lock()
                .map_err(|_| "render control poisoned".to_string())?;
            ctrl.density = safe_density;
            ctrl.pending_ops.push(SurfaceOp::Attach {
                window,
                width: w,
                height: h,
                ack: ack_tx,
            });
            ctrl.dirty = true;
            self.shared.wake.notify_all();
        }

        ack_rx
            .recv()
            .map_err(|_| "render thread stopped while attaching surface".to_string())?
    }

    pub fn resize(&self, width: u32, height: u32, density: f32) {
        let safe_density = if density.is_finite() && density > 0.0 {
            density
        } else {
            1.0
        };
        let w = width.max(1);
        let h = height.max(1);
        if let Ok(mut ws) = self.shared.workspace.lock() {
            ws.set_viewport_logical(f64::from(w) / f64::from(safe_density), f64::from(h) / f64::from(safe_density));
        }

        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if let Ok(mut ctrl) = self.shared.control.lock() {
            ctrl.density = safe_density;
            ctrl.pending_ops.push(SurfaceOp::Resize {
                width: w,
                height: h,
                ack: ack_tx,
            });
            ctrl.dirty = true;
            self.shared.wake.notify_all();
        } else {
            return;
        }
        let _ = ack_rx.recv();
    }

    pub fn detach_surface(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if let Ok(mut ctrl) = self.shared.control.lock() {
            ctrl.pending_ops.push(SurfaceOp::Detach { ack: ack_tx });
            self.shared.wake.notify_all();
        } else {
            return;
        }
        let _ = ack_rx.recv();
    }

    pub fn set_paused(&self, paused: bool) {
        if let Ok(mut ctrl) = self.shared.control.lock() {
            ctrl.paused = paused;
            if !paused {
                ctrl.dirty = true;
            }
            self.shared.wake.notify_all();
        }
        if let Ok(mut tel) = self.shared.telemetry.lock() {
            tel.paused = paused;
        }
    }

    pub fn request_render(&self) {
        if let Ok(mut ctrl) = self.shared.control.lock() {
            ctrl.dirty = true;
            self.shared.wake.notify_all();
        }
    }

    pub fn pointer(
        &self,
        action: PointerAction,
        x_px: f32,
        y_px: f32,
        dx_px: f32,
        dy_px: f32,
        scale_factor: f32,
    ) {
        let density = self
            .shared
            .control
            .lock()
            .map(|c| c.density.max(0.5))
            .unwrap_or(1.0);
        let d = f64::from(density);

        let result = if let Ok(mut ws) = self.shared.workspace.lock() {
            match action {
                PointerAction::Down => ws.pointer(PointerKind::Down, f64::from(x_px) / d, f64::from(y_px) / d),
                PointerAction::Move => ws.pointer(PointerKind::Move, f64::from(x_px) / d, f64::from(y_px) / d),
                PointerAction::Up => ws.pointer(PointerKind::Up, f64::from(x_px) / d, f64::from(y_px) / d),
                PointerAction::Cancel => {
                    ws.cancel_gesture();
                    Ok(())
                }
                PointerAction::DoubleTap => {
                    ws.pointer(PointerKind::DoubleClick, f64::from(x_px) / d, f64::from(y_px) / d)
                }
                PointerAction::PanZoom => {
                    ws.cancel_gesture();
                    ws.pan_zoom(
                        f64::from(dx_px) / d,
                        f64::from(dy_px) / d,
                        f64::from(scale_factor),
                        f64::from(x_px) / d,
                        f64::from(y_px) / d,
                    )
                }
            }
        } else {
            Err("workspace lock poisoned".to_string())
        };

        if let Err(err) = result {
            log::warn!("voidx pointer({action:?}) failed: {err}");
        }
        self.request_render();
    }

    pub fn execute(&self, command: &str, params_json: &str) -> String {
        let exec_res = match self.shared.workspace.lock() {
            Ok(mut ws) => ws.execute(command, params_json),
            Err(_) => Err("workspace lock poisoned".to_string()),
        };

        if command != "voidx.status" {
            self.request_render();
        }

        let tel = self
            .shared
            .telemetry
            .lock()
            .map(|t| t.clone())
            .unwrap_or_default();

        match exec_res {
            Ok(mut val) => {
                if command == "voidx.status" {
                    attach_telemetry(&mut val, &tel);
                } else if let Some(status) = val.get_mut("status") {
                    attach_telemetry(status, &tel);
                }
                json!({ "ok": true, "data": val }).to_string()
            }
            Err(err) => json!({ "ok": false, "error": err }).to_string(),
        }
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
    }
}

fn render_loop(shared: Arc<SharedState>) {
    let mut presenter = GpuPresenter::new();
    let mut rasterizer = CanvasRasterizer::default();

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

        let mut exit = false;
        for op in ops {
            match op {
                SurfaceOp::Attach {
                    window,
                    width,
                    height,
                    ack,
                } => {
                    let res = presenter.attach_surface(window, width, height);
                    if let Err(ref e) = res {
                        log::error!("voidx attach_surface error: {e}");
                        if let Ok(mut tel) = shared.telemetry.lock() {
                            tel.last_error = Some(e.clone());
                        }
                    } else if let Ok(mut tel) = shared.telemetry.lock() {
                        let (adapter, backend, format) = presenter.info();
                        tel.adapter_name = adapter.map(str::to_string);
                        tel.backend_name = backend.map(str::to_string);
                        tel.surface_format = format.map(str::to_string);
                        tel.has_surface = presenter.has_surface();
                        tel.last_error = None;
                    }
                    rasterizer.clear();
                    let _ = ack.send(res);
                }
                SurfaceOp::Resize { width, height, ack } => {
                    presenter.resize(width, height);
                    let _ = ack.send(());
                }
                SurfaceOp::Detach { ack } => {
                    presenter.detach_surface();
                    rasterizer.clear();
                    if let Ok(mut tel) = shared.telemetry.lock() {
                        tel.has_surface = false;
                    }
                    let _ = ack.send(());
                }
                SurfaceOp::Shutdown => {
                    presenter.detach_surface();
                    exit = true;
                }
            }
        }
        if exit {
            break;
        }

        if !should_render || !presenter.has_surface() {
            continue;
        }

        let Some((surf_w, surf_h)) = presenter.surface_size() else {
            continue;
        };
        let max_side = presenter.max_texture_side();
        let render_w = surf_w.min(max_side).max(1);
        let render_h = surf_h.min(max_side).max(1);

        let snapshot = {
            let Ok(ws) = shared.workspace.lock() else {
                continue;
            };
            let Ok(ds) = ws.session.ds() else {
                continue;
            };
            let view = View {
                origin: ds.view.origin(),
                scale: ds.view.zoom.max(1e-6) * f64::from(density),
                width: render_w,
                height: render_h,
            };
            (ds.doc.clone(), ds.page, view, ds.selection.clone())
        };

        let t0 = Instant::now();
        let (doc, page, view, selection) = snapshot;
        if let Some(frame) = rasterizer.rasterize(&doc, page, &view, &selection) {
            match presenter.present(frame.width, frame.height, &frame.rgba) {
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
                        tel.last_work = frame.work.to_string();
                        tel.has_surface = true;
                        tel.last_error = None;
                    }
                }
            }
        }
    }
}
