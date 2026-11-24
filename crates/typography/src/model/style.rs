//! Character level styling and partial overrides.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::font::{FontSpec, FontVariationAxisValue, OpenTypeFeatures};

/// Default font size in pixels (matches the legacy `TextObject`).
pub const DEFAULT_FONT_SIZE: f32 = 48.0;

/// Case conversion applied before shaping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TextTransform {
	#[default]
	None,
	Uppercase,
	Lowercase,
	/// Uses the font's `smcp` feature, or synthesizes scaled capitals when it is missing.
	SmallCaps,
}

/// Glyph orientation inside vertical text. Ignored for horizontal writing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TextOrientation {
	/// CJK upright, Latin and other horizontal scripts rotated sideways (UAX #50).
	#[default]
	Mixed,
	/// Every glyph upright.
	Upright,
	/// Every glyph rotated 90° clockwise.
	Sideways,
}

/// Underline / strikethrough.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TextDecoration {
	pub underline: bool,
	pub strikethrough: bool,
	/// `None` uses the glyph fill color.
	pub color: Option<[f32; 4]>,
	/// Line thickness in px. `0.0` = automatic (font metric, about 1/14 em).
	pub thickness: f32,
}

impl TextDecoration {
	pub fn is_visible(&self) -> bool {
		self.underline || self.strikethrough
	}
}

/// Every per-character style property.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CharacterStyle {
	pub font: FontSpec,
	/// Pixels (ppem).
	pub font_size: f32,
	/// Extra advance in 1/1000 em, applied after every character.
	pub tracking: f32,
	/// Horizontal glyph scale factor (1.0 = 100 %).
	pub horizontal_scale: f32,
	/// Vertical glyph scale factor (1.0 = 100 %).
	pub vertical_scale: f32,
	/// Pixels, positive moves glyphs up (towards the line's ascender).
	pub baseline_shift: f32,
	/// Synthetic emboldening in px of outline expansion. `0.0` = off.
	pub faux_bold: f32,
	/// Synthetic slant in degrees. `0.0` = off.
	pub faux_italic: f32,
	pub text_transform: TextTransform,
	pub features: OpenTypeFeatures,
	pub text_orientation: TextOrientation,
	/// Lays this run horizontally inside vertical text (縦中横).
	pub tate_chu_yoko: bool,
	pub decoration: TextDecoration,
	/// Solid fill override. `None` uses `TextAppearance::fill`.
	pub fill_color: Option<[f32; 4]>,
}

impl Default for CharacterStyle {
	fn default() -> Self {
		Self {
			font: FontSpec::default(),
			font_size: DEFAULT_FONT_SIZE,
			tracking: 0.0,
			horizontal_scale: 1.0,
			vertical_scale: 1.0,
			baseline_shift: 0.0,
			faux_bold: 0.0,
			faux_italic: 0.0,
			text_transform: TextTransform::None,
			features: OpenTypeFeatures::default(),
			text_orientation: TextOrientation::Mixed,
			tate_chu_yoko: false,
			decoration: TextDecoration::default(),
			fill_color: None,
		}
	}
}

impl CharacterStyle {
	/// Tracking converted to pixels at this style's font size.
	pub fn tracking_px(&self) -> f32 {
		self.tracking * self.font_size / 1000.0
	}
}

/// A partial [`CharacterStyle`]: `Some` fields replace the base value.
///
/// Used for rich text spans and for inspector edits that touch a single property of a mixed
/// selection. Setting `font_family` without `font_custom_path` clears the base custom path so
/// the new family actually takes effect.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CharacterStylePatch {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub font_family: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub font_weight: Option<u16>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub italic: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub font_custom_path: Option<PathBuf>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub fallback_families: Option<Vec<String>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub variations: Option<Vec<FontVariationAxisValue>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub font_size: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tracking: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub horizontal_scale: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub vertical_scale: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub baseline_shift: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub faux_bold: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub faux_italic: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub text_transform: Option<TextTransform>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub kerning: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub proportional_metrics: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tabular_figures: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub ligatures: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub small_caps: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub text_orientation: Option<TextOrientation>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tate_chu_yoko: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub underline: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub strikethrough: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub decoration_color: Option<[f32; 4]>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub decoration_thickness: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub fill_color: Option<[f32; 4]>,
}

/// Copies every `Some` field of `$from` into `$into`.
macro_rules! merge_fields {
	($into:expr, $from:expr, $($field:ident),* $(,)?) => {
		$(
			if let Some(value) = &$from.$field {
				$into.$field = Some(value.clone());
			}
		)*
	};
}

impl CharacterStylePatch {
	pub fn is_empty(&self) -> bool {
		self == &Self::default()
	}

	/// Layers `other` on top of `self` (`other` wins), so applying the result equals applying
	/// `self` then `other`.
	pub fn merge(&mut self, other: &Self) {
		merge_fields!(
			self,
			other,
			font_family,
			font_weight,
			italic,
			font_custom_path,
			fallback_families,
			variations,
			font_size,
			tracking,
			horizontal_scale,
			vertical_scale,
			baseline_shift,
			faux_bold,
			faux_italic,
			text_transform,
			kerning,
			proportional_metrics,
			tabular_figures,
			ligatures,
			small_caps,
			text_orientation,
			tate_chu_yoko,
			underline,
			strikethrough,
			decoration_color,
			decoration_thickness,
			fill_color,
		);
		// Same as applying both in turn: a new family without a path drops the older path.
		if other.font_family.is_some() && other.font_custom_path.is_none() {
			self.font_custom_path = None;
		}
	}

	/// Writes every `Some` field into `style`.
	pub fn apply_to(&self, style: &mut CharacterStyle) {
		if let Some(family) = &self.font_family {
			style.font.family.clone_from(family);
			style.font.custom_path = None;
		}
		if let Some(path) = &self.font_custom_path {
			style.font.custom_path = Some(path.clone());
		}
		if let Some(weight) = self.font_weight {
			style.font.weight = weight;
		}
		if let Some(italic) = self.italic {
			style.font.italic = italic;
		}
		if let Some(families) = &self.fallback_families {
			style.font.fallback_families.clone_from(families);
		}
		if let Some(variations) = &self.variations {
			style.font.variations.clone_from(variations);
		}
		set(&mut style.font_size, self.font_size);
		set(&mut style.tracking, self.tracking);
		set(&mut style.horizontal_scale, self.horizontal_scale);
		set(&mut style.vertical_scale, self.vertical_scale);
		set(&mut style.baseline_shift, self.baseline_shift);
		set(&mut style.faux_bold, self.faux_bold);
		set(&mut style.faux_italic, self.faux_italic);
		set(&mut style.text_transform, self.text_transform);
		set(&mut style.features.kerning, self.kerning);
		set(&mut style.features.proportional_metrics, self.proportional_metrics);
		set(&mut style.features.tabular_figures, self.tabular_figures);
		set(&mut style.features.ligatures, self.ligatures);
		set(&mut style.features.small_caps, self.small_caps);
		set(&mut style.text_orientation, self.text_orientation);
		set(&mut style.tate_chu_yoko, self.tate_chu_yoko);
		set(&mut style.decoration.underline, self.underline);
		set(&mut style.decoration.strikethrough, self.strikethrough);
		if let Some(color) = self.decoration_color {
			style.decoration.color = Some(color);
		}
		set(&mut style.decoration.thickness, self.decoration_thickness);
		if let Some(color) = self.fill_color {
			style.fill_color = Some(color);
		}
	}

	/// `base` with this patch applied.
	pub fn applied(&self, base: &CharacterStyle) -> CharacterStyle {
		let mut style = base.clone();
		self.apply_to(&mut style);
		style
	}
}

fn set<T: Copy>(target: &mut T, value: Option<T>) {
	if let Some(value) = value {
		*target = value;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn tracking_converts_to_pixels() {
		let style = CharacterStyle {
			font_size: 50.0,
			tracking: 100.0,
			..CharacterStyle::default()
		};
		assert!((style.tracking_px() - 5.0).abs() < 1e-5);
	}

	#[test]
	fn patch_applies_only_set_fields() {
		let base = CharacterStyle {
			font: FontSpec {
				custom_path: Some(PathBuf::from("/fonts/old.ttf")),
				..FontSpec::default()
			},
			..CharacterStyle::default()
		};
		let patch = CharacterStylePatch {
			font_family: Some("Inter".into()),
			font_weight: Some(700),
			tracking: Some(50.0),
			underline: Some(true),
			fill_color: Some([1.0, 0.0, 0.0, 1.0]),
			..CharacterStylePatch::default()
		};
		let style = patch.applied(&base);
		assert_eq!(style.font.family, "Inter");
		assert_eq!(style.font.custom_path, None);
		assert_eq!(style.font.weight, 700);
		assert_eq!(style.tracking, 50.0);
		assert!(style.decoration.underline);
		assert_eq!(style.fill_color, Some([1.0, 0.0, 0.0, 1.0]));
		assert_eq!(style.font_size, base.font_size);
		assert!(!patch.is_empty());
		assert!(CharacterStylePatch::default().is_empty());
	}

	#[test]
	fn merge_prefers_the_newer_patch() {
		let mut patch = CharacterStylePatch {
			font_size: Some(10.0),
			italic: Some(true),
			..CharacterStylePatch::default()
		};
		patch.merge(&CharacterStylePatch {
			font_size: Some(20.0),
			..CharacterStylePatch::default()
		});
		assert_eq!(patch.font_size, Some(20.0));
		assert_eq!(patch.italic, Some(true));
	}

	#[test]
	fn merge_matches_applying_in_turn() {
		let base = CharacterStyle::default();
		let mut older = CharacterStylePatch {
			font_custom_path: Some(PathBuf::from("/fonts/custom.ttf")),
			..CharacterStylePatch::default()
		};
		let newer = CharacterStylePatch {
			font_family: Some("Inter".into()),
			..CharacterStylePatch::default()
		};
		let in_turn = newer.applied(&older.applied(&base));
		older.merge(&newer);
		assert_eq!(older.applied(&base), in_turn);
		assert_eq!(older.font_custom_path, None);
	}

	#[test]
	fn empty_patch_serializes_compactly() {
		assert_eq!(serde_json::to_string(&CharacterStylePatch::default()).unwrap(), "{}");
	}
}
