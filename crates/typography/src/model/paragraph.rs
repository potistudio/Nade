//! Paragraph and text box settings.

use serde::{Deserialize, Serialize};

/// Line progression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum WritingMode {
	/// Horizontal lines stacked top to bottom.
	#[default]
	HorizontalTb,
	/// Vertical lines stacked right to left (縦書き).
	VerticalRl,
}

impl WritingMode {
	pub fn is_vertical(self) -> bool {
		matches!(self, Self::VerticalRl)
	}
}

/// What an area box does with text that does not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OverflowMode {
	/// Draw past the box.
	#[default]
	Visible,
	/// Hide anything outside the box.
	Clip,
	/// Reduce the font size until the text fits.
	ShrinkToFit,
}

/// Point text grows freely; area text wraps inside a box.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum BoxMode {
	/// Lines only break at explicit newlines.
	#[default]
	Point,
	/// Lines wrap at `width` (horizontal) or `height` (vertical). Sizes are px.
	Area {
		width: f32,
		height: f32,
		overflow: OverflowMode,
	},
}

/// Inline (along the line) alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TextAlign {
	#[default]
	Start,
	Center,
	End,
	/// Stretch every line except the last of a paragraph.
	Justify,
}

/// Block (across lines) alignment of the whole text inside its box / around its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum BlockAlign {
	#[default]
	Start,
	Center,
	End,
	/// The first line's baseline sits on the anchor (point text convention).
	FirstBaseline,
}

/// Distance between consecutive baselines.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum LineHeightMode {
	/// Multiple of the line's font size.
	Auto(f32),
	/// Pixels.
	Fixed(f32),
}

impl Default for LineHeightMode {
	fn default() -> Self {
		Self::Auto(1.2)
	}
}

impl LineHeightMode {
	/// The animatable scalar (multiplier or pixels).
	pub fn value(self) -> f32 {
		match self {
			Self::Auto(value) | Self::Fixed(value) => value,
		}
	}

	/// Same mode with a new scalar.
	pub fn with_value(self, value: f32) -> Self {
		match self {
			Self::Auto(_) => Self::Auto(value),
			Self::Fixed(_) => Self::Fixed(value),
		}
	}

	/// Baseline distance in px for a line whose largest font size is `font_size`.
	pub fn resolve(self, font_size: f32) -> f32 {
		match self {
			Self::Auto(multiplier) => multiplier * font_size,
			Self::Fixed(pixels) => pixels,
		}
	}
}

/// Where lines may wrap in area text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LineBreakMode {
	/// UAX #14 opportunities plus Japanese kinsoku (禁則) rules.
	#[default]
	Normal,
	/// Break between any two grapheme clusters.
	Anywhere,
}

/// Paragraph level layout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParagraphStyle {
	pub writing_mode: WritingMode,
	pub box_mode: BoxMode,
	pub alignment: TextAlign,
	pub block_alignment: BlockAlign,
	pub line_height: LineHeightMode,
	/// Extra px between paragraphs (explicit newlines).
	pub paragraph_spacing: f32,
	pub line_break: LineBreakMode,
	/// In vertical text, runs of ASCII digits up to this length are set tate-chu-yoko automatically.
	/// `0` disables it (opt-in, so existing vertical text is not reflowed); `2` is the usual choice.
	pub auto_tate_chu_yoko_digits: u8,
}

impl Default for ParagraphStyle {
	fn default() -> Self {
		Self {
			writing_mode: WritingMode::HorizontalTb,
			box_mode: BoxMode::Point,
			alignment: TextAlign::Start,
			// Legacy text layers are centered on the layer origin.
			block_alignment: BlockAlign::Center,
			line_height: LineHeightMode::default(),
			paragraph_spacing: 0.0,
			line_break: LineBreakMode::Normal,
			auto_tate_chu_yoko_digits: 0,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn line_height_resolves_per_mode() {
		assert!((LineHeightMode::Auto(1.5).resolve(20.0) - 30.0).abs() < 1e-5);
		assert_eq!(LineHeightMode::Fixed(42.0).resolve(20.0), 42.0);
		assert_eq!(LineHeightMode::Auto(1.0).with_value(2.0), LineHeightMode::Auto(2.0));
		assert_eq!(LineHeightMode::default().value(), 1.2);
	}

	#[test]
	fn box_mode_round_trips() {
		let mode = BoxMode::Area {
			width: 300.0,
			height: 200.0,
			overflow: OverflowMode::ShrinkToFit,
		};
		let json = serde_json::to_string(&mode).unwrap();
		assert_eq!(serde_json::from_str::<BoxMode>(&json).unwrap(), mode);
	}
}
