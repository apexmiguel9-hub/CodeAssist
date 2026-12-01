//! VoidX Android native library (`libvoidx.so`).
//!
//! Connects CodeAssist's Kotlin/Compose UI and Android `SurfaceView` over JNI to the persistent
//! Rust `VoidXWorkspace` (`figcraft-engine`), CPU rasterizer (`voidx-render` / `tiny-skia`), and
//! Vulkan GPU presenter (`wgpu` 30.0.1 fork with the PowerVR SPIR-V debug-info fix).

#[cfg(target_os = "android")]
mod jni_bridge;
mod renderer;
mod session_host;

pub use session_host::SessionHost;
