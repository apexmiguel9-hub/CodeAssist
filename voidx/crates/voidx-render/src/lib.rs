//! VoidX CPU canvas rasterizer wrapping `figcraft-render` and `tiny-skia`.
//!
//! Rasterizes the active `figcraft_doc::Document` page into an sRGB RGBA8 buffer (with selection
//! outlines drawn cleanly on top) ready for upload to a `wgpu` GPU texture.

pub use figcraft_render::{self as engine_render, Options, Retained, View, Work};
pub use tiny_skia;

use std::sync::Arc;

use figcraft_color::Color;
use figcraft_doc::{Document, NodeId};
use tiny_skia::{Color as TsColor, IntRect, Paint, PathBuilder, Pixmap, Stroke, Transform};

/// Rasterized frame ready for GPU upload.
pub struct RasterFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub work: &'static str,
}

/// Stateful CPU canvas rasterizer backed by `figcraft_render::Retained`.
#[derive(Default)]
pub struct CanvasRasterizer {
    retained: Retained,
}

impl CanvasRasterizer {
    pub fn clear(&mut self) {
        self.retained.clear();
    }

    /// Renders `view` of `page` into an sRGB RGBA8 buffer of exact dimensions `(view.width, view.height)`
    /// and draws selection bounding boxes on top without dirtying the retained cache.
    pub fn rasterize(
        &mut self,
        doc: &Arc<Document>,
        page: NodeId,
        view: &View,
        selection: &[NodeId],
    ) -> Option<RasterFrame> {
        let w = view.width.max(1);
        let h = view.height.max(1);
        let opts = Options {
            lod: true,
            magnified_image_pixels: true,
            ..Default::default()
        };
        let (snapped, pix, work) = self.retained.render(doc, page, view, &opts)?;
        let crop_rect = IntRect::from_xywh(0, 0, w.min(pix.width()), h.min(pix.height()))?;
        let mut frame_pix = pix.clone_rect(crop_rect).or_else(|| Pixmap::new(w, h))?;

        if !doc.color_profile.is_srgb() {
            figcraft_render::to_srgb(&mut frame_pix, doc.color_profile);
        }

        draw_selection_outlines(&mut frame_pix, doc, &snapped, selection);

        let work_label = match work {
            Work::Reused => "reused",
            Work::Partial { .. } => "partial",
            Work::Full => "full",
        };
        Some(RasterFrame {
            width: frame_pix.width(),
            height: frame_pix.height(),
            rgba: frame_pix.take(),
            work: work_label,
        })
    }
}

fn draw_selection_outlines(
    pix: &mut Pixmap,
    doc: &Document,
    view: &View,
    selection: &[NodeId],
) {
    if selection.is_empty() {
        return;
    }
    let scale = view.scale.max(1e-6);
    let mut paint = Paint::default();
    paint.set_color(TsColor::from_rgba8(79, 142, 247, 255));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: 2.0,
        ..Default::default()
    };

    for &id in selection {
        let Some(bounds) = doc.world_bounds(id) else {
            continue;
        };
        let x0 = ((bounds.x0 - view.origin.0) * scale) as f32;
        let y0 = ((bounds.y0 - view.origin.1) * scale) as f32;
        let x1 = ((bounds.x1 - view.origin.0) * scale) as f32;
        let y1 = ((bounds.y1 - view.origin.1) * scale) as f32;
        let Some(rect) = tiny_skia::Rect::from_ltrb(x0, y0, x1, y1) else {
            continue;
        };
        let mut pb = PathBuilder::new();
        pb.push_rect(rect);
        if let Some(path) = pb.finish() {
            pix.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }
}

/// Fallback solid clear color when no document is active.
pub fn fallback_clear_color() -> Color {
    Color::DARK_PAGE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_with_zero_nodes_rasterizes_its_background() {
        let doc = Arc::new(Document::new("Empty"));
        let page = doc.pages[0];
        let view = View {
            origin: (0.0, 0.0),
            scale: 1.0,
            width: 32,
            height: 32,
        };
        let mut rasterizer = CanvasRasterizer::default();
        let frame = rasterizer
            .rasterize(&doc, page, &view, &[])
            .expect("an empty page must still rasterize");

        assert_eq!((frame.width, frame.height), (32, 32));
        assert_eq!(frame.rgba.len(), 32 * 32 * 4);
        let first = &frame.rgba[0..4];
        assert!(
            frame.rgba.chunks_exact(4).all(|px| px == first),
            "an empty canvas must be a uniform page background, not uninitialized pixels"
        );
        assert_eq!(first[3], 255, "the page background must be opaque");
    }
}
