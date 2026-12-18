//! Vulkan `wgpu` 30.0.1 surface presenter and owned `ANativeWindow` wrapper.
//!
//! A1 rendering: `egui-wgpu` is the SINGLE presentation path for both the document and the UI.
//! There is no separate canvas rasterizer path, no document texture upload, and no fullscreen
//! triangle pipeline — egui draws everything onto the one existing `Device`/`Queue`/`Surface`.
//! The PowerVR workaround lives in the wgpu fork and is untouched here.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui_wgpu::{Renderer, RendererOptions, ScreenDescriptor};
use epaint::textures::TexturesDelta;
use epaint::ClippedPrimitive;
use wgpu::{CurrentSurfaceTexture, UncapturedErrorHandler};

/// RAII wrapper around an acquired Android `ANativeWindow*`.
///
/// Created from `ANativeWindow_fromSurface` (+1 reference count) and released on drop via
/// `ANativeWindow_release`. Always dropped AFTER any `wgpu::Surface` built from it.
pub struct OwnedNativeWindow {
    ptr: NonNull<c_void>,
}

// SAFETY: Android's ANativeWindow reference counting and Vulkan surface binding are thread-safe
// across threads when synchronized by `SessionHost` (`surfaceDestroyed` waits for detach ack).
unsafe impl Send for OwnedNativeWindow {}

impl OwnedNativeWindow {
    /// Wraps a raw non-null `ANativeWindow*` that already holds an owned reference.
    ///
    /// # Safety
    /// Caller must guarantee `raw` came from `ANativeWindow_fromSurface` (or `ANativeWindow_acquire`)
    /// and transfers one reference count to this wrapper.
    pub unsafe fn from_owned_raw(raw: *mut c_void) -> Option<Self> {
        NonNull::new(raw).map(|ptr| Self { ptr })
    }

    pub fn as_non_null(&self) -> NonNull<c_void> {
        self.ptr
    }
}

impl Drop for OwnedNativeWindow {
    fn drop(&mut self) {
        #[cfg(target_os = "android")]
        unsafe {
            // Incremento B: log the release so the ANativeWindow lifetime is traceable in
            // logcat (attach → … → release). Drops happen ONLY on the render thread, always
            // after any wgpu::Surface built from this window (field order in ActiveSurface).
            log::info!("voidx: ANativeWindow released");
            ndk_sys::ANativeWindow_release(self.ptr.as_ptr().cast());
        }
    }
}

/// Surface lifecycle state (Incremento B / Bug B). The render loop must NEVER present on a
/// surface whose `configure` failed: its swapchain state is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceState {
    /// No active surface (never attached, detached, or invalidated after a panic).
    Detached,
    /// Configured and safe to present.
    Ready,
    /// `configure` failed (e.g. `GpuWaitTimeout` on PowerVR): never present; the render loop
    /// retries recovery with backoff via [`GpuPresenter::try_recover`].
    Invalid,
}

/// Recovery tuning (Incremento B): consecutive failed reconfigure attempts before the surface
/// is dropped and handed back to the Kotlin pump for a fresh attach.
const MAX_RECOVERY_ATTEMPTS: u32 = 8;
/// First recovery backoff step; multiplied by the attempt number.
const RECOVERY_BASE_BACKOFF: Duration = Duration::from_millis(250);
/// Bounded GPU drain before every `configure` (see `drain_gpu`).
const DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

struct GpuState {
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_format: wgpu::TextureFormat,
    adapter_name: String,
    backend_name: String,
}

/// Active Vulkan swapchain and backing window.
///
/// Field declaration order matters: Rust drops `surface` BEFORE `_window` (`ANativeWindow_release`).
struct ActiveSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    _window: OwnedNativeWindow,
}

/// Result of presenting a rendered frame to the Vulkan swapchain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentOutcome {
    Presented,
    NeedsRedraw,
}

/// Manages the Vulkan `wgpu::Instance`, reusable `Device`/`Queue`, and active `SurfaceView` swapchain.
pub struct GpuPresenter {
    instance: wgpu::Instance,
    gpu: Option<GpuState>,
    active: Option<ActiveSurface>,
    /// egui renderer, created after the first successful `attach_surface` so it shares the same
    /// `Device`/`Queue` as the Vulkan presenter. Single owner: no second surface, no second
    /// swapchain, no second Device/Queue.
    egui_renderer: Option<Renderer>,
    // ---- Incremento B (Bug B): surface safety state machine + wgpu error sink ----
    /// Explicit surface lifecycle state. `present` refuses anything but `Ready`.
    surface_state: SurfaceState,
    /// Monotonic surface generation (logged on attach/resize/detach/recovery).
    surface_gen: u64,
    /// Count of uncaptured wgpu errors routed to our handler instead of wgpu's default FATAL
    /// handler (panic). Sampled around every `Surface::configure` call to detect failure.
    wgpu_error_count: Arc<AtomicU64>,
    /// Last uncaptured wgpu error message (logs + status).
    wgpu_last_error: Arc<Mutex<Option<String>>>,
    /// Handler installed on the Device via `on_uncaptured_error` (created once in `new`).
    /// It only bumps an atomic and stores a string: no blocking, no !Send state, safe to run
    /// synchronously on the render thread.
    error_handler: Arc<dyn UncapturedErrorHandler>,
    /// Earliest instant for the next recovery retry (backoff).
    recovery_retry_at: Option<Instant>,
    /// Consecutive failed recovery attempts.
    recovery_failures: u32,
    /// Set when recovery gave up and dropped the surface; the Kotlin pump re-attaches.
    recovery_gave_up: bool,
}

impl GpuPresenter {
    pub fn new() -> Self {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN;
        // Keep InstanceFlags empty on mobile Vulkan drivers; the PowerVR fork patch also guards
        // vendor 0x1010 in SPIR-V debug-info generation. Do not alter that workaround here.
        desc.flags = wgpu::InstanceFlags::empty();
        let instance = wgpu::Instance::new(desc);

        // Incremento B (Bug B): wgpu's default uncaptured-error handler PANICS ("Handling wgpu
        // errors as fatal by default") — that is exactly what killed `voidx-render` on
        // `GpuWaitTimeout` during keyboard resizes. Route errors to this handler instead: it
        // runs synchronously on the calling (render) thread, never blocks, and touches no
        // !Send state — only an atomic counter and the last message.
        let wgpu_error_count = Arc::new(AtomicU64::new(0));
        let wgpu_last_error = Arc::new(Mutex::new(None));
        let count_cb = Arc::clone(&wgpu_error_count);
        let last_cb = Arc::clone(&wgpu_last_error);
        let error_handler: Arc<dyn UncapturedErrorHandler> = Arc::new(move |err: wgpu::Error| {
            let n = count_cb.fetch_add(1, Ordering::Relaxed) + 1;
            if let Ok(mut slot) = last_cb.lock() {
                *slot = Some(err.to_string());
            }
            // Rate-limited: an error storm must never flood logcat.
            if n <= 5 || n % 100 == 0 {
                log::error!("voidx: uncaptured wgpu error #{n}: {err}");
            }
        });

        Self {
            instance,
            gpu: None,
            active: None,
            egui_renderer: None,
            surface_state: SurfaceState::Detached,
            surface_gen: 0,
            wgpu_error_count,
            wgpu_last_error,
            error_handler,
            recovery_retry_at: None,
            recovery_failures: 0,
            recovery_gave_up: false,
        }
    }

    /// Initialize the egui renderer with the same `Device` and `Queue` as the Vulkan presenter.
    /// Must be called after the first successful `attach_surface` so a `Device` and surface format
    /// exist. `output_color_format` matches the surface format so egui-wgpu's pipeline is
    /// compatible.
    pub fn init_egui_renderer(&mut self) -> Result<(), String> {
        let gpu = self.gpu.as_ref().ok_or_else(|| "GPU not initialized".to_string())?;
        let surface_format = self
            .active
            .as_ref()
            .map(|a| a.config.format)
            .unwrap_or(wgpu::TextureFormat::Rgba8Unorm);
        let renderer = Renderer::new(
            &gpu.device,
            surface_format,
            RendererOptions {
                dithering: false,
                depth_stencil_format: None,
                msaa_samples: 1,
                predictable_texture_filtering: true,
            },
        );
        self.egui_renderer = Some(renderer);
        Ok(())
    }

    pub fn has_surface(&self) -> bool {
        self.active.is_some()
    }

    pub fn surface_size(&self) -> Option<(u32, u32)> {
        self.active
            .as_ref()
            .map(|a| (a.config.width.max(1), a.config.height.max(1)))
    }

    pub fn max_texture_side(&self) -> u32 {
        self.gpu
            .as_ref()
            .map(|g| g.device.limits().max_texture_dimension_2d.min(4096))
            .unwrap_or(4096)
    }

    pub fn info(&self) -> (Option<&str>, Option<&str>, Option<&str>) {
        let adapter = self.gpu.as_ref().map(|g| g.adapter_name.as_str());
        let backend = self.gpu.as_ref().map(|g| g.backend_name.as_str());
        let format = self.active.as_ref().map(|a| format_name(a.config.format));
        (adapter, backend, format)
    }

    pub fn detach_surface(&mut self) {
        if self.active.is_some() {
            log::info!("voidx: surface detached gen={}", self.surface_gen);
        }
        // Drop order matters: `ActiveSurface` drops the wgpu::Surface BEFORE the
        // OwnedNativeWindow (field declaration order) — the ANativeWindow reference is
        // released only after the Vulkan surface is gone.
        self.active = None;
        self.surface_state = SurfaceState::Detached;
        self.recovery_retry_at = None;
        self.recovery_failures = 0;
    }

    /// Current surface lifecycle state (Incremento B).
    pub fn surface_state(&self) -> SurfaceState {
        self.surface_state
    }

    /// Surface generation (Incremento B logging/identity).
    pub fn surface_gen(&self) -> u64 {
        self.surface_gen
    }

    /// Last uncaptured wgpu error message (Incremento B).
    pub fn last_wgpu_error(&self) -> Option<String> {
        self.wgpu_last_error.lock().ok().and_then(|g| g.clone())
    }

    /// True while a failed surface awaits an in-place recovery retry (render loop uses this to
    /// switch from an indefinite condvar wait to a timed wake).
    pub fn recovery_pending(&self) -> bool {
        self.surface_state == SurfaceState::Invalid
    }

    /// Sleep slice for the render loop's timed wait during recovery: time remaining until the
    /// next retry deadline, capped so notifications stay responsive.
    pub fn recovery_wait_slice(&self) -> Duration {
        let until = self.recovery_retry_at.unwrap_or_else(Instant::now);
        let now = Instant::now();
        if until <= now {
            return Duration::ZERO;
        }
        (until - now).min(Duration::from_millis(250))
    }

    /// True when the next recovery retry deadline has arrived (render loop breaks out of its
    /// timed wait and calls [`GpuPresenter::try_recover`]).
    pub fn recovery_retry_due(&self) -> bool {
        match self.recovery_retry_at {
            Some(at) => Instant::now() >= at,
            None => false,
        }
    }

    /// True after recovery gave up (surface dropped; Kotlin pump must re-attach). Cleared on
    /// the next attach attempt.
    pub fn recovery_gave_up(&self) -> bool {
        self.recovery_gave_up
    }

    /// Last-resort invalidation after a CAUGHT panic (Incremento B): the surface and every
    /// derived state may be unknowable — never present it again. Dropping happens on the
    /// render thread and releases the ANativeWindow reference safely (refcounted; Android may
    /// still hold its own reference until the SurfaceHolder tears down).
    pub fn invalidate_after_panic(&mut self) {
        log::error!(
            "voidx: renderer invalidated after panic (gen {}); surface dropped, awaiting re-attach",
            self.surface_gen
        );
        self.active = None;
        self.surface_state = SurfaceState::Detached;
        self.recovery_retry_at = None;
        self.recovery_failures = 0;
        self.recovery_gave_up = true;
    }

    /// Bounded GPU drain before a `configure` (Incremento B). VERIFIED in the fork
    /// (wgpu-core `configure_surface`): the idle wait is UNCONDITIONAL and a non-empty queue at
    /// entry breaks into `GpuWaitTimeout` — a fresh surface does NOT avoid it. Draining in-flight
    /// submissions first makes the subsequent configure succeed whenever the GPU goes idle within
    /// the bounded wait. Render thread only; the main thread no longer waits on resize at all.
    fn drain_gpu(&self) {
        if let Some(gpu) = &self.gpu {
            let poll = wgpu::PollType::Wait { submission_index: None, timeout: Some(DRAIN_TIMEOUT) };
            match gpu.device.poll(poll) {
                Ok(status) => log::debug!("voidx: gpu drained before configure: {status:?}"),
                Err(e) => log::warn!("voidx: gpu drain before configure failed: {e}"),
            }
        }
    }

    /// Retry a failed `configure` on the retained surface (Incremento B). Called from the render
    /// loop while [`SurfaceState::Invalid`], honoring [`RECOVERY_BASE_BACKOFF`]. After
    /// `MAX_RECOVERY_ATTEMPTS` the surface is dropped (render thread owns it; dropping releases
    /// the ANativeWindow reference safely) and [`GpuPresenter::recovery_gave_up`] tells the Kotlin
    /// pump to re-attach a fresh one. Returns true when the surface became Ready.
    pub fn try_recover(&mut self) -> bool {
        if self.surface_state != SurfaceState::Invalid {
            return false;
        }
        if self.active.is_none() {
            self.surface_state = SurfaceState::Detached;
            return false;
        }
        if self.recovery_failures >= MAX_RECOVERY_ATTEMPTS {
            log::error!(
                "voidx: surface recovery exhausted (gen {}); dropping for Kotlin re-attach",
                self.surface_gen
            );
            self.active = None;
            self.surface_state = SurfaceState::Detached;
            self.recovery_retry_at = None;
            self.recovery_gave_up = true;
            return false;
        }
        if let Some(at) = self.recovery_retry_at {
            if Instant::now() < at {
                return false;
            }
        }
        let Some(gpu) = self.gpu.as_ref() else { return false };
        let Some(active) = self.active.as_mut() else { return false };
        let poll = wgpu::PollType::Wait { submission_index: None, timeout: Some(DRAIN_TIMEOUT) };
        let _ = gpu.device.poll(poll);
        let errors_before = self.wgpu_error_count.load(Ordering::Relaxed);
        let t0 = Instant::now();
        active.surface.configure(&gpu.device, &active.config);
        let ms = t0.elapsed().as_millis();
        let ok = self.wgpu_error_count.load(Ordering::Relaxed) == errors_before;
        let last = self.wgpu_last_error.lock().ok().and_then(|g| g.clone());
        self.recovery_failures += 1;
        if ok {
            let attempts = self.recovery_failures;
            self.surface_state = SurfaceState::Ready;
            self.recovery_retry_at = None;
            self.recovery_failures = 0;
            log::info!(
                "voidx: surface recovered gen={} {}x{} after {attempts} attempt(s), {ms} ms",
                self.surface_gen,
                active.config.width,
                active.config.height
            );
            return true;
        }
        self.recovery_retry_at = Some(Instant::now() + RECOVERY_BASE_BACKOFF * self.recovery_failures);
        log::warn!(
            "voidx: surface recovery attempt {} failed after {ms} ms ({}); backing off",
            self.recovery_failures,
            last.unwrap_or_default()
        );
        false
    }

    pub fn attach_surface(
        &mut self,
        window: OwnedNativeWindow,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        // Drop any old surface before binding a new one.
        self.active = None;
        self.surface_state = SurfaceState::Detached;
        self.recovery_gave_up = false;

        let surface = Self::create_surface(&self.instance, &window)?;
        let width = width.max(1);
        let height = height.max(1);

        let compatible = self.gpu.as_ref().is_some_and(|gpu| {
            let caps = surface.get_capabilities(&gpu.adapter);
            caps.formats.contains(&gpu.surface_format)
        });

        if !compatible {
            self.gpu = Some(Self::init_gpu(&self.instance, &surface)?);
            // Incremento B: install the uncaptured-error handler on the (single) Device so
            // wgpu errors are logged + counted instead of panicking the render thread.
            if let Some(gpu) = self.gpu.as_ref() {
                gpu.device.on_uncaptured_error(Arc::clone(&self.error_handler));
                log::info!("voidx: wgpu uncaptured-error handler installed");
            }
        }

        let gpu = self
            .gpu
            .as_ref()
            .ok_or_else(|| "wgpu GPU state unavailable".to_string())?;
        let mut config = surface
            .get_default_config(&gpu.adapter, width, height)
            .ok_or_else(|| "surface has no compatible Vulkan configuration".to_string())?;
        config.format = gpu.surface_format;
        config.width = width;
        config.height = height;

        // Incremento B (Bug B): drain in-flight work first — `configure_surface` fails with
        // GpuWaitTimeout when the queue is non-empty at entry (verified in the fork).
        self.drain_gpu();
        let errors_before = self.wgpu_error_count.load(Ordering::Relaxed);
        let t0 = Instant::now();
        surface.configure(&gpu.device, &config);
        let configure_ms = t0.elapsed().as_millis();
        let configure_failed = self.wgpu_error_count.load(Ordering::Relaxed) > errors_before;

        self.surface_gen += 1;
        // Keep the surface (even unconfigured) so `try_recover` can reconfigure it in place;
        // the render loop never presents while the state is not Ready.
        self.active = Some(ActiveSurface { surface, config, _window: window });
        if configure_failed {
            self.surface_state = SurfaceState::Invalid;
            self.recovery_failures = 0;
            self.recovery_retry_at = Some(Instant::now() + RECOVERY_BASE_BACKOFF);
            let msg = format!(
                "Surface::configure failed on attach (gen {}, {width}x{height}, {configure_ms} ms): {}",
                self.surface_gen,
                self.wgpu_last_error.lock().ok().and_then(|g| g.clone()).unwrap_or_default()
            );
            log::error!("voidx: {msg}");
            return Err(msg);
        }
        self.surface_state = SurfaceState::Ready;
        self.recovery_failures = 0;
        self.recovery_retry_at = None;
        log::info!(
            "voidx: surface attached gen={gen} {width}x{height} configure={configure_ms} ms",
            gen = self.surface_gen
        );
        Ok(())
    }

    /// Resize the swapchain. Incremento B (Bug B): returns `Result` — a failed `configure`
    /// (GpuWaitTimeout on PowerVR) marks the surface [`SurfaceState::Invalid`] instead of
    /// panicking, and the render loop retries via [`GpuPresenter::try_recover`]. The main
    /// thread never waits on this (fire-and-forget op), so a slow GPU cannot ANR it.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        let w = width.max(1);
        let h = height.max(1);
        let Some(gpu) = self.gpu.as_ref() else { return Ok(()) };
        let Some(active) = self.active.as_mut() else { return Ok(()) };
        if self.surface_state != SurfaceState::Ready {
            // Invalid: the recovery loop reconfigures with the latest dims; never hammer here.
            active.config.width = w;
            active.config.height = h;
            return Ok(());
        }
        if active.config.width == w && active.config.height == h {
            return Ok(());
        }
        let old = (active.config.width, active.config.height);
        active.config.width = w;
        active.config.height = h;

        // Bounded drain, then configure with error detection (field-level borrows only).
        let poll = wgpu::PollType::Wait { submission_index: None, timeout: Some(DRAIN_TIMEOUT) };
        if let Some(gpu_ref) = self.gpu.as_ref() {
            let _ = gpu_ref.device.poll(poll);
        }
        let errors_before = self.wgpu_error_count.load(Ordering::Relaxed);
        let t0 = Instant::now();
        active.surface.configure(&gpu.device, &active.config);
        let ms = t0.elapsed().as_millis();
        let failed = self.wgpu_error_count.load(Ordering::Relaxed) > errors_before;

        if failed {
            self.surface_state = SurfaceState::Invalid;
            self.recovery_failures = 0;
            self.recovery_retry_at = Some(Instant::now() + RECOVERY_BASE_BACKOFF);
            let msg = format!(
                "Surface::configure failed on resize ({},{}) -> ({w},{h}) after {ms} ms: {}",
                old.0,
                old.1,
                self.wgpu_last_error.lock().ok().and_then(|g| g.clone()).unwrap_or_default()
            );
            log::error!("voidx: {msg}");
            return Err(msg);
        }
        log::info!(
            "voidx: surface resized gen={gen} ({ox},{oy})->({w},{h}) configure={ms} ms",
            gen = self.surface_gen,
            ox = old.0,
            oy = old.1
        );
        Ok(())
    }

    /// Render one A1 frame: egui-wgpu is the single presentation path for the whole interface and
    /// document, onto the one existing surface. Order (verified against the egui-wgpu reference
    /// integration, `egui-wgpu/src/winit.rs`): acquire frame → update textures (BEFORE painting) →
    /// update buffers → one render pass (Clear + egui with `forget_lifetime`) → submit (user command
    /// buffers first, then the main one) → free textures (AFTER submit) → present.
    pub fn present(
        &mut self,
        egui_paint_jobs: &[ClippedPrimitive],
        egui_screen_descriptor: &ScreenDescriptor,
        textures_delta: &TexturesDelta,
    ) -> Result<PresentOutcome, String> {
        let gpu = self.gpu.as_ref().ok_or_else(|| "GPU not initialized".to_string())?;
        let Some(active) = self.active.as_mut() else {
            return Ok(PresentOutcome::Presented);
        };
        // Incremento B (Bug B): NEVER present on a surface that is not Ready — after a failed
        // configure its swapchain state is unknown. The render loop runs `try_recover` instead.
        if self.surface_state != SurfaceState::Ready {
            return Err(format!("present skipped: surface state is {:?}", self.surface_state));
        }

        // Acquire the swapchain frame.
        let frame = match active.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(frame) => frame,
            CurrentSurfaceTexture::Suboptimal(frame) => {
                drop(frame);
                active.surface.configure(&gpu.device, &active.config);
                return Ok(PresentOutcome::NeedsRedraw);
            }
            CurrentSurfaceTexture::Outdated => {
                active.surface.configure(&gpu.device, &active.config);
                return Ok(PresentOutcome::NeedsRedraw);
            }
            CurrentSurfaceTexture::Timeout => return Ok(PresentOutcome::NeedsRedraw),
            CurrentSurfaceTexture::Occluded => return Ok(PresentOutcome::Presented),
            CurrentSurfaceTexture::Lost => {
                let surface = Self::create_surface(&self.instance, &active._window)?;
                active.surface = surface;
                // Incremento B: the recreate-configure can itself fail (GpuWaitTimeout); detect
                // via the error counter and enter recovery instead of presenting on garbage.
                let errors_before = self.wgpu_error_count.load(Ordering::Relaxed);
                active.surface.configure(&gpu.device, &active.config);
                if self.wgpu_error_count.load(Ordering::Relaxed) > errors_before {
                    self.surface_state = SurfaceState::Invalid;
                    self.recovery_failures = 0;
                    self.recovery_retry_at = Some(Instant::now() + RECOVERY_BASE_BACKOFF);
                    log::error!("voidx: surface Lost -> recreated -> configure FAILED; entering recovery");
                } else {
                    log::warn!("voidx: surface Lost -> recreated (gen {})", self.surface_gen);
                }
                return Ok(PresentOutcome::NeedsRedraw);
            }
            CurrentSurfaceTexture::Validation => {
                // Incremento B: acquire failed on a surface whose configure state is unknown
                // (e.g. a failed reconfigure left it unconfigured). Mark Invalid so the render
                // loop enters recovery instead of looping on Err forever.
                self.surface_state = SurfaceState::Invalid;
                self.recovery_failures = 0;
                self.recovery_retry_at = Some(Instant::now() + RECOVERY_BASE_BACKOFF);
                log::error!("voidx: surface validation error on acquire; entering recovery");
                return Err("wgpu surface validation error".into());
            }
        };

        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());

        // 1) Upload new/changed egui textures BEFORE painting (textures_delta.set).
        if let Some(renderer) = self.egui_renderer.as_mut() {
            for (id, deltas) in textures_delta.set.iter() {
                for delta in deltas.iter() {
                    renderer.update_texture(&gpu.device, &gpu.queue, *id, delta);
                }
            }
        }

        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("voidx-frame") });

        // 2) Upload uniform/vertex/index buffers; returns user command buffers from paint callbacks
        //    (empty for egui's standard mesh path).
        let user_cmd_bufs: Vec<wgpu::CommandBuffer> = match self.egui_renderer.as_mut() {
            Some(renderer) => renderer.update_buffers(
                &gpu.device,
                &gpu.queue,
                &mut encoder,
                egui_paint_jobs,
                egui_screen_descriptor,
            ),
            None => Vec::new(),
        };

        // 3) One render pass: Clear then egui on top. `forget_lifetime()` yields a
        //    `RenderPass<'static>` as required by egui-wgpu; the pass temporary is dropped at the end
        //    of the statement, re-locking the encoder for `finish()`.
        if let Some(renderer) = self.egui_renderer.as_mut() {
            let egui_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("voidx-egui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            renderer.render(&mut egui_pass.forget_lifetime(), egui_paint_jobs, egui_screen_descriptor);
        }

        // 4) Submit: user-defined command buffers first, then the main encoded buffer.
        let encoded = encoder.finish();
        gpu.queue.submit(user_cmd_bufs.into_iter().chain([encoded]));

        // 5) Free textures AFTER submit (they may still be referenced by the submitted frame).
        if let Some(renderer) = self.egui_renderer.as_mut() {
            for id in textures_delta.free.iter() {
                renderer.free_texture(id);
            }
        }

        // 6) Present the acquired frame to the swapchain.
        gpu.queue.present(frame);
        Ok(PresentOutcome::Presented)
    }

    fn create_surface(
        instance: &wgpu::Instance,
        window: &OwnedNativeWindow,
    ) -> Result<wgpu::Surface<'static>, String> {
        let display_handle = raw_window_handle::RawDisplayHandle::Android(
            raw_window_handle::AndroidDisplayHandle::new(),
        );
        let handle = raw_window_handle::AndroidNdkWindowHandle::new(window.as_non_null());
        let raw_window = raw_window_handle::RawWindowHandle::AndroidNdk(handle);
        unsafe {
            instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(display_handle),
                    raw_window_handle: raw_window,
                })
                .map_err(|e| format!("create_surface_unsafe failed: {e}"))
        }
    }

    fn init_gpu(instance: &wgpu::Instance, surface: &wgpu::Surface<'_>) -> Result<GpuState, String> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(surface),
            force_fallback_adapter: false,
            ..Default::default()
        }))
        .map_err(|e| format!("request_adapter failed: {e}"))?;

        let info = adapter.get_info();
        log::info!(
            "voidx wgpu adapter: {} ({:?}, vendor=0x{:04x})",
            info.name,
            info.backend,
            info.vendor
        );

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("voidx-device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                .using_resolution(adapter.limits()),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| format!("request_device failed: {e}"))?;

        let caps = surface.get_capabilities(&adapter);
        let surface_format = pick_surface_format(&caps.formats)
            .ok_or_else(|| "surface reported no supported Vulkan texture formats".to_string())?;

        Ok(GpuState {
            adapter,
            device,
            queue,
            surface_format,
            adapter_name: info.name,
            backend_name: format!("{:?}", info.backend),
        })
    }
}

fn pick_surface_format(formats: &[wgpu::TextureFormat]) -> Option<wgpu::TextureFormat> {
    for preferred in [
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Bgra8Unorm,
    ] {
        if formats.contains(&preferred) {
            return Some(preferred);
        }
    }
    formats.first().copied()
}

fn format_name(fmt: wgpu::TextureFormat) -> &'static str {
    match fmt {
        wgpu::TextureFormat::Rgba8UnormSrgb => "Rgba8UnormSrgb",
        wgpu::TextureFormat::Bgra8UnormSrgb => "Bgra8UnormSrgb",
        wgpu::TextureFormat::Rgba8Unorm => "Rgba8Unorm",
        wgpu::TextureFormat::Bgra8Unorm => "Bgra8Unorm",
        _ => "Other",
    }
}