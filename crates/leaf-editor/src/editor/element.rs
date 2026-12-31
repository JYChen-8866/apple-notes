//! The editor element (gpui-kit style) and its presentation features.
//!
//! [`EditorState`](super::view::EditorState) is the entity that holds the document, selection,
//! editing, undo, menus and media; [`Editor`] is the `RenderOnce` element that draws it, with
//! builder options for which parts of the chrome the host shows. Every option is on by default:
//!
//! ```ignore
//! let state = cx.new(|cx| EditorState::from_markdown(md, "Title", 0, PageWidth::Standard, window, cx));
//! div().size_full().child(
//!     Editor::new(&state)
//!         .title(false)
//!         .outline(false)
//!         .toolbar(true),
//! )
//! ```

use gpui::*;

use super::view::EditorState;

/// Which parts of the editor a host shows, set on the [`Editor`] element. Every feature is on by
/// default; a host turns off what it doesn't want.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features {
    /// The page header: title, icon, cover and the properties/info row above the document.
    pub title: bool,
    /// The document outline (目录) and its pin.
    pub outline: bool,
    /// The floating toolbars for a text/table/image/file selection.
    pub toolbar: bool,
    /// Block handles, fold arrows and the empty-line "+" handle.
    pub handles: bool,
    /// The "/" slash menu and the "+" insert panel.
    pub slash_menu: bool,
    /// The right-click context menu.
    pub context_menu: bool,
    /// The page's overlay scrollbar.
    pub scrollbars: bool,
    /// The backlinks/reference list at the end of the page.
    pub refs: bool,
    /// The image / Mermaid zoom-and-pan viewer (lightbox).
    pub lightbox: bool,
    /// The page's icon and cover (添加图标 / 添加封面): a Markdown file has no syntax for them,
    /// so a host that stores its pages as Markdown turns them off.
    pub doc_face: bool,
}

impl Default for Features {
    fn default() -> Self {
        Self {
            title: true,
            outline: true,
            toolbar: true,
            handles: true,
            slash_menu: true,
            context_menu: true,
            scrollbars: true,
            refs: true,
            lightbox: true,
            doc_face: true,
        }
    }
}

/// The editor component, gpui-kit style: build an [`EditorState`] entity, then render it as an
/// element with builder options.
///
/// ```ignore
/// let state = cx.new(|cx| EditorState::new(window, cx));
/// div().size_full().child(Editor::new(&state).title(false).outline(false))
/// ```
#[derive(IntoElement)]
pub struct Editor {
    state: Entity<EditorState>,
    features: Features,
}

impl Editor {
    /// An editor element showing `state`.
    pub fn new(state: &Entity<EditorState>) -> Self {
        Self { state: state.clone(), features: Features::default() }
    }

    /// Shows or hides the page title, icon, cover and info row (shown by default).
    pub fn title(mut self, on: bool) -> Self {
        self.features.title = on;
        self
    }

    /// Shows or hides the document outline (shown by default).
    pub fn outline(mut self, on: bool) -> Self {
        self.features.outline = on;
        self
    }

    /// Shows or hides the floating selection toolbars (table, image, file, formatting; shown by default).
    pub fn toolbar(mut self, on: bool) -> Self {
        self.features.toolbar = on;
        self
    }

    /// Shows or hides block handles, fold arrows and the empty-line "+" handle (shown by default).
    pub fn handles(mut self, on: bool) -> Self {
        self.features.handles = on;
        self
    }

    /// Enables or disables the "/" slash menu and the "+" insert panel (on by default).
    pub fn slash_menu(mut self, on: bool) -> Self {
        self.features.slash_menu = on;
        self
    }

    /// Enables or disables the right-click context menu (on by default).
    pub fn context_menu(mut self, on: bool) -> Self {
        self.features.context_menu = on;
        self
    }

    /// Shows or hides the page's overlay scrollbar (shown by default).
    pub fn scrollbars(mut self, on: bool) -> Self {
        self.features.scrollbars = on;
        self
    }

    /// Shows or hides the backlinks/reference list at the end of the page (shown by default).
    pub fn refs(mut self, on: bool) -> Self {
        self.features.refs = on;
        self
    }

    /// Enables or disables the image / Mermaid viewer (lightbox, on by default).
    pub fn lightbox(mut self, on: bool) -> Self {
        self.features.lightbox = on;
        self
    }

    /// Shows or hides 添加图标 / 添加封面 (shown by default; a Markdown-backed host turns them off).
    pub fn doc_face(mut self, on: bool) -> Self {
        self.features.doc_face = on;
        self
    }
}

impl RenderOnce for Editor {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let features = self.features;
        self.state.update(cx, |state, cx| {
            state.features = features;
            // Upstream paints the document surface in the app shell; the editor element
            // supplies it here so the page is light/dark paper rather than the window's
            // empty surface.
            div()
                .size_full()
                .rounded(px(14.0))
                .bg(crate::editor_theme::Theme::bg_body())
                .child(state.render_view(window, cx))
                .into_any_element()
        })
    }
}

/// A minimal `Render` host for tests that need the editor inside a GPUI test window.
#[cfg(test)]
pub(crate) struct TestHost {
    pub state: Entity<EditorState>,
}

#[cfg(test)]
impl Render for TestHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(Editor::new(&self.state))
    }
}
