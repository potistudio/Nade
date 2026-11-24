//! Typed messages and property groups of the panel.

use iced::widget::text_editor;
use nade_core::{BlendMode, CompositionId, InstanceId};
use nade_domain::{EffectKind, TransformProperty};
use nade_typography::{
	BackgroundScope, BlockAlign, BoxMode, FillStyle, FontTag, GradientScope, LineBreakMode, LineHeightMode,
	OpenTypeFeatures, OverflowMode, PaintOrder, StrokeJoin, StrokePosition, TextAlign, TextOrientation, TextTransform,
	WritingMode,
};

/// A row in the Transform section. Vector rows edit several channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PropertyGroup {
	Anchor,
	Position,
	Rotation,
	Scale,
	Opacity,
}

impl PropertyGroup {
	/// Rows in After Effects order.
	pub const ALL: [Self; 5] = [Self::Anchor, Self::Position, Self::Scale, Self::Rotation, Self::Opacity];

	/// Scalar channels edited by this row (2D layers: X/Y and Z rotation).
	pub fn channels(self) -> &'static [TransformProperty] {
		match self {
			Self::Anchor => &[TransformProperty::AnchorX, TransformProperty::AnchorY],
			Self::Position => &[TransformProperty::PositionX, TransformProperty::PositionY],
			Self::Rotation => &[TransformProperty::RotationZ],
			Self::Scale => &[TransformProperty::ScaleX, TransformProperty::ScaleY],
			Self::Opacity => &[TransformProperty::Opacity],
		}
	}

	pub fn label(self) -> &'static str {
		match self {
			Self::Anchor => "Anchor",
			Self::Position => "Position",
			Self::Rotation => "Rotation",
			Self::Scale => "Scale",
			Self::Opacity => "Opacity",
		}
	}

	/// Value a channel resets to.
	pub fn default_value(property: TransformProperty) -> f32 {
		match property {
			TransformProperty::ScaleX
			| TransformProperty::ScaleY
			| TransformProperty::ScaleZ
			| TransformProperty::Opacity => 1.0,
			_ => 0.0,
		}
	}
}

/// Collapsible sections of the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
	Layer,
	Transform,
	Text,
	Solid,
	Footage,
	Effects,
}

/// An edit of one effect in the layer's stack.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EffectEdit {
	/// The "fx" switch.
	ToggleEnabled,
	/// Show / hide the effect's controls.
	ToggleExpanded,
	Remove,
	/// One step up (earlier) or down the stack.
	Move {
		up: bool,
	},
	/// Defaults, without keyframes.
	Reset,
	/// Edit one slot at the current time (keys it when animated).
	SetValue {
		slot: usize,
		value: f32,
	},
	/// Stopwatch of a parameter row.
	ToggleKey {
		param: usize,
	},
	/// Move the playhead to the previous / next key of a parameter row.
	JumpToKey {
		param: usize,
		forward: bool,
	},
}

/// An OpenType feature toggle of the Text section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenTypeFeatureKind {
	Kerning,
	/// `palt` in horizontal text, `vpal` in vertical text.
	ProportionalMetrics,
	TabularFigures,
	Ligatures,
	SmallCaps,
}

impl OpenTypeFeatureKind {
	pub const ALL: [Self; 5] = [
		Self::Kerning,
		Self::ProportionalMetrics,
		Self::TabularFigures,
		Self::Ligatures,
		Self::SmallCaps,
	];

	/// Feature tag shown on the chip.
	pub fn tag(self, vertical: bool) -> &'static str {
		match self {
			Self::Kerning => "kern",
			Self::ProportionalMetrics if vertical => "vpal",
			Self::ProportionalMetrics => "palt",
			Self::TabularFigures => "tnum",
			Self::Ligatures => "liga",
			Self::SmallCaps => "smcp",
		}
	}

	/// Human readable name (tooltips).
	pub fn label(self) -> &'static str {
		match self {
			Self::Kerning => "Kerning",
			Self::ProportionalMetrics => "Proportional Metrics",
			Self::TabularFigures => "Tabular Figures",
			Self::Ligatures => "Ligatures",
			Self::SmallCaps => "Small Caps",
		}
	}

	pub fn is_enabled(self, features: &OpenTypeFeatures) -> bool {
		match self {
			Self::Kerning => features.kerning,
			Self::ProportionalMetrics => features.proportional_metrics,
			Self::TabularFigures => features.tabular_figures,
			Self::Ligatures => features.ligatures,
			Self::SmallCaps => features.small_caps,
		}
	}

	pub fn toggle(self, features: &mut OpenTypeFeatures) {
		let slot = match self {
			Self::Kerning => &mut features.kerning,
			Self::ProportionalMetrics => &mut features.proportional_metrics,
			Self::TabularFigures => &mut features.tabular_figures,
			Self::Ligatures => &mut features.ligatures,
			Self::SmallCaps => &mut features.small_caps,
		};
		*slot = !*slot;
	}
}

/// How the glyph interiors are painted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FillKind {
	Solid,
	Linear,
	Radial,
}

impl FillKind {
	pub const ALL: [Self; 3] = [Self::Solid, Self::Linear, Self::Radial];

	/// Kind of an existing [`FillStyle`].
	pub fn of(fill: &FillStyle) -> Self {
		match fill {
			FillStyle::Solid(_) => Self::Solid,
			FillStyle::LinearGradient { .. } => Self::Linear,
			FillStyle::RadialGradient { .. } => Self::Radial,
		}
	}

	pub fn label(self) -> &'static str {
		match self {
			Self::Solid => "Solid",
			Self::Linear => "Linear",
			Self::Radial => "Radial",
		}
	}

	pub fn tip(self) -> &'static str {
		match self {
			Self::Solid => "One color",
			Self::Linear => "Linear gradient across the text",
			Self::Radial => "Radial gradient from a center point",
		}
	}
}

/// An edit of the selected text layer (or of the Text section's own UI state).
#[derive(Debug, Clone, PartialEq)]
pub enum TextEdit {
	/// Raw action of the content editor. Panel-local: becomes [`TextEdit::SetText`] only when
	/// the text actually changed (cursor moves and selections never reach the layer).
	EditorAction(text_editor::Action),
	/// Replace the layer's static text.
	SetText(String),
	/// Font family filter (panel-local).
	SetFontSearch(String),
	/// Pick a catalog family: snaps weight / italic to an available face and clears the
	/// custom font file.
	SetFontFamily(String),
	SetFontWeight(u16),
	ToggleItalic,
	/// Default font size in px.
	SetFontSize(f32),
	/// Default tracking in 1/1000 em.
	SetTracking(f32),
	SetLineHeightMode(LineHeightMode),
	SetWritingMode(WritingMode),
	SetTextAlign(TextAlign),
	/// Point text or an area box (sizes in px).
	SetBoxMode(BoxMode),
	/// Area box size in px.
	SetAreaSize {
		width: f32,
		height: f32,
	},
	SetOverflowMode(OverflowMode),
	/// Block (across lines) alignment inside the box / around the anchor.
	SetBlockAlign(BlockAlign),
	SetLineBreakMode(LineBreakMode),
	/// Extra spacing between paragraphs in px.
	SetParagraphSpacing(f32),
	/// Horizontal glyph scale (1.0 = 100 %).
	SetHorizontalScale(f32),
	/// Vertical glyph scale (1.0 = 100 %).
	SetVerticalScale(f32),
	/// Baseline shift in px (positive moves glyphs up).
	SetBaselineShift(f32),
	/// Synthetic emboldening in px.
	SetFauxBold(f32),
	/// Synthetic slant in degrees.
	SetFauxItalic(f32),
	SetTextTransform(TextTransform),
	/// Glyph orientation in vertical text.
	SetTextOrientation(TextOrientation),
	/// Longest run of ASCII digits set tate-chu-yoko automatically.
	SetAutoTateChuYokoDigits(u8),
	/// Manual 縦中横 for the whole layer.
	ToggleTateChuYoko,
	ToggleFeature(OpenTypeFeatureKind),
	/// Variable font axis coordinate (user space).
	SetVariationAxis {
		tag: FontTag,
		value: f32,
	},
	/// Back to the font's default axis coordinates.
	ResetVariationAxes,

	// Appearance: fill.
	/// Solid / linear / radial, keeping the primary color and any gradient stops.
	SetFillKind(FillKind),
	/// Linear gradient direction in degrees (0 = left → right, 90 = top → bottom).
	SetGradientAngle(f32),
	/// Radial gradient center in scope coordinates (0.5, 0.5 = middle).
	SetGradientCenter {
		x: f32,
		y: f32,
	},
	/// Radial gradient radius, relative to the larger side of the scope bounds.
	SetGradientRadius(f32),
	SetGradientScope(GradientScope),
	SetGradientStopColor {
		index: usize,
		color: [f32; 4],
	},
	/// Stop position along the gradient (`0.0..=1.0`).
	SetGradientStopOffset {
		index: usize,
		offset: f32,
	},
	/// Insert a stop into the widest gap, sampling its color.
	AddGradientStop,
	RemoveGradientStop(usize),

	// Appearance: strokes.
	/// Append a black, 4 px, outside, round stroke.
	AddStroke,
	RemoveStroke(u32),
	/// Move a stroke one step towards the front (`up`) or the back of the stack.
	MoveStroke {
		id: u32,
		up: bool,
	},
	ToggleStrokeEnabled(u32),
	SetStrokeWidth {
		id: u32,
		width: f32,
	},
	SetStrokeColor {
		id: u32,
		color: [f32; 4],
	},
	SetStrokePosition {
		id: u32,
		position: StrokePosition,
	},
	SetStrokeJoin {
		id: u32,
		join: StrokeJoin,
	},
	SetStrokeMiterLimit {
		id: u32,
		limit: f32,
	},
	/// Drop-stroke offset in px.
	SetStrokeOffset {
		id: u32,
		x: f32,
		y: f32,
	},
	SetPaintOrder(PaintOrder),

	// Appearance: background box (座布団).
	ToggleBackground,
	SetBackgroundScope(BackgroundScope),
	SetBackgroundColor([f32; 4]),
	/// One padding side in px: `0` top, `1` right, `2` bottom, `3` left.
	SetBackgroundPadding {
		index: usize,
		value: f32,
	},
	SetBackgroundCornerRadius(f32),
	SetBackgroundBorderWidth(f32),
	SetBackgroundBorderColor([f32; 4]),

	// Appearance: decorations.
	ToggleUnderline,
	ToggleStrikethrough,
	/// Line thickness in px (`0.0` = automatic, from the font metrics).
	SetDecorationThickness(f32),

	/// Reset the selected text (inline editing in the viewer) to the layer's default style.
	ClearSelectionStyle,
}

/// Messages for the inspector panel
#[derive(Debug, Clone)]
pub enum InspectorMessage {
	/// Edit one channel at the current time (keys it when animated).
	SetChannel {
		property: TransformProperty,
		value: f32,
	},
	/// Stopwatch: add or remove keys for the row at the current time.
	ToggleKeyframe(PropertyGroup),
	/// Move the playhead to the previous / next key of the row.
	JumpToKey {
		group: PropertyGroup,
		forward: bool,
	},
	ResetTransform,
	ToggleSection(Section),
	/// Lock X/Y scale together.
	ToggleScaleLink,
	Rename(String),
	/// Text section edit of the selected text layer.
	Text(TextEdit),
	SetFillChannel {
		index: usize,
		value: f32,
	},
	SetFillRgb([f32; 3]),
	HexEdited(String),
	HexSubmitted,
	/// Solid layer size in composition pixels.
	SetSolidSize {
		width: f32,
		height: f32,
	},
	/// Scale the layer so its picture fits the composition frame.
	FitToComposition,
	/// Composition length in seconds.
	SetCompositionDuration(f32),
	/// Trim / extend the composition to end with its last layer.
	FitCompositionToLayers,
	/// Composition background color (RGB, 0..1).
	SetCompositionBackground([f32; 3]),
	/// Parent layer (None = no parent); keeps the layer where it is.
	SetParent(Option<InstanceId>),
	SetBlendMode(BlendMode),
	/// Open the composition a comp layer plays.
	OpenNestedComposition,
	/// Place the shown composition as a layer in another composition.
	NestInto(CompositionId),
	/// Append an effect to the selected layer.
	AddEffect(EffectKind),
	RemoveAllEffects,
	/// Edit effect `id` of the selected layer.
	Effect {
		id: u32,
		edit: EffectEdit,
	},
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn rows_cover_distinct_channels() {
		let mut seen = Vec::new();
		for group in PropertyGroup::ALL {
			for channel in group.channels() {
				assert!(!seen.contains(channel));
				seen.push(*channel);
			}
		}
		assert_eq!(PropertyGroup::default_value(TransformProperty::ScaleX), 1.0);
		assert_eq!(PropertyGroup::default_value(TransformProperty::PositionY), 0.0);
	}

	#[test]
	fn feature_kinds_toggle_their_own_flag() {
		for kind in OpenTypeFeatureKind::ALL {
			let mut features = OpenTypeFeatures::default();
			let before = features;
			kind.toggle(&mut features);
			assert_ne!(kind.is_enabled(&features), kind.is_enabled(&before));
			for other in OpenTypeFeatureKind::ALL.into_iter().filter(|other| *other != kind) {
				assert_eq!(other.is_enabled(&features), other.is_enabled(&before));
			}
		}
		assert_eq!(OpenTypeFeatureKind::ProportionalMetrics.tag(false), "palt");
		assert_eq!(OpenTypeFeatureKind::ProportionalMetrics.tag(true), "vpal");
	}
}
