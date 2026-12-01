//! Vulkan `wgpu` 30.0.1 surface presenter and owned `ANativeWindow` wrapper.

use std::borrow::Cow;
use std::ffi::c_void;
use std::ptr::NonNull;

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

const PRESENT_WGSL: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var out: VsOut;
    // Full-screen triangle covering NDC [-1, 1] x [-1, 1].
    let x = f32((vid & 1u) << 2u) - 1.0;
    let y = f32((vid & 2u) << 1u) - 1.0;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    // Map NDC y=+1 -> uv.y=0 (top), NDC y=-1 -> uv.y=1 (bottom).
    out.uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return out;
}

@group(0) @binding(0) var t_canvas: texture_2d<f32>;
@group(0) @binding(1) var s_canvas: sampler;

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let tex = textureSample(t_canvas, s_canvas, in.uv);
    return vec4<f32>(tex.rgb, 1.0);
}
"#;

struct GpuState {
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    pipeline: wgpu::RenderPipeline,
    surface_format: wgpu::TextureFormat,
    adapter_name: String,
    backend_name: String,
}

struct CanvasTexture {
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

/// Active Vulkan swapchain and backing window.
///
/// Field declaration order matters: Rust drops `surface` BEFORE `_window` (`ANativeWindow_release`).
struct ActiveSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    canvas_tex: Option<CanvasTexture>,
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
}

impl GpuPresenter {
    pub fn new() -> Self {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN;
        // Keep InstanceFlags empty on mobile Vulkan drivers; PowerVR fork patch also guards 0x1010.
        desc.flags = wgpu::InstanceFlags::empty();
        let instance = wgpu::Instance::new(desc);
        Self {
            instance,
            gpu: None,
            active: None,
        }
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
        let format = self
            .active
            .as_ref()
            .map(|a| format_name(a.config.format));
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

        self.active = Some(ActiveSurface {
            surface,
            config,
            canvas_tex: None,
            _window: window,
        });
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

    pub fn present(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<PresentOutcome, String> {
        let Some(gpu) = self.gpu.as_ref() else {
            return Err("GPU not initialized".into());
        };
        let Some(active) = self.active.as_mut() else {
            return Ok(PresentOutcome::Presented);
        };

        let tex_format = if is_srgb(active.config.format) {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };

        let needs_tex = active.canvas_tex.as_ref().is_none_or(|t| {
            t.width != width || t.height != height || t.format != tex_format
        });
        if needs_tex {
            active.canvas_tex = Some(create_canvas_texture(
                &gpu.device,
                &gpu.bind_group_layout,
                &gpu.sampler,
                width,
                height,
                tex_format,
            ));
        }

        let canvas_tex = active
            .canvas_tex
            .as_ref()
            .ok_or_else(|| "missing canvas texture".to_string())?;

        let expected_len = (width as usize) * (height as usize) * 4;
        if rgba.len() < expected_len {
            return Err(format!(
                "pixel buffer too small: got {}, expected {}",
                rgba.len(),
                expected_len
            ));
        }

        gpu.queue.write_texture(
            canvas_tex.texture.as_image_copy(),
            &rgba[..expected_len],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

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
            CurrentSurfaceTexture::Timeout => {
                return Ok(PresentOutcome::NeedsRedraw);
            }
            CurrentSurfaceTexture::Occluded => {
                return Ok(PresentOutcome::Presented);
            }
            CurrentSurfaceTexture::Lost => {
                let surface = Self::create_surface(&self.instance, &active._window)?;
                active.surface = surface;
                active.surface.configure(&gpu.device, &active.config);
                return Ok(PresentOutcome::NeedsRedraw);
            }
            CurrentSurfaceTexture::Validation => {
                return Err("wgpu surface validation error".into());
            }
        };

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("voidx-present-encoder"),
            });
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("voidx-present-pass"),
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
            rpass.set_pipeline(&gpu.pipeline);
            rpass.set_bind_group(0, &canvas_tex.bind_group, &[]);
            rpass.draw(0..3, 0..1);
        }
        gpu.queue.submit(Some(encoder.finish()));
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

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("voidx-present-shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(PRESENT_WGSL)),
        });

        let bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("voidx-canvas-bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            multisampled: false,
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("voidx-present-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("voidx-present-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(surface_format.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("voidx-canvas-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        Ok(GpuState {
            adapter,
            device,
            queue,
            bind_group_layout,
            sampler,
            pipeline,
            surface_format,
            adapter_name: info.name,
            backend_name: format!("{:?}", info.backend),
        })
    }
}

fn create_canvas_texture(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> CanvasTexture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("voidx-canvas-texture"),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("voidx-canvas-bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    CanvasTexture {
        width: width.max(1),
        height: height.max(1),
        format,
        texture,
        bind_group,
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

fn is_srgb(fmt: wgpu::TextureFormat) -> bool {
    matches!(
        fmt,
        wgpu::TextureFormat::Rgba8UnormSrgb | wgpu::TextureFormat::Bgra8UnormSrgb
    )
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
