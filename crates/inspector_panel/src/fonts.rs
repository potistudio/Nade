//! Font catalog helpers for the Text section: family filtering, face snapping and the
//! per-font facts the view shows (missing badge, weights, variable axes).

use std::fmt;

use nade_typography::{
	CharacterStyle, FontCatalog, FontSpec, FontTag, FontVariantInfo, MAX_FONT_WEIGHT, MIN_FONT_WEIGHT, VariableAxisInfo,
};

/// What the Text section needs to know about the face a [`FontSpec`] resolves to.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct FontFaceInfo {
	/// The requested family / file was not found; a fallback face draws the text.
	pub is_missing: bool,
	/// Weights offered by the weight picker, ascending.
	pub weights: Vec<u16>,
	/// User-facing variable axes (hidden axes are dropped).
	pub axes: Vec<VariableAxisInfo>,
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
		let axes: Vec<VariableAxisInfo> = catalog
			.variable_axes(spec)
			.into_iter()
			.filter(|axis| !axis.hidden && axis.max_value > axis.min_value)
			.collect();
		let weight_axis = axes.iter().find(|axis| axis.tag == FontTag::WEIGHT);
		Self {
			is_missing: resolved.is_missing,
			weights: weight_options(&variants, weight_axis, spec.clamped_weight()),
			axes,
		}
	}
}

/// Weights for the picker: the family's faces, the standard CSS steps for variable or unknown
/// families, always including `current` so the picker shows the selection.
pub(crate) fn weight_options(
	variants: &[FontVariantInfo],
	weight_axis: Option<&VariableAxisInfo>,
	current: u16,
) -> Vec<u16> {
	let mut weights: Vec<u16> = match weight_axis {
		Some(axis) => standard_weights()
			.filter(|weight| (axis.min_value..=axis.max_value).contains(&f32::from(*weight)))
			.collect(),
		None => variants.iter().map(|variant| variant.weight).collect(),
	};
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

/// Families matching every whitespace separated term of `query` (case insensitive), names
/// starting with the query first. An empty query keeps every family.
pub(crate) fn filter_families(families: &[String], query: &str) -> Vec<String> {
	let query = query.trim().to_lowercase();
	if query.is_empty() {
		return families.to_vec();
	}
	let terms: Vec<&str> = query.split_whitespace().collect();
	let mut matches: Vec<(bool, &String)> = families
		.iter()
		.filter_map(|family| {
			let lower = family.to_lowercase();
			terms
				.iter()
				.all(|term| lower.contains(term))
				.then(|| (!lower.starts_with(&query), family))
		})
		.collect();
	// 安定ソートなのでカタログの並び順は保たれる
	matches.sort_by_key(|(not_prefix, _)| *not_prefix);
	matches.into_iter().map(|(_, family)| family.clone()).collect()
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

	fn families() -> Vec<String> {
		[
			"Arial",
			"Helvetica Neue",
			"Inter",
			"Noto Sans JP",
			"Rubik",
			"Source Sans Pro",
		]
		.map(String::from)
		.to_vec()
	}

	#[test]
	fn empty_search_keeps_every_family() {
		assert_eq!(filter_families(&families(), "  "), families());
	}

	#[test]
	fn search_is_case_insensitive_and_prefers_prefixes() {
		assert_eq!(
			filter_families(&families(), "SANS"),
			vec!["Noto Sans JP".to_string(), "Source Sans Pro".to_string()]
		);
		assert_eq!(filter_families(&families(), "in"), vec!["Inter".to_string()]);
		// Prefix matches lead; the rest keep catalog order.
		assert_eq!(
			filter_families(&families(), "s"),
			vec!["Source Sans Pro".to_string(), "Noto Sans JP".to_string()]
		);
	}

	#[test]
	fn search_terms_must_all_match() {
		assert_eq!(
			filter_families(&families(), "sans jp"),
			vec!["Noto Sans JP".to_string()]
		);
		assert!(filter_families(&families(), "sans mono").is_empty());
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
	fn weight_options_cover_faces_axes_and_current() {
		let faces = [variant(400, false), variant(700, false), variant(700, true)];
		assert_eq!(weight_options(&faces, None, 400), vec![400, 700]);
		assert_eq!(weight_options(&faces, None, 550), vec![400, 550, 700]);
		assert_eq!(weight_options(&[], None, 400).len(), 9);

		let axis = VariableAxisInfo {
			tag: FontTag::WEIGHT,
			name: "Weight".to_string(),
			min_value: 300.0,
			default_value: 400.0,
			max_value: 800.0,
			hidden: false,
		};
		assert_eq!(
			weight_options(&faces, Some(&axis), 400),
			vec![300, 400, 500, 600, 700, 800]
		);
	}

	#[test]
	fn weight_choice_names_standard_weights() {
		assert_eq!(WeightChoice(700).to_string(), "700 Bold");
		assert_eq!(WeightChoice(550).to_string(), "550");
	}
}
