//! Character level styling and partial overrides.

use std::path::PathBuf;

use nade_effect_model::EffectStack;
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

/// How the characters sharing an effect stack are split into paint nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TextEffectScope {
	/// Every character with the same stack is one node: the effects see the span as a whole
	/// (one blur, one drop shadow around the word).
	#[default]
	Span,
	/// Every character is its own node: the effects run on each glyph separately.
	Glyph,
}

impl TextEffectScope {
	pub const ALL: [Self; 2] = [Self::Span, Self::Glyph];

	pub fn label(self) -> &'static str {
		match self {
			Self::Span => "Text Span",
			Self::Glyph => "Glyph",
		}
	}

	fn is_default(&self) -> bool {
		*self == Self::default()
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
	/// Effects run on the painted characters (after fill and strokes, before the layer's own
	/// effects). Never affects layout.
	#[serde(skip_serializing_if = "EffectStack::is_empty")]
	pub effects: EffectStack,
	/// Whether [`Self::effects`] run on the span as a whole or on every glyph.
	#[serde(skip_serializing_if = "TextEffectScope::is_default")]
	pub effect_scope: TextEffectScope,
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
			effects: EffectStack::new(),
			effect_scope: TextEffectScope::Span,
		}
	}
}

impl CharacterStyle {
	/// Tracking converted to pixels at this style's font size.
	pub fn tracking_px(&self) -> f32 {
		self.tracking * self.font_size / 1000.0
	}

	/// Whether both styles lay out identically (equal except for their effects).
	pub fn same_layout(&self, other: &Self) -> bool {
		let strip = |style: &Self| Self {
			effects: EffectStack::new(),
			effect_scope: TextEffectScope::Span,
			..style.clone()
		};
		strip(self) == strip(other)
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
	#[serde(skip_serializing_if = "Option::is_none")]
	pub effects: Option<EffectStack>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub effect_scope: Option<TextEffectScope>,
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
			effects,
			effect_scope,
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
		if let Some(effects) = &self.effects {
			style.effects.clone_from(effects);
		}
		set(&mut style.effect_scope, self.effect_scope);
	}

	/// `base` with this patch applied.
	pub fn applied(&self, base: &CharacterStyle) -> CharacterStyle {
		let mut style = base.clone();
		self.apply_to(&mut style);
		style
	}

	/// The fields where `target` differs from `base`, so `diff(base, target).applied(base)`
	/// equals `target`, except for what a patch cannot express: clearing a decoration color or
	/// a fill color override (those stay as in `base`).
	///
	/// A family change (or dropping the custom font file) sets `font_family`; a custom file
	/// that differs from what that leaves sets `font_custom_path`.
	pub fn diff(base: &CharacterStyle, target: &CharacterStyle) -> Self {
		fn changed<T: PartialEq + Clone>(base: &T, target: &T) -> Option<T> {
			(base != target).then(|| target.clone())
		}
		let mut patch = Self::default();
		let (from, to) = (&base.font, &target.font);
		if from.family != to.family || (from.custom_path.is_some() && to.custom_path.is_none()) {
			patch.font_family = Some(to.family.clone());
		}
		let path_after_family = if patch.font_family.is_some() {
			None
		} else {
			from.custom_path.as_ref()
		};
		if to.custom_path.is_some() && to.custom_path.as_ref() != path_after_family {
			patch.font_custom_path = to.custom_path.clone();
		}
		patch.font_weight = changed(&from.weight, &to.weight);
		patch.italic = changed(&from.italic, &to.italic);
		patch.fallback_families = changed(&from.fallback_families, &to.fallback_families);
		patch.variations = changed(&from.variations, &to.variations);
		patch.font_size = changed(&base.font_size, &target.font_size);
		patch.tracking = changed(&base.tracking, &target.tracking);
		patch.horizontal_scale = changed(&base.horizontal_scale, &target.horizontal_scale);
		patch.vertical_scale = changed(&base.vertical_scale, &target.vertical_scale);
		patch.baseline_shift = changed(&base.baseline_shift, &target.baseline_shift);
		patch.faux_bold = changed(&base.faux_bold, &target.faux_bold);
		patch.faux_italic = changed(&base.faux_italic, &target.faux_italic);
		patch.text_transform = changed(&base.text_transform, &target.text_transform);
		let (from, to) = (&base.features, &target.features);
		patch.kerning = changed(&from.kerning, &to.kerning);
		patch.proportional_metrics = changed(&from.proportional_metrics, &to.proportional_metrics);
		patch.tabular_figures = changed(&from.tabular_figures, &to.tabular_figures);
		patch.ligatures = changed(&from.ligatures, &to.ligatures);
		patch.small_caps = changed(&from.small_caps, &to.small_caps);
		patch.text_orientation = changed(&base.text_orientation, &target.text_orientation);
		patch.tate_chu_yoko = changed(&base.tate_chu_yoko, &target.tate_chu_yoko);
		let (from, to) = (&base.decoration, &target.decoration);
		patch.underline = changed(&from.underline, &to.underline);
		patch.strikethrough = changed(&from.strikethrough, &to.strikethrough);
		patch.decoration_color = to.color.filter(|_| from.color != to.color);
		patch.decoration_thickness = changed(&from.thickness, &to.thickness);
		patch.fill_color = target.fill_color.filter(|_| base.fill_color != target.fill_color);
		patch.effects = changed(&base.effects, &target.effects);
		patch.effect_scope = changed(&base.effect_scope, &target.effect_scope);
		patch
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
	fn diff_round_trips_to_the_target() {
		let base = CharacterStyle {
			font: FontSpec {
				custom_path: Some(PathBuf::from("/fonts/old.ttf")),
				..FontSpec::default()
			},
			..CharacterStyle::default()
		};
		assert!(CharacterStylePatch::diff(&base, &base).is_empty());

		let mut target = base.clone();
		target.font.family = "Inter".into();
		target.font.custom_path = None;
		target.font.weight = 700;
		target.font_size = 20.0;
		target.tate_chu_yoko = true;
		target.decoration.underline = true;
		target.fill_color = Some([1.0, 0.0, 0.0, 1.0]);
		target.effects.add(nade_effect_model::EffectKind::Glow);
		target.effect_scope = TextEffectScope::Glyph;
		let patch = CharacterStylePatch::diff(&base, &target);
		assert_eq!(patch.font_family.as_deref(), Some("Inter"));
		assert_eq!(patch.effects.as_ref().map(|effects| effects.len()), Some(1));
		assert_eq!(patch.font_custom_path, None);
		assert_eq!(patch.tracking, None);
		assert_eq!(patch.applied(&base), target);

		// Only the custom file changes: no family in the patch.
		let mut target = base.clone();
		target.font.custom_path = Some(PathBuf::from("/fonts/new.ttf"));
		let patch = CharacterStylePatch::diff(&base, &target);
		assert_eq!(patch.font_family, None);
		assert_eq!(patch.applied(&base), target);
	}

	#[test]
	fn empty_patch_serializes_compactly() {
		assert_eq!(serde_json::to_string(&CharacterStylePatch::default()).unwrap(), "{}");
	}

	#[test]
	fn effects_never_change_the_layout_and_serialize_only_when_set() {
		let plain = CharacterStyle::default();
		let mut effected = plain.clone();
		effected.effects.add(nade_effect_model::EffectKind::GaussianBlur);
		effected.effect_scope = TextEffectScope::Glyph;
		assert!(plain.same_layout(&effected));
		assert_ne!(plain, effected);
		let mut bigger = plain.clone();
		bigger.font_size += 1.0;
		assert!(!plain.same_layout(&bigger));

		let json = serde_json::to_string(&plain).unwrap();
		assert!(!json.contains("effect"), "{json}");
		// Styles written before effects existed read back with an empty stack.
		assert_eq!(serde_json::from_str::<CharacterStyle>(&json).unwrap(), plain);
		let round: CharacterStyle = serde_json::from_str(&serde_json::to_string(&effected).unwrap()).unwrap();
		assert_eq!(round, effected);
	}
}
