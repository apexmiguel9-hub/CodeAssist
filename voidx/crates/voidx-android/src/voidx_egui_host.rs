//! Android `Services` backend for the VoidX host.
//!
//! For this increment the backend is an intentional STUB: it relies entirely on the
//! `figcraft_ui_egui::Services` default implementations (no-ops), exactly like the crate's own
//! `NoServices`. Clipboard, URL opening, preferences, SAF/file dialogs and the system theme are
//! deferred to a later phase, where this type will be filled in by adapting the patterns from
//! VoidXStudio's `apps/figcraft-android/src/browser.rs` (without winit) and bridging to the Android
//! main thread asynchronously, so the render thread never blocks.
//!
//! Keeping it a distinct named type (rather than re-exporting `NoServices`) preserves the
//! integration point for that future work.

use figcraft_ui_egui::Services;

/// Stub Android services backend. All behaviour comes from the `Services` trait defaults (no-ops)
/// for this increment. See module docs for the deferred real-Android implementation.
pub struct VoidXBackend;

impl Services for VoidXBackend {}