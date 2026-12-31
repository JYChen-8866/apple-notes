//! Palette and type helpers — colours and sizes are taken 1:1 from apple-notes-prototype.html.

use gpui_kit::*;

pub const SIDEBAR_BG: u32 = 0xE9E8EA;
pub const SIDEBAR_SEL: u32 = 0xCECECF;
pub const LINE: u32 = 0xDFDFDF;
pub const CARD: u32 = 0xFEDF6E;
pub const INK: u32 = 0x1D1D1D;
pub const SECOND: u32 = 0x676767;
pub const SIDE_HDR: u32 = 0x737375;
pub const SIDE_COUNT: u32 = 0x8E8E91;
pub const TB_LINE: u32 = 0xE1E1E1;

pub fn c(hex: u32) -> Hsla {
    rgba((hex << 8) | 0xFF).into()
}

/// `hex` at `alpha` (0..=1).
pub fn ca(hex: u32, alpha: f32) -> Hsla {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    rgba((hex << 8) | a).into()
}

pub fn ui_font(weight: f32) -> Font {
    Font {
        family: ".SystemUIFont".into(),
        features: FontFeatures::default(),
        fallbacks: None,
        weight: FontWeight(weight),
        style: FontStyle::Normal,
    }
}

pub fn emoji_font() -> Font {
    Font {
        family: "Apple Color Emoji".into(),
        features: FontFeatures::default(),
        fallbacks: None,
        weight: FontWeight(400.0),
        style: FontStyle::Normal,
    }
}

pub trait Txt: Styled + Sized {
    /// System UI text (SF Pro / PingFang SC).
    fn ui(self, size: f32, weight: f32) -> Self {
        self.font(ui_font(weight)).text_size(px(size))
    }
    fn emoji(self, size: f32) -> Self {
        self.font(emoji_font()).text_size(px(size))
    }
}

impl<E: Styled> Txt for E {}
