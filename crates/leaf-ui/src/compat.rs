//! Shims for the quiet.md GPUI patch series when building against the official
//! GPUI 0.3.0 crates: the small pieces of API the editor uses that upstream
//! GPUI keeps private or does not have. Features that only need those patches
//! for polish degrade gracefully (no hollow-image atlas reuse, uniform text
//! row heights, no system edit menu, no whiteboard glyph outlines).
#![allow(dead_code, unused_variables)]

use gpui::*;

/// Input purposes on touch keyboards; official GPUI has no keyboard kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyboardKind {
    Text,
    Number,
    Email,
}

/// The item of a system edit menu.
#[derive(Clone, Debug)]
pub struct EditMenuItem {
    pub label: SharedString,
    pub paste: bool,
}

/// A glyph outline command in font units, y down.
#[derive(Clone, Copy, Debug)]
pub enum GlyphOutlineCmd {
    MoveTo([f32; 2]),
    LineTo([f32; 2]),
    QuadTo([f32; 2], [f32; 2]),
    CubicTo([f32; 2], [f32; 2], [f32; 2]),
    Close,
}

/// Paint a wrapped line with explicit row tops. Official GPUI only paints with a
/// uniform line height; the first row's top is honoured and the rest get the
/// uniform height (inline formulas/buttons lose their taller rows).
pub trait WrappedLineCompat {
    fn paint_rows(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        row_tops: &[Pixels],
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
    ) -> anyhow::Result<()>;
    fn paint_background_rows(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        row_tops: &[Pixels],
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
    ) -> anyhow::Result<()>;
}

impl WrappedLineCompat for WrappedLine {
    fn paint_rows(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        row_tops: &[Pixels],
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
    ) -> anyhow::Result<()> {
        let top = row_tops.first().copied().unwrap_or_default();
        let _ = self.paint(point(origin.x, origin.y + top), line_height, align, bounds, window, cx);
        Ok(())
    }

    fn paint_background_rows(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        row_tops: &[Pixels],
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
    ) -> anyhow::Result<()> {
        let top = row_tops.first().copied().unwrap_or_default();
        let _ = self.paint_background(point(origin.x, origin.y + top), line_height, align, bounds, window, cx);
        Ok(())
    }
}

/// The list extras quiet.md's GPUI adds (overdraw tuning, pinning an item while
/// zooming, estimated scrollbar metrics for a virtual list).
pub trait ListStateCompat {
    fn set_overdraw(&self, overdraw: Pixels);
    fn keep_at(&self, ix: usize, share: f32, y: Pixels);
    fn estimated_scroll_metrics(&self) -> (Pixels, Pixels, Pixels);
    fn scroll_to_estimated_offset(&self, offset: Pixels);
}

impl ListStateCompat for ListState {
    fn set_overdraw(&self, _overdraw: Pixels) {}

    fn keep_at(&self, ix: usize, _share: f32, _y: Pixels) {
        self.scroll_to_reveal_item(ix);
    }

    fn estimated_scroll_metrics(&self) -> (Pixels, Pixels, Pixels) {
        let view = self.viewport_bounds().size.height;
        let offset = -self.scroll_px_offset_for_scrollbar().y;
        let content = self.max_offset_for_scrollbar().y + view;
        (offset, content, view)
    }

    fn scroll_to_estimated_offset(&self, offset: Pixels) {
        let max = self.max_offset_for_scrollbar().y;
        let y = -offset.clamp(px(0.), max);
        self.set_offset_from_scrollbar(point(px(0.), y));
    }
}

/// RenderImage helpers from the image patches: scale factor, hollow uploads and
/// pulling frames back out.
pub trait RenderImageCompat {
    fn with_scale_factor(self, scale: f32) -> Self;
    fn into_frames(self) -> Vec<image::Frame>;
    fn hollow(&self) -> Option<RenderImage>;
    fn is_hollow(&self) -> bool;
}

impl RenderImageCompat for RenderImage {
    fn with_scale_factor(self, _scale: f32) -> Self {
        self
    }

    fn into_frames(self) -> Vec<image::Frame> {
        Vec::new()
    }

    fn hollow(&self) -> Option<RenderImage> {
        None
    }

    fn is_hollow(&self) -> bool {
        false
    }
}

/// `Img::load_visible_only`: official GPUI loads images when laid out.
pub trait ImgCompat {
    fn load_visible_only(self) -> Self;
}

impl ImgCompat for Img {
    fn load_visible_only(self) -> Self {
        self
    }
}

/// Clipboard strings with HTML alongside the text.
pub trait ClipboardStringCompat {
    fn with_html(self, html: String) -> Self;
}

impl ClipboardStringCompat for ClipboardString {
    fn with_html(self, _html: String) -> Self {
        self
    }
}

/// Window helpers from the patches: tab stops, IME active flag, missing atlas
/// images, system edit menu.
pub trait WindowCompat {
    fn tab_stops(&mut self) -> Vec<FocusHandle>;
    fn set_ime_active(&mut self, active: bool);
    fn take_missing_images(&mut self) -> Vec<ImageId>;
    fn hide_cursor_until_mouse_moves(&self);
}

impl WindowCompat for Window {
    fn tab_stops(&mut self) -> Vec<FocusHandle> {
        Vec::new()
    }

    fn set_ime_active(&mut self, _active: bool) {}

    fn take_missing_images(&mut self) -> Vec<ImageId> {
        Vec::new()
    }

    fn hide_cursor_until_mouse_moves(&self) {}
}

/// Text-system glyph outlines for the whiteboard's vector renderer. Official
/// GPUI keeps glyph outlines private; boards draw their text through GPUI's
/// normal text painting instead (rotated/outlined labels are left out).
pub trait TextSystemCompat {
    fn glyph_outline(&self, font_id: FontId, glyph_id: GlyphId) -> Option<Vec<GlyphOutlineCmd>>;
}

impl TextSystemCompat for WindowTextSystem {
    fn glyph_outline(&self, _font_id: FontId, _glyph_id: GlyphId) -> Option<Vec<GlyphOutlineCmd>> {
        None
    }
}

pub trait TextSystemCompat2 {
    fn glyph_outline(&self, font_id: FontId, glyph_id: GlyphId) -> Option<Vec<GlyphOutlineCmd>>;
}

impl TextSystemCompat2 for TextSystem {
    fn glyph_outline(&self, _font_id: FontId, _glyph_id: GlyphId) -> Option<Vec<GlyphOutlineCmd>> {
        None
    }
}
