//! Android `Services` backend for the VoidX host.
//!
//! For this increment the backend is an intentional STUB: it relies entirely on the
//! `figcraft_ui_egui::Services` default implementations (no-ops), exactly like the crate's own
//! `NoServices`. Clipboard, URL opening, preferences and SAF/file dialogs are deferred to a later
//! phase, where this type will be filled in by adapting the patterns from VoidXStudio's
//! `apps/figcraft-android/src/browser.rs` (without winit) and bridging to the Android main thread
//! asynchronously, so the render thread never blocks.
//!
//! The one behaviour it does carry is the system theme: the Kotlin side reports Android's night
//! mode through `nativeSetNightMode`, and a "system" theme choice in the visual editor follows it
//! ([`night_mode`]). The default theme is dark anyway (`voidx_core::create_session`).
//!
//! Keeping it a distinct named type (rather than re-exporting `NoServices`) preserves the
//! integration point for that future work.

use std::sync::atomic::{AtomicU8, Ordering};

use figcraft_ui_egui::Services;

/// Android's night mode as the Kotlin side last reported it: 0 unknown, 1 light, 2 dark. The
/// render thread reads it every frame while a "system" theme resolves; the main thread writes it
/// through [`set_night_mode`] (the `nativeSetNightMode` JNI entry).
static NIGHT_MODE: AtomicU8 = AtomicU8::new(0);

/// Record Android's night mode (the `Configuration.uiMode` night bits the Kotlin side reads).
pub fn set_night_mode(night: bool) {
    NIGHT_MODE.store(if night { 2 } else { 1 }, Ordering::Relaxed);
}

/// Android's night mode, once reported; `None` before the first report (a "system" theme then
/// keeps the theme resolution's fallback until the Kotlin side reports).
pub fn night_mode() -> Option<bool> {
    match NIGHT_MODE.load(Ordering::Relaxed) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// Android services backend. All behaviour comes from the `Services` trait defaults (no-ops) for
/// this increment, except the system theme: a "system" choice follows Android's night mode
/// ([`night_mode`], reported through `nativeSetNightMode`). See the module docs for the rest of
/// the deferred real-Android implementation.
pub struct VoidXBackend;

impl Services for VoidXBackend {
    /// Android's night mode, once the Kotlin side has reported it; `None` before that (the theme
    /// resolution keeps its fallback).
    fn system_dark(&self) -> Option<bool> {
        night_mode()
    }
}