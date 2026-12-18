//! VoidX Android native library (`libvoidx.so`).
//!
//! Hosts the original VoidXStudio egui UI (`figcraft-ui-egui::FigApp`, which owns the single
//! `figcraft-engine::Session`) on a dedicated render thread, presented through `egui-wgpu` onto
//! the existing Vulkan `Device`/`Queue`/`Surface` (`wgpu` 30.0.1 fork with the PowerVR SPIR-V
//! debug-info fix). Concurrency follows "Model 2": all UI/GPU state is render-thread exclusive;
//! JNI communicates only via a command queue (`mpsc::Sender<Command>`) and a `Send + Sync` status
//! snapshot. There is no eframe/winit host and no second GPU instance.

mod input;

#[cfg(target_os = "android")]
mod jni_bridge;
mod renderer;
mod session_host;
mod voidx_egui_host;
mod voidx_workspace;

pub use session_host::SessionHost;
