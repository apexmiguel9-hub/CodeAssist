//! Vulkan `wgpu` 30.0.1 surface presenter and owned `ANativeWindow` wrapper.
//!
//! A1 rendering: `egui-wgpu` is the SINGLE presentation path for both the document and the UI.
//! There is no separate canvas rasterizer path, no document texture upload, and no fullscreen
//! triangle pipeline — egui draws everything onto the one existing `Device`/`Queue`/`Surface`.
//! The PowerVR workaround lives in the wgpu fork and is untouched here.

use std::ffi::c_void;
use std::ptr::NonNull;

use egui_wgpu::{Renderer, RendererOptions, ScreenDescriptor};
use epaint::textures::TexturesDelta;
use epaint::ClippedPrimitive;
use wgpu::CurrentSurfaceTexture;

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
            ndk_sys::ANativeWindow_release(self.ptr.as_ptr().cast());
        }
    }
}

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
}

impl GpuPresenter {
    pub fn new() -> Self {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN;
        // Keep InstanceFlags empty on mobile Vulkan drivers; the PowerVR fork patch also guards
        // vendor 0x1010 in SPIR-V debug-info generation. Do not alter that workaround here.
        desc.flags = wgpu::InstanceFlags::empty();
        let instance = wgpu::Instance::new(desc);
        Self { instance, gpu: None, active: None, egui_renderer: None }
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
        self.active = None;
    }

    pub fn attach_surface(
        &mut self,
        window: OwnedNativeWindow,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        // Drop any old surface before binding a new one.
        self.active = None;

        let surface = Self::create_surface(&self.instance, &window)?;
        let width = width.max(1);
        let height = height.max(1);

        let compatible = self.gpu.as_ref().is_some_and(|gpu| {
            let caps = surface.get_capabilities(&gpu.adapter);
            caps.formats.contains(&gpu.surface_format)
        });

        if !compatible {
            self.gpu = Some(Self::init_gpu(&self.instance, &surface)?);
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
        surface.configure(&gpu.device, &config);

        self.active = Some(ActiveSurface { surface, config, _window: window });
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let Some(gpu) = self.gpu.as_ref() else { return };
        let Some(active) = self.active.as_mut() else { return };
        let w = width.max(1);
        let h = height.max(1);
        if active.config.width == w && active.config.height == h {
            return;
        }
        active.config.width = w;
        active.config.height = h;
        active.surface.configure(&gpu.device, &active.config);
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
                active.surface.configure(&gpu.device, &active.config);
                return Ok(PresentOutcome::NeedsRedraw);
            }
            CurrentSurfaceTexture::Validation => return Err("wgpu surface validation error".into()),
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