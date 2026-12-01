//! Font catalog helpers for the Text section: family filtering, face snapping and the
//! per-font facts the view shows (missing badge, weights, variable axes).

use std::fmt;

use nade_typography::{
	CharacterStyle, FontCatalog, FontFamilyNames, FontSpec, FontTag, FontVariantInfo, MAX_FONT_WEIGHT, MIN_FONT_WEIGHT,
	VariableAxisInfo,
};

/// What the Text section needs to know about the face a [`FontSpec`] resolves to.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct FontFaceInfo {
	/// The requested family / file was not found; a fallback face draws the text.
	pub is_missing: bool,
	/// Weights offered by the weight picker, ascending.
	pub weights: Vec<u16>,
	/// User-facing variable axes other than `wght` (hidden axes are dropped): the weight row
	/// edits the weight axis itself, so listing it here would duplicate the control.
	pub axes: Vec<VariableAxisInfo>,
	/// The `wght` axis when the face is variable; the weight row shows a slider for it.
	pub weight_axis: Option<VariableAxisInfo>,
}

impl FontFaceInfo {
	/// Looks `spec` up in the process wide catalog.
	pub fn lookup(spec: &FontSpec) -> Self {
		let catalog = FontCatalog::global();
		let resolved = catalog.resolve_font(spec);
		let variants = if spec.custom_path.is_some() && !resolved.is_missing {
			catalog.variants_for_family(&resolved.family)
		} else {
			catalog.variants_for_family(&spec.family)
		};
		let mut axes: Vec<VariableAxisInfo> = catalog
			.variable_axes(spec)
			.into_iter()
			.filter(|axis| !axis.hidden && axis.max_value > axis.min_value)
			.collect();
		let weight_axis = axes
			.iter()
			.position(|axis| axis.tag == FontTag::WEIGHT)
			.map(|index| axes.remove(index));
		Self {
			is_missing: resolved.is_missing,
			weights: weight_options(&variants, spec.clamped_weight()),
			axes,
			weight_axis,
		}
	}
}

/// Weights for the picker: the family's faces, the standard CSS steps for unknown families,
/// always including `current` so the picker shows the selection. Variable faces use the weight
/// slider instead, so only static faces reach this list.
pub(crate) fn weight_options(variants: &[FontVariantInfo], current: u16) -> Vec<u16> {
	let mut weights: Vec<u16> = variants.iter().map(|variant| variant.weight).collect();
	if weights.is_empty() {
		weights = standard_weights().collect();
	}
	weights.push(current);
	weights.sort_unstable();
	weights.dedup();
	weights
}

fn standard_weights() -> impl Iterator<Item = u16> {
	(MIN_FONT_WEIGHT..=MAX_FONT_WEIGHT).step_by(100)
}

/// The face of `variants` closest to `weight` / `italic`: same style first, then the nearest
/// weight (ties go to the heavier face at 400 and above, like CSS). `None` for no faces.
pub(crate) fn closest_variant(variants: &[FontVariantInfo], weight: u16, italic: bool) -> Option<(u16, bool)> {
	let same_style: Vec<&FontVariantInfo> = variants.iter().filter(|variant| variant.italic == italic).collect();
	let pool: Vec<&FontVariantInfo> = if same_style.is_empty() {
		variants.iter().collect()
	} else {
		same_style
	};
	pool.into_iter()
		.min_by_key(|variant| {
			let distance = variant.weight.abs_diff(weight);
			let prefers_lighter = weight < 400;
			let wrong_side = if prefers_lighter {
				variant.weight > weight
			} else {
				variant.weight < weight
			};
			(distance, wrong_side)
		})
		.map(|variant| (variant.weight, variant.italic))
}

/// A row of the font picker: the family it picks and the name it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FamilyChoice {
	pub family: String,
	/// The family, or the localized name the search matched (what was typed in).
	pub label: String,
}

impl FamilyChoice {
	pub(crate) fn new(family: impl Into<String>) -> Self {
		let family = family.into();
		Self {
			label: family.clone(),
			family,
		}
	}
}

impl fmt::Display for FamilyChoice {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str(&self.label)
	}
}

/// Families with a name (catalog or localized) matching every whitespace separated term of
/// `query` (case insensitive), names starting with the query first. An empty query keeps
/// every family under its catalog name.
pub(crate) fn filter_families(families: &[FontFamilyNames], query: &str) -> Vec<FamilyChoice> {
	let query = query.trim().to_lowercase();
	if query.is_empty() {
		return families.iter().map(|names| FamilyChoice::new(&names.family)).collect();
	}
	let terms: Vec<&str> = query.split_whitespace().collect();
	let mut matches: Vec<(bool, FamilyChoice)> = families
		.iter()
		.filter_map(|names| {
			// The catalog name wins; a localized name only shows when it alone matches.
			std::iter::once(&names.family)
				.chain(&names.localized)
				.map(|name| (name, name.to_lowercase()))
				.find(|(_, lower)| terms.iter().all(|term| lower.contains(term)))
				.map(|(name, lower)| {
					let choice = FamilyChoice {
						family: names.family.clone(),
						label: name.clone(),
					};
					(!lower.starts_with(&query), choice)
				})
		})
		.collect();
	// 安定ソートなのでカタログの並び順は保たれる
	matches.sort_by_key(|(not_prefix, _)| *not_prefix);
	matches.into_iter().map(|(_, choice)| choice).collect()
}

/// A weight in the picker, shown as `700 Bold`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WeightChoice(pub u16);

impl fmt::Display for WeightChoice {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		match weight_name(self.0) {
			Some(name) => write!(formatter, "{} {name}", self.0),
			None => write!(formatter, "{}", self.0),
		}
	}
}

fn weight_name(weight: u16) -> Option<&'static str> {
	Some(match weight {
		100 => "Thin",
		200 => "ExtraLight",
		300 => "Light",
		400 => "Regular",
		500 => "Medium",
		600 => "SemiBold",
		700 => "Bold",
		800 => "ExtraBold",
		900 => "Black",
		_ => return None,
	})
}

/// Current coordinate of `axis`: the explicit variation, `wght` from the weight, else the
/// font default (clamped into the axis range).
pub(crate) fn axis_value(axis: &VariableAxisInfo, style: &CharacterStyle) -> f32 {
	let value = style.font.variation(axis.tag).unwrap_or_else(|| {
		if axis.tag == FontTag::WEIGHT {
			f32::from(style.font.weight.clamp(MIN_FONT_WEIGHT, MAX_FONT_WEIGHT))
		} else {
			axis.default_value
		}
	});
	value.clamp(axis.min_value, axis.max_value)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn variant(weight: u16, italic: bool) -> FontVariantInfo {
		FontVariantInfo {
			weight,
			italic,
			postscript_name: format!("Face-{weight}-{italic}"),
		}
	}

	fn families() -> Vec<FontFamilyNames> {
		[
			("Arial", None),
			("Helvetica Neue", None),
			("Hiragino Sans", Some("ヒラギノ角ゴシック")),
			("Inter", None),
			("Noto Sans JP", None),
			("Rubik", None),
			("Source Sans Pro", None),
		]
		.map(|(family, localized)| FontFamilyNames {
			family: family.to_string(),
			localized: localized.into_iter().map(String::from).collect(),
		})
		.to_vec()
	}

	fn labels(choices: Vec<FamilyChoice>) -> Vec<String> {
		choices.into_iter().map(|choice| choice.label).collect()
	}

	#[test]
	fn empty_search_keeps_every_family() {
		let all: Vec<String> = families().into_iter().map(|names| names.family).collect();
		assert_eq!(labels(filter_families(&families(), "  ")), all);
	}

	#[test]
	fn search_is_case_insensitive_and_prefers_prefixes() {
		assert_eq!(
			labels(filter_families(&families(), "SANS")),
			["Hiragino Sans", "Noto Sans JP", "Source Sans Pro"]
		);
		// Prefix matches lead; the rest keep catalog order.
		assert_eq!(labels(filter_families(&families(), "in")), ["Inter", "Hiragino Sans"]);
		assert_eq!(
			labels(filter_families(&families(), "s")),
			["Source Sans Pro", "Hiragino Sans", "Noto Sans JP"]
		);
	}

	#[test]
	fn search_terms_must_all_match() {
		assert_eq!(labels(filter_families(&families(), "sans jp")), ["Noto Sans JP"]);
		assert!(filter_families(&families(), "sans mono").is_empty());
	}

	#[test]
	fn localized_names_find_their_family() {
		assert_eq!(
			filter_families(&families(), "ゴシック"),
			vec![FamilyChoice {
				family: "Hiragino Sans".to_string(),
				label: "ヒラギノ角ゴシック".to_string(),
			}]
		);
		// A catalog name match shows the catalog name.
		assert_eq!(
			filter_families(&families(), "hiragino"),
			vec![FamilyChoice::new("Hiragino Sans")]
		);
	}

	#[test]
	fn closest_variant_keeps_style_then_weight() {
		let faces = [variant(300, false), variant(700, false), variant(400, true)];
		assert_eq!(closest_variant(&faces, 600, false), Some((700, false)));
		assert_eq!(closest_variant(&faces, 900, true), Some((400, true)));
		// No upright 500: 300 and 700 are equally far, heavier wins at 400+.
		assert_eq!(closest_variant(&faces, 500, false), Some((700, false)));
		assert_eq!(closest_variant(&[variant(400, false)], 700, true), Some((400, false)));
		assert_eq!(closest_variant(&[], 400, false), None);
	}

	#[test]
	fn weight_options_cover_faces_and_current() {
		let faces = [variant(400, false), variant(700, false), variant(700, true)];
		assert_eq!(weight_options(&faces, 400), vec![400, 700]);
		assert_eq!(weight_options(&faces, 550), vec![400, 550, 700]);
		assert_eq!(weight_options(&[], 400).len(), 9);
	}

	#[test]
	fn weight_choice_names_standard_weights() {
		assert_eq!(WeightChoice(700).to_string(), "700 Bold");
		assert_eq!(WeightChoice(550).to_string(), "550");
	}
}
