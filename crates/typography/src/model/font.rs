//! Font selection: family / weight / style, variable axes and OpenType features.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Family used when nothing else is requested (bundled with the app).
pub const DEFAULT_FONT_FAMILY: &str = "Rubik";
/// CSS "normal" weight.
pub const DEFAULT_FONT_WEIGHT: u16 = 400;
/// Lightest weight accepted by [`FontSpec::weight`].
pub const MIN_FONT_WEIGHT: u16 = 100;
/// Heaviest weight accepted by [`FontSpec::weight`].
pub const MAX_FONT_WEIGHT: u16 = 900;

/// A four byte OpenType tag (`wght`, `liga`, …).
///
/// Bytes are always printable ASCII, so [`FontTag::as_str`] never fails. Serialized as a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FontTag([u8; 4]);

impl FontTag {
	/// Weight axis.
	pub const WEIGHT: Self = Self::from_bytes(*b"wght");
	/// Width axis.
	pub const WIDTH: Self = Self::from_bytes(*b"wdth");
	/// Slant axis.
	pub const SLANT: Self = Self::from_bytes(*b"slnt");
	/// Italic axis.
	pub const ITALIC: Self = Self::from_bytes(*b"ital");
	/// Optical size axis.
	pub const OPTICAL_SIZE: Self = Self::from_bytes(*b"opsz");

	/// Builds a tag, replacing bytes outside printable ASCII with spaces.
	pub const fn from_bytes(bytes: [u8; 4]) -> Self {
		let mut sanitized = bytes;
		let mut index = 0;
		while index < 4 {
			if !sanitized[index].is_ascii_graphic() && sanitized[index] != b' ' {
				sanitized[index] = b' ';
			}
			index += 1;
		}
		Self(sanitized)
	}

	/// Builds a tag from text: truncated to four bytes and space padded.
	pub fn from_str_lossy(text: &str) -> Self {
		let mut bytes = [b' '; 4];
		for (slot, byte) in bytes.iter_mut().zip(text.bytes()) {
			*slot = byte;
		}
		Self::from_bytes(bytes)
	}

	pub const fn to_bytes(self) -> [u8; 4] {
		self.0
	}

	pub fn as_str(&self) -> &str {
		// Constructors keep every byte printable ASCII.
		std::str::from_utf8(&self.0).unwrap_or("    ")
	}
}

impl fmt::Display for FontTag {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str(self.as_str())
	}
}

impl Serialize for FontTag {
	fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		serializer.serialize_str(self.as_str())
	}
}

impl<'de> Deserialize<'de> for FontTag {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		let text = String::deserialize(deserializer)?;
		Ok(Self::from_str_lossy(&text))
	}
}

/// A user coordinate on one variable font axis.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FontVariationAxisValue {
	pub tag: FontTag,
	pub value: f32,
}

impl FontVariationAxisValue {
	pub const fn new(tag: FontTag, value: f32) -> Self {
		Self { tag, value }
	}
}

/// Which font face a run of text asks for.
///
/// Resolution order (see `FontCatalog::resolve_font`): `custom_path`, then
/// `family` + `weight` + `italic`, then `fallback_families`, then the bundled default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FontSpec {
	pub family: String,
	/// CSS weight, `100..=900`.
	pub weight: u16,
	pub italic: bool,
	/// Explicit font file. Takes priority over `family` when it can be loaded.
	pub custom_path: Option<PathBuf>,
	/// Families tried (in order) before system fallback when a glyph is missing.
	pub fallback_families: Vec<String>,
	/// Variable font axis coordinates (user space).
	pub variations: Vec<FontVariationAxisValue>,
}

impl Default for FontSpec {
	fn default() -> Self {
		Self {
			family: DEFAULT_FONT_FAMILY.to_string(),
			weight: DEFAULT_FONT_WEIGHT,
			italic: false,
			custom_path: None,
			fallback_families: Vec::new(),
			variations: Vec::new(),
		}
	}
}

impl FontSpec {
	pub fn new(family: impl Into<String>) -> Self {
		Self {
			family: family.into(),
			..Self::default()
		}
	}

	pub fn with_weight(mut self, weight: u16) -> Self {
		self.weight = weight;
		self
	}

	pub fn with_italic(mut self, italic: bool) -> Self {
		self.italic = italic;
		self
	}

	/// Weight clamped into the CSS range.
	pub fn clamped_weight(&self) -> u16 {
		self.weight.clamp(MIN_FONT_WEIGHT, MAX_FONT_WEIGHT)
	}

	/// Value of a variable axis, if set.
	pub fn variation(&self, tag: FontTag) -> Option<f32> {
		self.variations
			.iter()
			.find(|variation| variation.tag == tag)
			.map(|variation| variation.value)
	}

	/// Sets (or adds) a variable axis coordinate.
	pub fn set_variation(&mut self, tag: FontTag, value: f32) {
		match self.variations.iter_mut().find(|variation| variation.tag == tag) {
			Some(variation) => variation.value = value,
			None => self.variations.push(FontVariationAxisValue::new(tag, value)),
		}
	}

	/// Converts a legacy `TextObject::font_path`.
	///
	/// Bundled paths (`assets/fonts/...`) become a plain family because the bundled
	/// fonts are always in the catalog; any other path is kept as `custom_path`.
	pub fn from_legacy_path(path: &str) -> Self {
		let trimmed = path.trim();
		if trimmed.is_empty() {
			return Self::default();
		}
		let custom_path = (!is_bundled_font_path(trimmed)).then(|| PathBuf::from(trimmed));
		Self {
			family: font_family_from_legacy_path(trimmed),
			custom_path,
			..Self::default()
		}
	}
}

/// Whether `path` points into the app's bundled `assets/fonts` directory.
pub fn is_bundled_font_path(path: &str) -> bool {
	let normalized = path.replace('\\', "/");
	let normalized = normalized.trim_start_matches("./");
	normalized.starts_with("assets/fonts/")
}

/// Guesses a family name from a font file path
/// (`"assets/fonts/Rubik/Rubik_regular.ttf"` → `"Rubik"`).
///
/// A trailing style word (`_regular`, `-Bold`, …) is dropped. Names are not split into words
/// (`JetBrainsMono`); the catalog matches families ignoring case, spaces and punctuation.
pub fn font_family_from_legacy_path(path: &str) -> String {
	let normalized = path.replace('\\', "/");
	let stem = Path::new(&normalized)
		.file_stem()
		.and_then(|stem| stem.to_str())
		.unwrap_or_default();
	if stem.is_empty() {
		return DEFAULT_FONT_FAMILY.to_string();
	}
	let family = match stem.rfind(['_', '-']) {
		Some(split) if is_style_word(&stem[split + 1..]) => &stem[..split],
		_ => stem,
	};
	if family.is_empty() {
		DEFAULT_FONT_FAMILY.to_string()
	} else {
		family.to_string()
	}
}

fn is_style_word(word: &str) -> bool {
	const STYLE_WORDS: &[&str] = &[
		"regular",
		"normal",
		"book",
		"roman",
		"italic",
		"oblique",
		"thin",
		"hairline",
		"extralight",
		"ultralight",
		"light",
		"medium",
		"semibold",
		"demibold",
		"bold",
		"extrabold",
		"ultrabold",
		"black",
		"heavy",
		"bolditalic",
		"lightitalic",
		"mediumitalic",
		"variable",
		"vf",
	];
	let word = word.to_ascii_lowercase();
	STYLE_WORDS.contains(&word.as_str())
}

/// OpenType feature toggles exposed in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenTypeFeatures {
	/// `kern`.
	pub kerning: bool,
	/// `palt` (horizontal) / `vpal` (vertical): proportional CJK metrics.
	pub proportional_metrics: bool,
	/// `tnum`.
	pub tabular_figures: bool,
	/// `liga`.
	pub ligatures: bool,
	/// `smcp`.
	pub small_caps: bool,
}

impl Default for OpenTypeFeatures {
	fn default() -> Self {
		Self {
			kerning: true,
			proportional_metrics: false,
			tabular_figures: false,
			ligatures: true,
			small_caps: false,
		}
	}
}

impl OpenTypeFeatures {
	/// Feature tags and values for shaping. Always lists `kern`/`liga` so disabling them is explicit.
	pub fn feature_settings(&self, vertical: bool) -> Vec<(FontTag, u32)> {
		let mut settings = vec![
			(FontTag::from_bytes(*b"kern"), u32::from(self.kerning)),
			(FontTag::from_bytes(*b"liga"), u32::from(self.ligatures)),
		];
		if self.proportional_metrics {
			let tag = if vertical { *b"vpal" } else { *b"palt" };
			settings.push((FontTag::from_bytes(tag), 1));
		}
		if self.tabular_figures {
			settings.push((FontTag::from_bytes(*b"tnum"), 1));
		}
		if self.small_caps {
			settings.push((FontTag::from_bytes(*b"smcp"), 1));
		}
		settings
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn font_tag_round_trips_and_sanitizes() {
		assert_eq!(FontTag::from_str_lossy("wght"), FontTag::WEIGHT);
		assert_eq!(FontTag::from_str_lossy("ab").as_str(), "ab  ");
		assert_eq!(FontTag::from_str_lossy("toolong").as_str(), "tool");
		assert_eq!(FontTag::from_bytes([0, b'a', 0xff, b'b']).as_str(), " a b");
		assert_eq!(FontTag::WIDTH.to_string(), "wdth");

		let json = serde_json::to_string(&FontTag::OPTICAL_SIZE).unwrap();
		assert_eq!(json, "\"opsz\"");
		assert_eq!(serde_json::from_str::<FontTag>(&json).unwrap(), FontTag::OPTICAL_SIZE);
	}

	#[test]
	fn legacy_paths_map_to_families() {
		assert_eq!(
			font_family_from_legacy_path("assets/fonts/Rubik/Rubik_regular.ttf"),
			"Rubik"
		);
		assert_eq!(
			font_family_from_legacy_path("assets/fonts/JetBrainsMono/JetBrainsMono-Regular.ttf"),
			"JetBrainsMono"
		);
		assert_eq!(font_family_from_legacy_path("C:\\Fonts\\My-Font.otf"), "My-Font");
		assert_eq!(font_family_from_legacy_path(""), DEFAULT_FONT_FAMILY);

		let bundled = FontSpec::from_legacy_path("assets/fonts/Rubik/Rubik_regular.ttf");
		assert_eq!(bundled.family, "Rubik");
		assert_eq!(bundled.custom_path, None);

		let custom = FontSpec::from_legacy_path("/Users/me/Fonts/Fancy-Bold.ttf");
		assert_eq!(custom.family, "Fancy");
		assert_eq!(
			custom.custom_path,
			Some(PathBuf::from("/Users/me/Fonts/Fancy-Bold.ttf"))
		);
	}

	#[test]
	fn variations_are_set_in_place() {
		let mut spec = FontSpec::default();
		spec.set_variation(FontTag::WEIGHT, 500.0);
		spec.set_variation(FontTag::WEIGHT, 650.0);
		assert_eq!(spec.variations.len(), 1);
		assert_eq!(spec.variation(FontTag::WEIGHT), Some(650.0));
		assert_eq!(spec.variation(FontTag::WIDTH), None);
		assert_eq!(FontSpec::default().with_weight(1000).clamped_weight(), 900);
	}

	#[test]
	fn feature_settings_follow_toggles() {
		let features = OpenTypeFeatures {
			proportional_metrics: true,
			tabular_figures: true,
			kerning: false,
			..OpenTypeFeatures::default()
		};
		let horizontal = features.feature_settings(false);
		assert!(horizontal.contains(&(FontTag::from_bytes(*b"kern"), 0)));
		assert!(horizontal.contains(&(FontTag::from_bytes(*b"palt"), 1)));
		assert!(horizontal.contains(&(FontTag::from_bytes(*b"tnum"), 1)));
		assert!(
			features
				.feature_settings(true)
				.contains(&(FontTag::from_bytes(*b"vpal"), 1))
		);
	}
}
