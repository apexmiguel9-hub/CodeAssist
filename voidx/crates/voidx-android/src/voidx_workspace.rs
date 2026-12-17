//! `VoidXWorkspace`: the render-thread owner of the VoidX UI stack.
//!
//! Owns [`FigApp`] (which owns the single [`Session`] by value) plus the UI-agnostic
//! [`SessionAdapter`] from `voidx-core`. This struct lives EXCLUSIVELY on the render thread:
//! `FigApp` is `!Send` (it holds `Box<dyn Services>` and other trait objects), so nothing here
//! crosses a thread boundary. JNI talks to it only through the command queue and the status
//! snapshot in `session_host`.

use figcraft_ui_egui::{FigApp, Services};
use serde_json::Value;
use voidx_core::engine::PointerKind;
use voidx_core::SessionAdapter;

/// Render-thread owner of the FigApp UI (which owns the one `Session`) and the CodeAssist
/// file-path adapter. Not `Send`; confined to the render thread.
pub struct VoidXWorkspace {
    /// The original VoidXStudio UI. Owns the single `Session` by value (`FigApp.session`).
    pub fig_app: FigApp,
    /// UI-agnostic adapter: file-path → document-tab mapping and `voidx.*` meta-commands.
    /// Borrows the `Session` through `fig_app.session`; never owns it.
    adapter: SessionAdapter,
}

impl VoidXWorkspace {
    /// Creates the initial engine-only [`Session`], hands it to `FigApp::new` (which takes
    /// ownership), and pairs it with a fresh adapter. No UI rendering happens here.
    pub fn new(services: Box<dyn Services>) -> Self {
        let session = SessionAdapter::create_session();
        let fig_app = FigApp::new(session, services);
        Self { fig_app, adapter: SessionAdapter::new() }
    }

    /// Runs a `voidx.*` meta-command or an engine command, operating on the borrowed
    /// `fig_app.session`. Disjoint field borrows: `adapter` (mut) and `fig_app.session` (mut).
    pub fn execute(&mut self, command: &str, params_json: &str) -> Result<Value, String> {
        let Self { fig_app, adapter } = self;
        adapter.execute(&mut fig_app.session, command, params_json)
    }

    /// JSON status snapshot of the active document and engine state, for the JNI status channel.
    pub fn status_json(&self) -> Value {
        self.adapter.status_json(&self.fig_app.session)
    }

    /// Updates the logical viewport (dp) so engine fit/origin calculations stay accurate.
    pub fn set_viewport_logical(&mut self, vw: f64, vh: f64) {
        let Self { fig_app, adapter } = self;
        adapter.set_viewport_logical(&mut fig_app.session, vw, vh);
    }

    /// Feeds a single-pointer touch event (logical dp) into the session.
    pub fn pointer(&mut self, kind: PointerKind, sx: f64, sy: f64) -> Result<(), String> {
        let Self { fig_app, adapter } = self;
        adapter.pointer(&mut fig_app.session, kind, sx, sy)
    }

    /// Two-finger pan and pinch-zoom around a logical focal point (dp).
    #[allow(clippy::too_many_arguments)]
    pub fn pan_zoom(
        &mut self,
        dx_dp: f64,
        dy_dp: f64,
        scale_factor: f64,
        focal_sx: f64,
        focal_sy: f64,
    ) -> Result<(), String> {
        let Self { fig_app, adapter } = self;
        adapter.pan_zoom(&mut fig_app.session, dx_dp, dy_dp, scale_factor, focal_sx, focal_sy)
    }

    /// Cancels any active pointer gesture.
    pub fn cancel_gesture(&mut self) {
        let Self { fig_app, adapter } = self;
        adapter.cancel_gesture(&mut fig_app.session);
    }
}