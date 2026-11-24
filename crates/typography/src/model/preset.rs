//! Reusable text looks (font, paragraph basics and appearance) without the content.

use serde::{Deserialize, Serialize};

use super::appearance::TextAppearance;
use super::document::TextDocument;
use super::paragraph::{BlockAlign, LineBreakMode, LineHeightMode, ParagraphStyle, TextAlign, WritingMode};
use super::style::CharacterStyle;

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
}

impl TextStylePreset {
	/// Captures the look of `document` (spans, animation and content are not included).
	pub fn from_document(name: impl Into<String>, document: &TextDocument) -> Self {
		Self {
			name: name.into(),
			default_style: document.default_style.clone(),
			paragraph_style_subset: ParagraphStyleSubset::from_paragraph(&document.paragraph),
			appearance: document.appearance.clone(),
		}
	}

	/// Replaces the look of `document`, keeping its text, spans, box and animation.
	pub fn apply_to(&self, document: &mut TextDocument) {
		document.default_style = self.default_style.clone();
		self.paragraph_style_subset.apply_to(&mut document.paragraph);
		document.appearance = self.appearance.clone();
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::appearance::FillStyle;
	use crate::model::paragraph::BoxMode;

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
}
