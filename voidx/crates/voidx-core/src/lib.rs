//! VoidX core session adapter over the decoupled `figcraft-engine` and document crates.
//!
//! UI-agnostic: [`SessionAdapter`] maps CodeAssist's active file paths to persistent VoidX
//! document tabs and exposes the `voidx.*` meta-commands, operating over a BORROWED
//! [`Session`]. It does NOT own the Session and has no egui/UI dependency. The Session owner
//! is `FigApp` (in the Android host), which lends `&mut Session` to the adapter per frame.

pub use figcraft_color as color;
pub use figcraft_doc as doc;
pub use figcraft_engine as engine;
pub use figcraft_format as format;
pub use figcraft_geom as geom;
pub use figcraft_layout as layout;
pub use figcraft_pathops as pathops;
pub use figcraft_text as text;

use std::collections::HashMap;
use std::path::Path;

use engine::{PointerEvent, PointerKind, Session, ToolId};
use serde_json::{Value, json};

/// UI-agnostic adapter that maps CodeAssist file paths to VoidX document tabs and runs the
/// `voidx.*` meta-commands. Borrows the [`Session`]; never owns it and never touches egui.
pub struct SessionAdapter {
    active_file_path: Option<String>,
    file_docs: HashMap<String, u64>,
    viewport_logical: (f64, f64),
}

impl Default for SessionAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionAdapter {
    /// Empty adapter (no active file, no document map, default viewport).
    pub fn new() -> Self {
        Self { active_file_path: None, file_docs: HashMap::new(), viewport_logical: (400.0, 600.0) }
    }

    /// Creates the initial engine-only [`Session`]: scans system fonts, an empty session, dark
    /// IDE theme and one blank document. No UI. The caller hands it to `FigApp::new`, which
    /// takes ownership.
    pub fn create_session() -> Session {
        figcraft_text::scan_system_fonts();
        let mut session = Session::empty();
        session.set_ui_dark(true);
        // Dark interface by default (dark grey chrome, not only dark pages): the integration has
        // no windowing stack to report a system theme, so the engine's "system" default resolved
        // to light — white menus and popovers over dark pages. View ▸ Theme still overrides it
        // for the session; a "system" choice follows Android's night mode through the backend's
        // `system_dark()` (reported by `nativeSetNightMode`).
        session.prefs.theme = "dark".into();
        let _ = session.execute("file.new", &json!({ "name": "VoidX Studio" }));
        session
    }

    /// Updates the logical viewport size in dp so engine fit/origin calculations stay accurate.
    pub fn set_viewport_logical(&mut self, session: &mut Session, vw: f64, vh: f64) {
        let vw = vw.max(1.0);
        let vh = vh.max(1.0);
        self.viewport_logical = (vw, vh);
        self.sync_viewport_to_active(session);
    }

    /// Associates a CodeAssist file path with a persistent document tab inside `session`.
    ///
    /// Switching away from VoidX mode and back to the same file switches back to its existing
    /// `DocState` (preserving nodes, selection, zoom/pan, and undo history).
    ///
    /// A file opened for the first time gets a new document with only its page: a real empty
    /// canvas. The text is not parsed in this delivery, so no visual nodes are derived from it.
    pub fn activate_file(&mut self, session: &mut Session, path: &str, _text: Option<&str>) -> Result<Value, String> {
        if path.trim().is_empty() {
            return Ok(self.status_json(session));
        }
        let already_active = self.active_file_path.as_deref() == Some(path);
        self.active_file_path = Some(path.to_string());

        if let Some(&uid) = self.file_docs.get(path)
            && let Some(idx) = session.docs.iter().position(|d| d.uid == uid)
        {
            if !already_active {
                session.execute("doc.switch", &json!({ "index": idx })).map_err(|e| e.to_string())?;
                self.sync_viewport_to_active(session);
            }
            return Ok(self.status_json(session));
        }

        let file_name = Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(path);

        session.execute("file.new", &json!({ "name": file_name })).map_err(|e| e.to_string())?;
        if let Ok(ds) = session.ds() {
            self.file_docs.insert(path.to_string(), ds.uid);
        }
        self.sync_viewport_to_active(session);
        Ok(self.status_json(session))
    }

    fn sync_viewport_to_active(&self, session: &mut Session) {
        let (vw, vh) = self.viewport_logical;
        if let Ok(ds) = session.ds_mut() {
            ds.view.vw = vw;
            ds.view.vh = vh;
        }
    }

    /// Executes either a VoidX adapter meta-command or a `figcraft_engine::Session` command.
    pub fn execute(&mut self, session: &mut Session, command: &str, params_json: &str) -> Result<Value, String> {
        let params: Value = if params_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(params_json).map_err(|e| format!("invalid JSON params: {e}"))?
        };

        match command {
            "voidx.status" => Ok(self.status_json(session)),
            "voidx.setActiveFile" => {
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "voidx.setActiveFile requires string `path`".to_string())?;
                let text = params.get("text").and_then(Value::as_str);
                self.activate_file(session, path, text)
            }
            "voidx.zoomFit" => {
                self.sync_viewport_to_active(session);
                session.execute("view.zoomFit", &json!({})).map_err(|e| e.to_string())?;
                Ok(self.status_json(session))
            }
            _ => {
                let result = session.execute(command, &params).map_err(|e| e.to_string())?;
                Ok(json!({
                    "result": result,
                    "status": self.status_json(session),
                }))
            }
        }
    }

    /// Feeds a single-pointer touch event (in logical dp coordinates) into `Session::pointer`.
    pub fn pointer(&self, session: &mut Session, kind: PointerKind, sx: f64, sy: f64) -> Result<(), String> {
        let (origin, zoom) = {
            let ds = session.ds().map_err(|e| e.to_string())?;
            (ds.view.origin(), ds.view.zoom.max(1e-6))
        };
        let x = origin.0 + sx / zoom;
        let y = origin.1 + sy / zoom;
        let ev = PointerEvent {
            kind,
            x,
            y,
            sx,
            sy,
            shift: false,
            alt: false,
            cmd: false,
            ctrl: false,
            zoom,
            pressure: None,
        };
        session.pointer(&ev).map_err(|e| e.to_string())
    }

    /// Applies two-finger pan and pinch-zoom around logical focal coordinate `(focal_sx, focal_sy)`.
    #[allow(clippy::too_many_arguments)]
    pub fn pan_zoom(
        &self,
        session: &mut Session,
        dx_dp: f64,
        dy_dp: f64,
        scale_factor: f64,
        focal_sx: f64,
        focal_sy: f64,
    ) -> Result<(), String> {
        let ds = session.ds_mut().map_err(|e| e.to_string())?;
        let z = ds.view.zoom.max(1e-6);
        ds.view.cx -= dx_dp / z;
        ds.view.cy -= dy_dp / z;
        if scale_factor.is_finite() && (scale_factor - 1.0).abs() > 1e-4 {
            let origin = ds.view.origin();
            let anchor = (origin.0 + focal_sx / z, origin.1 + focal_sy / z);
            ds.view.set_zoom_at(z * scale_factor, anchor);
        }
        ds.revision += 1;
        Ok(())
    }

    /// Cancels any active pointer gesture (e.g. when a second finger lands or touch cancels).
    pub fn cancel_gesture(&self, session: &mut Session) {
        if session.tool.busy() {
            let _ = session.drop_gesture();
        }
    }

    /// The active tool id.
    pub fn tool(&self, session: &Session) -> ToolId {
        session.tool.tool
    }

    /// Returns a JSON snapshot of the active VoidX document and engine state.
    pub fn status_json(&self, session: &Session) -> Value {
        let mut base = session.status();
        let node_count = session.doc().map(|d| d.nodes().count().saturating_sub(1)).unwrap_or(0);
        let (cx, cy, doc_uid) = session
            .ds()
            .map(|ds| (ds.view.cx, ds.view.cy, ds.uid))
            .unwrap_or((0.0, 0.0, 0));
        if let Some(obj) = base.as_object_mut() {
            obj.insert("activeFile".into(), json!(self.active_file_path));
            obj.insert("docUid".into(), json!(doc_uid));
            obj.insert("nodeCount".into(), json!(node_count));
            obj.insert("cx".into(), json!(cx));
            obj.insert("cy".into(), json!(cy));
        }
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a fresh (session, adapter) pair for tests, mirroring how the Android host creates
    /// the session before handing it to FigApp.
    fn setup() -> (Session, SessionAdapter) {
        (SessionAdapter::create_session(), SessionAdapter::new())
    }

    fn node_count(session: &Session, adapter: &SessionAdapter) -> u64 {
        adapter.status_json(session)["nodeCount"].as_u64().unwrap_or(u64::MAX)
    }

    fn doc_uid(session: &Session, adapter: &SessionAdapter) -> u64 {
        adapter.status_json(session)["docUid"].as_u64().unwrap_or(0)
    }

    #[test]
    fn new_workspace_has_no_demo_scene() {
        let (mut session, adapter) = setup();
        let status = adapter.status_json(&session);
        assert_eq!(status["nodeCount"].as_u64(), Some(0));
        assert_eq!(status["documents"].as_u64(), Some(1));

        let doc = session.doc().expect("initial document exists");
        let page = session.page().expect("initial page exists");
        let page_node = doc.node(page).expect("initial page is a node");
        assert!(
            page_node.children.is_empty(),
            "the initial document must contain only its empty page"
        );
    }

    #[test]
    fn empty_kt_opens_a_page_with_no_nodes() {
        let (mut session, mut adapter) = setup();
        adapter.activate_file(&mut session, "/tmp/Empty.kt", Some("")).unwrap();
        assert_eq!(node_count(&session, &adapter), 0);
        assert_eq!(adapter.status_json(&session)["activeFile"], "/tmp/Empty.kt");
    }

    #[test]
    fn package_and_imports_kt_opens_empty() {
        let (mut session, mut adapter) = setup();
        let text = "package dev.ide.sample\n\nimport androidx.compose.runtime.Composable\n";
        adapter.activate_file(&mut session, "/tmp/Headers.kt", Some(text)).unwrap();
        assert_eq!(node_count(&session, &adapter), 0);
    }

    #[test]
    fn empty_composable_kt_opens_empty() {
        let (mut session, mut adapter) = setup();
        let text = "package dev.ide.sample\n\n@Composable\nfun Main() {}\n";
        adapter.activate_file(&mut session, "/tmp/Main.kt", Some(text)).unwrap();
        assert_eq!(node_count(&session, &adapter), 0);
    }

    #[test]
    fn compose_content_kt_opens_empty_without_deriving_nodes() {
        let (mut session, mut adapter) = setup();
        let text = "package dev.ide.sample\n\n@Composable\nfun Main() {\n    Column { Text(\"Hola\") }\n}\n";
        adapter.activate_file(&mut session, "/tmp/Compose.kt", Some(text)).unwrap();
        assert_eq!(node_count(&session, &adapter), 0);
    }

    #[test]
    fn reopening_a_file_switches_back_to_its_own_document() {
        let (mut session, mut adapter) = setup();
        adapter.activate_file(&mut session, "/tmp/A.kt", Some("")).unwrap();
        let a_uid = doc_uid(&session, &adapter);
        assert_eq!(node_count(&session, &adapter), 0);

        adapter
            .execute(&mut session, "node.create", r#"{"type":"rectangle","x":10.0,"y":10.0,"width":40.0,"height":40.0}"#)
            .unwrap();
        assert_eq!(node_count(&session, &adapter), 1);

        adapter.activate_file(&mut session, "/tmp/B.kt", Some("")).unwrap();
        assert_eq!(node_count(&session, &adapter), 0);
        assert_ne!(doc_uid(&session, &adapter), a_uid);

        adapter.activate_file(&mut session, "/tmp/A.kt", Some("")).unwrap();
        assert_eq!(doc_uid(&session, &adapter), a_uid);
        assert_eq!(node_count(&session, &adapter), 1);
    }

    #[test]
    fn pan_and_zoom_stay_valid_with_zero_nodes() {
        let (mut session, mut adapter) = setup();
        adapter.activate_file(&mut session, "/tmp/Empty.kt", Some("")).unwrap();
        adapter.set_viewport_logical(&mut session, 400.0, 800.0);
        let (cx, cy) = {
            let ds = session.ds().unwrap();
            (ds.view.cx, ds.view.cy)
        };
        adapter.pan_zoom(&mut session, 20.0, 10.0, 1.0, 100.0, 100.0).unwrap();
        let ds = session.ds().unwrap();
        assert_ne!((ds.view.cx, ds.view.cy), (cx, cy));
        assert!(ds.view.zoom.is_finite() && ds.view.zoom > 0.0);
        assert_eq!(node_count(&session, &adapter), 0);
    }
}