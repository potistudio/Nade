//! Reusable text looks (font, paragraph basics and appearance) without the content, plus the
//! built-in production presets and JSON persistence for a user preset library.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::animation::TextAnimator;
use super::appearance::{
	BLACK, BackgroundScope, FillStyle, PaintOrder, TextAppearance, TextBackground, TextStroke, WHITE,
};
use super::document::TextDocument;
use super::font::{FontSpec, OpenTypeFeatures};
use super::paragraph::{BlockAlign, LineBreakMode, LineHeightMode, ParagraphStyle, TextAlign, WritingMode};
use super::rich_text::floor_char_boundary;
use super::style::{CharacterStyle, TextTransform};

/// Name of the built-in subtitle preset (the SRT importer's default look).
pub const CLEAN_SUBTITLE_PRESET: &str = "Clean Subtitle";
/// Name of the built-in double stroke preset.
pub const VARIETY_DOUBLE_STROKE_PRESET: &str = "Variety Double Stroke";
/// Name of the built-in minimal title preset.
pub const MINIMAL_TITLE_PRESET: &str = "Minimal Title";
/// Name of the built-in vertical (縦書き) cinema preset.
pub const VERTICAL_CINEMA_PRESET: &str = "Vertical Cinema";

/// Longest sanitized file stem [`preset_filename`] produces, in bytes.
const MAX_FILENAME_STEM: usize = 96;

/// The paragraph settings a preset carries. Box geometry stays with the layer.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ParagraphStyleSubset {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub writing_mode: Option<WritingMode>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub alignment: Option<TextAlign>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub block_alignment: Option<BlockAlign>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub line_height: Option<LineHeightMode>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub paragraph_spacing: Option<f32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub line_break: Option<LineBreakMode>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub auto_tate_chu_yoko_digits: Option<u8>,
}

impl ParagraphStyleSubset {
	pub fn from_paragraph(paragraph: &ParagraphStyle) -> Self {
		Self {
			writing_mode: Some(paragraph.writing_mode),
			alignment: Some(paragraph.alignment),
			block_alignment: Some(paragraph.block_alignment),
			line_height: Some(paragraph.line_height),
			paragraph_spacing: Some(paragraph.paragraph_spacing),
			line_break: Some(paragraph.line_break),
			auto_tate_chu_yoko_digits: Some(paragraph.auto_tate_chu_yoko_digits),
		}
	}

	pub fn apply_to(&self, paragraph: &mut ParagraphStyle) {
		if let Some(value) = self.writing_mode {
			paragraph.writing_mode = value;
		}
		if let Some(value) = self.alignment {
			paragraph.alignment = value;
		}
		if let Some(value) = self.block_alignment {
			paragraph.block_alignment = value;
		}
		if let Some(value) = self.line_height {
			paragraph.line_height = value;
		}
		if let Some(value) = self.paragraph_spacing {
			paragraph.paragraph_spacing = value;
		}
		if let Some(value) = self.line_break {
			paragraph.line_break = value;
		}
		if let Some(value) = self.auto_tate_chu_yoko_digits {
			paragraph.auto_tate_chu_yoko_digits = value;
		}
	}
}

/// A named look that can be applied to any text layer.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TextStylePreset {
	pub name: String,
	pub default_style: CharacterStyle,
	pub paragraph_style_subset: ParagraphStyleSubset,
	pub appearance: TextAppearance,
	/// Animators the preset brings along. Older preset files don't have them; a preset without
	/// animators leaves the target layer's animators alone (see [`Self::apply_to`]).
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub animators: Vec<TextAnimator>,
}

impl TextStylePreset {
	/// Captures the look of `document` (spans, animation, animators and content are not included).
	pub fn from_document(name: impl Into<String>, document: &TextDocument) -> Self {
		Self {
			name: name.into(),
			default_style: document.default_style.clone(),
			paragraph_style_subset: ParagraphStyleSubset::from_paragraph(&document.paragraph),
			appearance: document.appearance.clone(),
			animators: Vec::new(),
		}
	}

	/// Replaces the look of `document`, keeping its text, spans, kerning overrides, source text
	/// keys, animation curves (except the stroke width / color curves, whose strokes are
	/// replaced) and box geometry.
	///
	/// `animators` are only replaced when the preset carries some (a plain look preset must not
	/// wipe a layer's motion). Their ids are renumbered `0..n` so they stay unique inside the
	/// target document.
	pub fn apply_to(&self, document: &mut TextDocument) {
		document.default_style = self.default_style.clone();
		self.paragraph_style_subset.apply_to(&mut document.paragraph);
		document.appearance = self.appearance.clone();
		// The strokes were replaced: curves keyed by the old stroke ids would animate whatever
		// new stroke happens to reuse an id.
		document.animation.stroke_widths.clear();
		document.animation.stroke_colors.clear();
		if !self.animators.is_empty() {
			document.animators = self.animators.clone();
			for (id, animator) in document.animators.iter_mut().enumerate() {
				animator.id = id as u32;
			}
		}
	}

	/// Pretty JSON, the format [`Self::save_to_file`] writes.
	pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
		serde_json::to_string_pretty(self)
	}

	pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
		serde_json::from_str(json)
	}

	/// Writes the preset as pretty JSON, creating missing parent directories.
	///
	/// The bytes go to a sibling temporary file first, which then replaces `path`, so an
	/// interrupted save never leaves a truncated preset behind.
	pub fn save_to_file(&self, path: &Path) -> io::Result<()> {
		if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
			fs::create_dir_all(parent)?;
		}
		let json = self
			.to_json_pretty()
			.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
		let mut temporary: OsString = path.as_os_str().to_owned();
		temporary.push(".tmp");
		let temporary = PathBuf::from(temporary);
		fs::write(&temporary, json)?;
		if let Err(error) = fs::rename(&temporary, path) {
			// Windows cannot replace an existing file with a rename; remove it first there.
			if fs::remove_file(path).is_ok() && fs::rename(&temporary, path).is_ok() {
				return Ok(());
			}
			let _ = fs::remove_file(&temporary);
			return Err(error);
		}
		Ok(())
	}

	pub fn load_from_file(path: &Path) -> io::Result<Self> {
		let json = fs::read_to_string(path)?;
		Self::from_json(&json).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
	}
}

/// The four production presets shipped with the crate, in menu order.
pub fn builtin_presets() -> Vec<TextStylePreset> {
	vec![
		clean_subtitle_preset(),
		variety_double_stroke_preset(),
		minimal_title_preset(),
		vertical_cinema_preset(),
	]
}

/// The built-in preset called `name` (ASCII case-insensitive).
pub fn builtin_preset(name: &str) -> Option<TextStylePreset> {
	builtin_presets()
		.into_iter()
		.find(|preset| preset.name.eq_ignore_ascii_case(name.trim()))
}

/// White 42px text, thin black outside stroke and a semi-transparent rounded plate: the usual
/// readable subtitle look.
pub fn clean_subtitle_preset() -> TextStylePreset {
	TextStylePreset {
		name: CLEAN_SUBTITLE_PRESET.to_string(),
		default_style: CharacterStyle {
			font: FontSpec {
				weight: 600,
				..FontSpec::default()
			},
			font_size: 42.0,
			..CharacterStyle::default()
		},
		paragraph_style_subset: ParagraphStyleSubset {
			alignment: Some(TextAlign::Center),
			block_alignment: Some(BlockAlign::Center),
			line_height: Some(LineHeightMode::Auto(1.25)),
			..ParagraphStyleSubset::default()
		},
		appearance: TextAppearance {
			fill: FillStyle::Solid(WHITE),
			strokes: vec![stroke(0, BLACK, 4.0)],
			paint_order: PaintOrder::FillOverStroke,
			background: TextBackground {
				enabled: true,
				scope: BackgroundScope::PerLine,
				color: [0.0, 0.0, 0.0, 0.62],
				padding: [8.0, 16.0, 8.0, 16.0],
				corner_radius: 8.0,
				..TextBackground::default()
			},
		},
		animators: Vec::new(),
	}
}

/// Bold 64px white text with a black inner and a warm outer stroke (variety show telop).
pub fn variety_double_stroke_preset() -> TextStylePreset {
	TextStylePreset {
		name: VARIETY_DOUBLE_STROKE_PRESET.to_string(),
		default_style: CharacterStyle {
			font: FontSpec {
				weight: 800,
				..FontSpec::default()
			},
			font_size: 64.0,
			..CharacterStyle::default()
		},
		paragraph_style_subset: ParagraphStyleSubset {
			alignment: Some(TextAlign::Center),
			block_alignment: Some(BlockAlign::Center),
			..ParagraphStyleSubset::default()
		},
		appearance: TextAppearance {
			fill: FillStyle::Solid(WHITE),
			// Earlier strokes are drawn on top: the black one stays inside the orange one.
			strokes: vec![stroke(0, BLACK, 5.0), stroke(1, [1.0, 0.35, 0.05, 1.0], 11.0)],
			paint_order: PaintOrder::FillOverStroke,
			background: TextBackground::default(),
		},
		animators: Vec::new(),
	}
}

/// Light 72px caps with wide tracking and proportional CJK metrics: a quiet film title.
pub fn minimal_title_preset() -> TextStylePreset {
	TextStylePreset {
		name: MINIMAL_TITLE_PRESET.to_string(),
		default_style: CharacterStyle {
			font: FontSpec {
				weight: 300,
				..FontSpec::default()
			},
			font_size: 72.0,
			tracking: 120.0,
			text_transform: TextTransform::Uppercase,
			features: OpenTypeFeatures {
				proportional_metrics: true,
				..OpenTypeFeatures::default()
			},
			..CharacterStyle::default()
		},
		paragraph_style_subset: ParagraphStyleSubset {
			alignment: Some(TextAlign::Center),
			block_alignment: Some(BlockAlign::Center),
			line_height: Some(LineHeightMode::Auto(1.1)),
			..ParagraphStyleSubset::default()
		},
		appearance: TextAppearance {
			fill: FillStyle::Solid(WHITE),
			..TextAppearance::default()
		},
		animators: Vec::new(),
	}
}

/// 縦書き 56px white text with tate-chu-yoko digits and a subtle dark offset stroke.
pub fn vertical_cinema_preset() -> TextStylePreset {
	TextStylePreset {
		name: VERTICAL_CINEMA_PRESET.to_string(),
		default_style: CharacterStyle {
			font_size: 56.0,
			features: OpenTypeFeatures {
				proportional_metrics: true,
				..OpenTypeFeatures::default()
			},
			..CharacterStyle::default()
		},
		paragraph_style_subset: ParagraphStyleSubset {
			writing_mode: Some(WritingMode::VerticalRl),
			alignment: Some(TextAlign::Center),
			block_alignment: Some(BlockAlign::Center),
			auto_tate_chu_yoko_digits: Some(2),
			..ParagraphStyleSubset::default()
		},
		appearance: TextAppearance {
			fill: FillStyle::Solid(WHITE),
			strokes: vec![TextStroke {
				id: 0,
				color: [0.0, 0.0, 0.0, 0.55],
				width: 2.0,
				offset: [2.0, 2.0],
				..TextStroke::default()
			}],
			paint_order: PaintOrder::FillOverStroke,
			background: TextBackground::default(),
		},
		animators: Vec::new(),
	}
}

fn stroke(id: u32, color: [f32; 4], width: f32) -> TextStroke {
	TextStroke {
		id,
		color,
		width,
		..TextStroke::default()
	}
}

/// Every readable preset in `dir`, sorted by name (ASCII case-insensitive).
///
/// Non-`.json` entries, unreadable files and malformed JSON are skipped; a missing directory
/// yields an empty list. Presets whose `name` is empty fall back to their file stem.
pub fn load_presets_from_dir(dir: &Path) -> Vec<TextStylePreset> {
	let Ok(entries) = fs::read_dir(dir) else {
		return Vec::new();
	};
	let mut presets: Vec<TextStylePreset> = entries
		.flatten()
		.map(|entry| entry.path())
		// Regular files only: a symlink could point the scan outside the preset folder.
		.filter(|path| fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file()))
		.filter(|path| {
			path.extension()
				.is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
		})
		.filter_map(|path| {
			let mut preset = TextStylePreset::load_from_file(&path).ok()?;
			if preset.name.trim().is_empty() {
				preset.name = path
					.file_stem()
					.map(|stem| stem.to_string_lossy().into_owned())
					.unwrap_or_default();
			}
			Some(preset)
		})
		.collect();
	presets.sort_by(|a, b| {
		a.name
			.to_lowercase()
			.cmp(&b.name.to_lowercase())
			.then_with(|| a.name.cmp(&b.name))
	});
	presets
}

/// A safe `.json` file name for a user preset called `name`.
///
/// Path separators, Windows-reserved characters and control characters become `_`, `..`
/// sequences collapse so `"../evil"` can never escape the preset directory, and an empty (or
/// only unsafe) name falls back to `preset.json`.
pub fn preset_filename(name: &str) -> String {
	let mut stem: String = name
		.chars()
		.map(|character| match character {
			'/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
			character if character.is_control() => '_',
			character => character,
		})
		.collect();
	// `..` never survives, so the result cannot name a parent directory.
	while stem.contains("..") {
		stem = stem.replace("..", ".");
	}
	let stem = stem.trim_matches(|character: char| character == '.' || character.is_whitespace());
	let stem = stem
		.strip_suffix(".json")
		.or_else(|| stem.strip_suffix(".JSON"))
		.unwrap_or(stem);
	let mut stem = stem.to_string();
	if stem.len() > MAX_FILENAME_STEM {
		stem.truncate(floor_char_boundary(&stem, MAX_FILENAME_STEM));
		stem = stem
			.trim_end_matches(|character: char| character == '.' || character.is_whitespace())
			.to_string();
	}
	if stem.is_empty() {
		"preset.json".to_string()
	} else {
		format!("{stem}.json")
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::font_catalog::FontCatalog;
	use crate::layout::layout_text;
	use crate::model::animation::SourceTextKey;
	use crate::model::appearance::{StrokePosition, TextStroke};
	use crate::model::paragraph::BoxMode;
	use crate::model::rich_text::{KerningOverride, StyleSpan};
	use crate::model::style::CharacterStylePatch;
	use crate::rasterizer::render_text_layer;
	use nade_core::{Affine, AnimationCurve};

	fn temp_dir(tag: &str) -> PathBuf {
		let dir = std::env::temp_dir().join(format!("nade_typography_preset_{tag}_{}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	fn styled_document() -> TextDocument {
		let mut document = TextDocument::new("Hello 世界");
		document.spans.push(StyleSpan::new(
			0,
			5,
			CharacterStylePatch {
				font_weight: Some(700),
				..CharacterStylePatch::default()
			},
		));
		document.kerning_overrides.push(KerningOverride::new(1, -20.0));
		document.animation.font_size = {
			let mut curve = AnimationCurve::default();
			curve.add_key(0.0, 24.0);
			curve
		};
		document.source_text.add_key(2.0, "Bye", Vec::new());
		document
	}

	fn renders(preset: &TextStylePreset) {
		let mut document = TextDocument::new("Subtitle 字幕 123");
		preset.apply_to(&mut document);
		let evaluated = document.evaluate(0.0);
		let layout = layout_text(&evaluated, &FontCatalog::with_bundled_only());
		let center = layout.layout_bounds.center();
		let matrix = Affine::translate((256.0 - center[0]).round(), (256.0 - center[1]).round());
		let layer = render_text_layer(&layout, &evaluated, &matrix, [512, 512]);
		let layer = layer.expect("renders");
		assert!(
			layer.pixels.iter().any(|pixel| pixel[3] > 0.01),
			"{} renders visible pixels",
			preset.name
		);
	}

	#[test]
	fn preset_round_trips_the_look_only() {
		let mut source = TextDocument::new("Title");
		source.default_style.font_size = 96.0;
		source.paragraph.alignment = TextAlign::Center;
		source.appearance.fill = FillStyle::Solid([1.0, 0.0, 0.0, 1.0]);
		let preset = TextStylePreset::from_document("Red title", &source);

		let mut target = TextDocument::new("Body");
		target.paragraph.box_mode = BoxMode::Area {
			width: 100.0,
			height: 50.0,
			overflow: Default::default(),
		};
		preset.apply_to(&mut target);
		assert_eq!(target.text, "Body");
		assert_eq!(target.default_style.font_size, 96.0);
		assert_eq!(target.paragraph.alignment, TextAlign::Center);
		assert!(matches!(target.paragraph.box_mode, BoxMode::Area { .. }));
		assert_eq!(target.appearance.fill, source.appearance.fill);

		let json = serde_json::to_string(&preset).unwrap();
		assert_eq!(serde_json::from_str::<TextStylePreset>(&json).unwrap(), preset);
	}

	#[test]
	fn builtin_presets_round_trip_and_render() {
		let presets = builtin_presets();
		assert_eq!(
			presets.iter().map(|preset| preset.name.as_str()).collect::<Vec<_>>(),
			vec![
				CLEAN_SUBTITLE_PRESET,
				VARIETY_DOUBLE_STROKE_PRESET,
				MINIMAL_TITLE_PRESET,
				VERTICAL_CINEMA_PRESET,
			]
		);
		for preset in &presets {
			let json = preset.to_json_pretty().unwrap();
			assert_eq!(&TextStylePreset::from_json(&json).unwrap(), preset);
			assert_eq!(&builtin_preset(&preset.name.to_uppercase()).unwrap(), preset);
			renders(preset);
		}
		assert!(builtin_preset("Nope").is_none());

		let clean = clean_subtitle_preset();
		assert_eq!(clean.default_style.font_size, 42.0);
		assert_eq!(clean.default_style.font.weight, 600);
		assert_eq!(clean.paragraph_style_subset.alignment, Some(TextAlign::Center));
		assert_eq!(clean.appearance.strokes.len(), 1);
		assert_eq!(clean.appearance.strokes[0].width, 4.0);
		assert_eq!(clean.appearance.strokes[0].color, BLACK);
		assert_eq!(clean.appearance.strokes[0].position, StrokePosition::Outside);
		assert!(clean.appearance.background.enabled);
		assert_eq!(clean.appearance.background.color, [0.0, 0.0, 0.0, 0.62]);
		assert_eq!(clean.appearance.background.padding, [8.0, 16.0, 8.0, 16.0]);
		assert_eq!(clean.appearance.background.corner_radius, 8.0);

		let variety = variety_double_stroke_preset();
		assert_eq!(variety.default_style.font_size, 64.0);
		assert_eq!(variety.default_style.font.weight, 800);
		assert_eq!(variety.appearance.strokes.len(), 2);
		assert_eq!(variety.appearance.strokes[0].width, 5.0);
		assert_eq!(variety.appearance.strokes[1].width, 11.0);
		assert_eq!(variety.appearance.paint_order, PaintOrder::FillOverStroke);

		let minimal = minimal_title_preset();
		assert_eq!(minimal.default_style.font_size, 72.0);
		assert!(minimal.default_style.font.weight <= 400);
		assert_eq!(minimal.default_style.tracking, 120.0);
		assert!(minimal.default_style.features.proportional_metrics);
		assert!(minimal.appearance.strokes.is_empty());
		assert!(!minimal.appearance.background.enabled);

		let vertical = vertical_cinema_preset();
		assert_eq!(
			vertical.paragraph_style_subset.writing_mode,
			Some(WritingMode::VerticalRl)
		);
		assert_eq!(vertical.default_style.font_size, 56.0);
		assert!(vertical.default_style.features.proportional_metrics);
		assert!(!vertical.appearance.strokes.is_empty());
		let mut document = TextDocument::new("Cinema");
		vertical.apply_to(&mut document);
		assert_eq!(document.paragraph.auto_tate_chu_yoko_digits, 2);
	}

	#[test]
	fn apply_keeps_content_spans_kerning_animation_and_source_text() {
		let mut document = styled_document();
		let before = document.clone();
		clean_subtitle_preset().apply_to(&mut document);
		assert_eq!(document.text, before.text);
		assert_eq!(document.spans, before.spans);
		assert_eq!(document.kerning_overrides, before.kerning_overrides);
		assert_eq!(document.animation, before.animation);
		assert_eq!(document.source_text.keys, before.source_text.keys);
		assert_eq!(
			document.source_text.keys[0],
			SourceTextKey {
				time: 2.0,
				text: "Bye".into(),
				spans: Vec::new(),
			}
		);
		assert_eq!(document.animators, before.animators);
		assert_eq!(document.default_style.font_size, 42.0);
		assert_eq!(document.appearance.fill, FillStyle::Solid(WHITE));
		// The look changed, the content did not: evaluation still switches text at 2 s.
		assert_eq!(document.evaluate(0.0).text, "Hello 世界");
		assert_eq!(document.evaluate(2.5).text, "Bye");
		assert_eq!(document.paragraph.box_mode, BoxMode::Point);
	}

	#[test]
	fn apply_drops_curves_of_the_replaced_strokes() {
		let mut document = styled_document();
		let old = document.appearance.add_stroke(TextStroke {
			width: 3.0,
			..TextStroke::default()
		});
		document.animation.stroke_width_curve_mut(old).add_key(0.0, 30.0);
		document.animation.stroke_color_curves_mut(old)[0].add_key(0.0, 0.5);
		let preset = variety_double_stroke_preset();
		preset.apply_to(&mut document);
		assert!(document.animation.stroke_widths.is_empty());
		assert!(document.animation.stroke_colors.is_empty());
		// The preset's strokes render as styled, not with the stale 30 px curve.
		let evaluated = document.evaluate(0.0);
		let widths: Vec<f32> = evaluated.appearance.strokes.iter().map(|stroke| stroke.width).collect();
		let expected: Vec<f32> = preset.appearance.strokes.iter().map(|stroke| stroke.width).collect();
		assert_eq!(widths, expected);
		// Other animation tracks stay.
		assert_eq!(document.animation.font_size, styled_document().animation.font_size);
	}

	#[test]
	fn preset_animators_replace_only_when_present() {
		let mut document = styled_document();
		let mut animator = TextAnimator::new(9, "Existing");
		animator.properties.opacity = Some(0.5);
		document.add_animator(animator);

		let mut preset = minimal_title_preset();
		preset.apply_to(&mut document);
		assert_eq!(document.animators.len(), 1);
		assert_eq!(document.animators[0].name, "Existing");

		let mut incoming = TextAnimator::new(5, "Fade in");
		incoming.properties.opacity = Some(0.0);
		preset.animators = vec![incoming, TextAnimator::new(5, "Second")];
		preset.apply_to(&mut document);
		assert_eq!(
			document
				.animators
				.iter()
				.map(|a| (a.id, a.name.as_str()))
				.collect::<Vec<_>>(),
			vec![(0, "Fade in"), (1, "Second")]
		);
		assert_eq!(document.next_animator_id(), 2);
		assert!(preset.to_json_pretty().unwrap().contains("Fade in"));
	}

	#[cfg(unix)]
	#[test]
	fn preset_scan_skips_symlinks() {
		let dir = temp_dir("symlinks");
		let outside = temp_dir("symlinks_outside");
		let mut real = clean_subtitle_preset();
		real.name = "Real".into();
		real.save_to_file(&dir.join("real.json")).unwrap();
		let mut foreign = minimal_title_preset();
		foreign.name = "Foreign".into();
		foreign.save_to_file(&outside.join("foreign.json")).unwrap();
		std::os::unix::fs::symlink(outside.join("foreign.json"), dir.join("linked.json")).unwrap();

		let presets = load_presets_from_dir(&dir);
		assert_eq!(
			presets.iter().map(|preset| preset.name.as_str()).collect::<Vec<_>>(),
			vec!["Real"]
		);
		fs::remove_dir_all(&dir).unwrap();
		fs::remove_dir_all(&outside).unwrap();
	}

	#[test]
	fn preset_files_save_load_and_scan() {
		let dir = temp_dir("files");
		let mut first = clean_subtitle_preset();
		first.name = "Zeta".into();
		let mut second = minimal_title_preset();
		second.name = "alpha".into();
		first.save_to_file(&dir.join(preset_filename(&first.name))).unwrap();
		second.save_to_file(&dir.join(preset_filename("alpha"))).unwrap();
		// Saving creates missing parents.
		let nested = dir.join("nested").join("deeper");
		first.save_to_file(&nested.join("zeta.json")).unwrap();
		assert!(nested.join("zeta.json").is_file());

		let loaded = TextStylePreset::load_from_file(&dir.join("Zeta.json")).unwrap();
		assert_eq!(loaded, first);
		let raw: TextStylePreset = serde_json::from_str(&fs::read_to_string(dir.join("Zeta.json")).unwrap()).unwrap();
		assert_eq!(raw, first);
		assert!(TextStylePreset::load_from_file(&dir.join("missing.json")).is_err());

		// Non-JSON, unreadable and malformed files are skipped; names sort case-insensitively.
		fs::write(dir.join("notes.txt"), "not a preset").unwrap();
		fs::write(dir.join("broken.json"), "{ not json").unwrap();
		fs::write(dir.join("nameless.json"), r#"{"default_style":{"font_size":11.0}}"#).unwrap();
		let presets = load_presets_from_dir(&dir);
		assert_eq!(
			presets.iter().map(|preset| preset.name.as_str()).collect::<Vec<_>>(),
			vec!["alpha", "nameless", "Zeta"]
		);
		assert_eq!(presets[1].default_style.font_size, 11.0);
		assert!(load_presets_from_dir(&dir.join("absent")).is_empty());
		assert!(!dir.join("Zeta.json.tmp").exists());

		fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn preset_filename_sanitizes_traversal() {
		assert_eq!(preset_filename("Clean Subtitle"), "Clean Subtitle.json");
		assert_eq!(preset_filename("Title.json"), "Title.json");
		assert_eq!(preset_filename("../evil"), "_evil.json");
		assert_eq!(preset_filename("..\\..\\evil"), "_._evil.json");
		assert_eq!(preset_filename("a/b/c"), "a_b_c.json");
		assert_eq!(preset_filename(".."), "preset.json");
		assert_eq!(preset_filename(""), "preset.json");
		assert_eq!(preset_filename("   "), "preset.json");
		assert_eq!(preset_filename("bad\u{0}name\u{1f}"), "bad_name_.json");
		assert_eq!(preset_filename("/etc/passwd"), "_etc_passwd.json");
		let long = "あ".repeat(100);
		let filename = preset_filename(&long);
		assert!(filename.ends_with(".json"));
		assert!(filename.len() <= MAX_FILENAME_STEM + ".json".len());
		for name in ["../evil", "..\\..\\evil", "/etc/passwd", "..", ""] {
			let filename = preset_filename(name);
			assert!(!filename.contains('/'), "{filename}");
			assert!(!filename.contains('\\'), "{filename}");
			assert!(!filename.contains(".."), "{filename}");
			assert_eq!(
				Path::new(&filename).file_name().unwrap().to_string_lossy().as_ref(),
				filename.as_str()
			);
		}
	}
}
