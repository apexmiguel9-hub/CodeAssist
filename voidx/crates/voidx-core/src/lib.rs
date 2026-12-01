//! VoidX core workspace over the decoupled `figcraft-engine` and document crates.
//!
//! Keeps one persistent editing [`Session`] across Android surface recreations and editor mode
//! switches, mapping CodeAssist's active file paths to persistent VoidX document tabs.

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

/// Persistent VoidX workspace backing the Android PoC session.
pub struct VoidXWorkspace {
    pub session: Session,
    pub active_file_path: Option<String>,
    file_docs: HashMap<String, u64>,
    viewport_logical: (f64, f64),
}

impl VoidXWorkspace {
    /// Creates a new workspace with an initial empty-ready session and dark IDE theme.
    pub fn new() -> Self {
        figcraft_text::scan_system_fonts();
        let mut session = Session::empty();
        session.set_ui_dark(true);
        let _ = session.execute("file.new", &json!({ "name": "VoidX Studio" }));
        let mut ws = Self {
            session,
            active_file_path: None,
            file_docs: HashMap::new(),
            viewport_logical: (400.0, 600.0),
        };
        ws.seed_scene_if_empty("VoidX Studio", None);
        ws
    }

    /// Updates the logical viewport size in dp so engine fit/origin calculations stay accurate.
    pub fn set_viewport_logical(&mut self, vw: f64, vh: f64) {
        let vw = vw.max(1.0);
        let vh = vh.max(1.0);
        self.viewport_logical = (vw, vh);
        if let Ok(ds) = self.session.ds_mut() {
            ds.view.vw = vw;
            ds.view.vh = vh;
        }
    }

    /// Associates a CodeAssist file path with a persistent document tab inside `Session`.
    ///
    /// Switching away from VoidX mode and back to the same file switches back to its existing
    /// `DocState` (preserving nodes, selection, zoom/pan, and undo history).
    pub fn activate_file(&mut self, path: &str, text: Option<&str>) -> Result<Value, String> {
        if path.trim().is_empty() {
            return Ok(self.status_json());
        }
        let already_active = self.active_file_path.as_deref() == Some(path);
        self.active_file_path = Some(path.to_string());

        if let Some(&uid) = self.file_docs.get(path)
            && let Some(idx) = self.session.docs.iter().position(|d| d.uid == uid)
        {
            if !already_active {
                self.session
                    .execute("doc.switch", &json!({ "index": idx }))
                    .map_err(|e| e.to_string())?;
                self.sync_viewport_to_active();
            }
            return Ok(self.status_json());
        }

        let file_name = Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(path);

        self.session
            .execute("file.new", &json!({ "name": file_name }))
            .map_err(|e| e.to_string())?;
        if let Ok(ds) = self.session.ds() {
            self.file_docs.insert(path.to_string(), ds.uid);
        }
        self.sync_viewport_to_active();
        self.seed_scene_if_empty(file_name, text);
        Ok(self.status_json())
    }

    fn sync_viewport_to_active(&mut self) {
        let (vw, vh) = self.viewport_logical;
        if let Ok(ds) = self.session.ds_mut() {
            ds.view.vw = vw;
            ds.view.vh = vh;
        }
    }

    /// Populates a newly created PoC document with real engine nodes so the Vulkan canvas has
    /// immediate, interactive content tied to the active CodeAssist file.
    fn seed_scene_if_empty(&mut self, label: &str, text: Option<&str>) {
        let is_empty = self
            .session
            .doc()
            .ok()
            .and_then(|d| self.session.page().ok().and_then(|p| d.node(p)))
            .is_some_and(|page| page.children.is_empty());
        if !is_empty {
            return;
        }

        let line_count = text.map(|t| t.lines().count()).unwrap_or(0);
        let subtitle = if line_count > 0 {
            format!("{line_count} lines · VoidX PoC")
        } else {
            "VoidX Engine · Vulkan SurfaceView".to_string()
        };

        let frame_res = self.session.execute(
            "node.create",
            &json!({
                "type": "frame",
                "name": label,
                "x": 0.0,
                "y": 0.0,
                "width": 320.0,
                "height": 220.0,
                "props": {
                    "fill": "#1E222D",
                    "stroke": "#4F8EF7",
                    "strokeWeight": 2.0,
                    "cornerRadius": 16.0
                }
            }),
        );

        if let Ok(val) = frame_res
            && let Some(parent_id) = val.get("id").and_then(Value::as_u64)
        {
            let _ = self.session.execute(
                "node.create",
                &json!({
                    "type": "rectangle",
                    "name": "AccentBar",
                    "parent": parent_id,
                    "x": 20.0,
                    "y": 20.0,
                    "width": 280.0,
                    "height": 48.0,
                    "props": {
                        "fill": "#2C4270",
                        "cornerRadius": 10.0
                    }
                }),
            );
            let _ = self.session.execute(
                "node.create",
                &json!({
                    "type": "text",
                    "name": "FileTitle",
                    "parent": parent_id,
                    "x": 32.0,
                    "y": 32.0,
                    "text": label,
                    "props": {
                        "fill": "#F2F5FA",
                        "fontSize": 18.0
                    }
                }),
            );
            let _ = self.session.execute(
                "node.create",
                &json!({
                    "type": "text",
                    "name": "Subtitle",
                    "parent": parent_id,
                    "x": 24.0,
                    "y": 84.0,
                    "text": subtitle,
                    "props": {
                        "fill": "#9DB2D6",
                        "fontSize": 13.0
                    }
                }),
            );
            let _ = self.session.execute(
                "node.create",
                &json!({
                    "type": "ellipse",
                    "name": "NodePortA",
                    "parent": parent_id,
                    "x": 36.0,
                    "y": 132.0,
                    "width": 56.0,
                    "height": 56.0,
                    "props": {
                        "fill": "#4F8EF7"
                    }
                }),
            );
            let _ = self.session.execute(
                "node.create",
                &json!({
                    "type": "rectangle",
                    "name": "NodePortB",
                    "parent": parent_id,
                    "x": 124.0,
                    "y": 132.0,
                    "width": 160.0,
                    "height": 56.0,
                    "props": {
                        "fill": "#2E8B57",
                        "cornerRadius": 12.0
                    }
                }),
            );
        }
        // Clear undo baseline for the initial seed so user undo starts from user actions,
        // and fit the view cleanly inside the current viewport.
        if let Ok(ds) = self.session.ds_mut() {
            ds.history.undo.clear();
            ds.history.redo.clear();
            ds.zoom_to_fit();
        }
    }

    /// Executes either a VoidX workspace meta-command or a `figcraft_engine::Session` command.
    pub fn execute(&mut self, command: &str, params_json: &str) -> Result<Value, String> {
        let params: Value = if params_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(params_json).map_err(|e| format!("invalid JSON params: {e}"))?
        };

        match command {
            "voidx.status" => Ok(self.status_json()),
            "voidx.setActiveFile" => {
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "voidx.setActiveFile requires string `path`".to_string())?;
                let text = params.get("text").and_then(Value::as_str);
                self.activate_file(path, text)
            }
            "voidx.zoomFit" => {
                self.sync_viewport_to_active();
                self.session
                    .execute("view.zoomFit", &json!({}))
                    .map_err(|e| e.to_string())?;
                Ok(self.status_json())
            }
            _ => {
                let result = self
                    .session
                    .execute(command, &params)
                    .map_err(|e| e.to_string())?;
                Ok(json!({
                    "result": result,
                    "status": self.status_json(),
                }))
            }
        }
    }

    /// Feeds a single-pointer touch event (in logical dp coordinates) into `Session::pointer`.
    pub fn pointer(&mut self, kind: PointerKind, sx: f64, sy: f64) -> Result<(), String> {
        let (origin, zoom) = {
            let ds = self.session.ds().map_err(|e| e.to_string())?;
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
        self.session.pointer(&ev).map_err(|e| e.to_string())
    }

    /// Applies two-finger pan and pinch-zoom around logical focal coordinate `(focal_sx, focal_sy)`.
    pub fn pan_zoom(
        &mut self,
        dx_dp: f64,
        dy_dp: f64,
        scale_factor: f64,
        focal_sx: f64,
        focal_sy: f64,
    ) -> Result<(), String> {
        let ds = self.session.ds_mut().map_err(|e| e.to_string())?;
        let z = ds.view.zoom.max(1e-6);
        ds.view.cx -= dx_dp / z;
        ds.view.cy -= dy_dp / z;
        if scale_factor.is_finite() && (scale_factor - 1.0).abs() > 1e-4 && scale_factor > 0.0 {
            let origin = ds.view.origin();
            let anchor = (origin.0 + focal_sx / z, origin.1 + focal_sy / z);
            ds.view.set_zoom_at(z * scale_factor, anchor);
        }
        ds.revision += 1;
        Ok(())
    }

    /// Cancels any active pointer gesture (e.g. when a second finger lands or touch cancels).
    pub fn cancel_gesture(&mut self) {
        if self.session.tool.busy() {
            let _ = self.session.drop_gesture();
        }
    }

    pub fn tool(&self) -> ToolId {
        self.session.tool.tool
    }

    /// Returns a JSON snapshot of the active VoidX document and engine state.
    pub fn status_json(&self) -> Value {
        let mut base = self.session.status();
        let node_count = self
            .session
            .doc()
            .map(|d| d.nodes().count().saturating_sub(1))
            .unwrap_or(0);
        let (cx, cy, doc_uid) = self
            .session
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

impl Default for VoidXWorkspace {
    fn default() -> Self {
        Self::new()
    }
}
