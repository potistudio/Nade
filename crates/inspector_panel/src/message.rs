//! Typed messages and property groups of the panel.

use iced::widget::text_editor;
use nade_core::color::{AlphaMode, InputColorSpace, Look, ViewTransform};
use nade_core::{BlendMode, CompositionId, InstanceId};
use nade_domain::{EffectKind, EffectStack, Instance, TransformProperty};
use nade_typography::{
	AnchorGrouping, AnimatorChannel, BackgroundScope, BlockAlign, BoxMode, ColorGlyphPaint, FillStyle, FontTag,
	GradientScope, LineBreakMode, LineHeightMode, OpenTypeFeatures, OverflowMode, PaintOrder, RangeShape, RangeUnit,
	StrokeJoin, StrokePosition, TextAlign, TextAnimatorPreset, TextEffectScope, TextOrientation, TextPropertyChannel,
	TextTransform, WritingMode,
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

/// Which effect stack the Effects section shows and edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EffectTarget {
	/// The layer's own stack, run on the whole rendered layer.
	#[default]
	Layer,
	/// The text's stack, run on the selected characters (the whole text without a selection)
	/// as one piece.
	TextSpan,
	/// The text's stack, run on every selected glyph on its own.
	Glyph,
}

impl EffectTarget {
	pub const ALL: [Self; 3] = [Self::Layer, Self::TextSpan, Self::Glyph];

	/// The scope text effects get, `None` for the layer.
	pub fn text_scope(self) -> Option<TextEffectScope> {
		match self {
			Self::Layer => None,
			Self::TextSpan => Some(TextEffectScope::Span),
			Self::Glyph => Some(TextEffectScope::Glyph),
		}
	}

	pub fn label(self) -> &'static str {
		match self.text_scope() {
			None => "Layer",
			Some(scope) => scope.label(),
		}
	}

	/// Whether effect edits with this target go to `instance`'s text (not its own stack).
	pub fn targets_text(self, instance: &Instance) -> bool {
		self.text_scope().is_some() && instance.content().as_text_document().is_some()
	}

	/// The stack effect edits with this target change on `instance`: its own, or with a text
	/// target on a text layer the effects of the first `selection` character (the whole
	/// text's without a selection).
	pub fn stack(self, instance: &Instance, selection: Option<std::ops::Range<usize>>) -> &EffectStack {
		match instance.content().as_text_document() {
			Some(document) if self.text_scope().is_some() => {
				document.effects_at(selection.map_or(0, |range| range.start))
			}
			_ => &instance.effects,
		}
	}
}

impl std::fmt::Display for EffectTarget {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.label())
	}
}

/// An edit of one effect in the targeted stack.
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

/// Group of keyframeable layer text properties (one stopwatch per inspector row).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextPropertyKeyGroup {
	FontSize,
	Tracking,
	LineHeight,
	/// The RGBA channels of a solid fill.
	FillColor,
	/// Width of the stroke with this id.
	StrokeWidth(u32),
	/// The RGBA channels of the stroke with this id.
	StrokeColor(u32),
	/// Palette of the color glyphs.
	Palette,
	/// The RGBA channels of this palette entry's override.
	PaletteColor(u16),
	/// One variable font axis of the default style.
	Variation(FontTag),
}

impl TextPropertyKeyGroup {
	/// Property channels the stopwatch keys together.
	pub fn channels(self) -> Vec<TextPropertyChannel> {
		match self {
			Self::FontSize => vec![TextPropertyChannel::FontSize],
			Self::Tracking => vec![TextPropertyChannel::Tracking],
			Self::LineHeight => vec![TextPropertyChannel::LineHeight],
			Self::FillColor => TextPropertyChannel::FILL_COLOR.to_vec(),
			Self::StrokeWidth(id) => vec![TextPropertyChannel::StrokeWidth(id)],
			Self::StrokeColor(id) => TextPropertyChannel::stroke_color(id).to_vec(),
			Self::Palette => vec![TextPropertyChannel::Palette],
			Self::PaletteColor(entry) => TextPropertyChannel::palette_color(entry).to_vec(),
			Self::Variation(tag) => vec![TextPropertyChannel::Variation(tag)],
		}
	}

	pub fn label(self) -> &'static str {
		match self {
			Self::FontSize => "Font Size",
			Self::Tracking => "Tracking",
			Self::LineHeight => "Line Height",
			Self::FillColor => "Fill Color",
			Self::StrokeWidth(_) => "Stroke Width",
			Self::StrokeColor(_) => "Stroke Color",
			Self::Palette => "Palette",
			Self::PaletteColor(_) => "Palette Color",
			Self::Variation(_) => "Variation",
		}
	}
}

/// The channels one animator row keys together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimatorKeyGroup {
	SelectorStart,
	SelectorEnd,
	SelectorOffset,
	SelectorAmount,
	SelectorEaseHigh,
	SelectorEaseLow,
	Position,
	Scale,
	Rotation,
	Skew,
	Tracking,
	Opacity,
	FillColor,
	StrokeColor,
	StrokeWidth,
}

impl AnimatorKeyGroup {
	/// Channels the row's stopwatch keys together.
	pub fn channels(self) -> &'static [AnimatorChannel] {
		match self {
			Self::SelectorStart => &[AnimatorChannel::SelectorStart],
			Self::SelectorEnd => &[AnimatorChannel::SelectorEnd],
			Self::SelectorOffset => &[AnimatorChannel::SelectorOffset],
			Self::SelectorAmount => &[AnimatorChannel::SelectorAmount],
			Self::SelectorEaseHigh => &[AnimatorChannel::SelectorEaseHigh],
			Self::SelectorEaseLow => &[AnimatorChannel::SelectorEaseLow],
			Self::Position => &[AnimatorChannel::PositionX, AnimatorChannel::PositionY],
			Self::Scale => &[AnimatorChannel::ScaleX, AnimatorChannel::ScaleY],
			Self::Rotation => &[AnimatorChannel::Rotation],
			Self::Skew => &[AnimatorChannel::Skew, AnimatorChannel::SkewAxis],
			Self::Tracking => &[AnimatorChannel::Tracking],
			Self::Opacity => &[AnimatorChannel::Opacity],
			Self::FillColor => &[
				AnimatorChannel::FillColor(0),
				AnimatorChannel::FillColor(1),
				AnimatorChannel::FillColor(2),
				AnimatorChannel::FillColor(3),
			],
			Self::StrokeColor => &[
				AnimatorChannel::StrokeColor(0),
				AnimatorChannel::StrokeColor(1),
				AnimatorChannel::StrokeColor(2),
				AnimatorChannel::StrokeColor(3),
			],
			Self::StrokeWidth => &[AnimatorChannel::StrokeWidth],
		}
	}

	pub fn label(self) -> &'static str {
		match self {
			Self::SelectorStart => "Start",
			Self::SelectorEnd => "End",
			Self::SelectorOffset => "Offset",
			Self::SelectorAmount => "Amount",
			Self::SelectorEaseHigh => "Ease Hi",
			Self::SelectorEaseLow => "Ease Lo",
			Self::Position => "Position",
			Self::Scale => "Scale",
			Self::Rotation => "Rotation",
			Self::Skew => "Skew",
			Self::Tracking => "Tracking",
			Self::Opacity => "Opacity",
			Self::FillColor => "Fill Color",
			Self::StrokeColor => "Stroke Color",
			Self::StrokeWidth => "Stroke Width",
		}
	}
}

/// Properties an animator only applies while they are switched on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimatorOptionalProp {
	/// Target opacity, `0..=1`.
	Opacity,
	FillColor,
	StrokeColor,
	/// Target stroke width, px.
	StrokeWidth,
}

impl AnimatorOptionalProp {
	pub const ALL: [Self; 4] = [Self::Opacity, Self::FillColor, Self::StrokeColor, Self::StrokeWidth];

	pub fn label(self) -> &'static str {
		match self {
			Self::Opacity => "Opacity",
			Self::FillColor => "Fill",
			Self::StrokeColor => "Stroke",
			Self::StrokeWidth => "Width",
		}
	}

	/// Value the property starts with when it is switched on.
	pub fn default_scalar(self) -> f32 {
		match self {
			Self::Opacity => 0.0,
			Self::StrokeWidth => 4.0,
			Self::FillColor | Self::StrokeColor => 1.0,
		}
	}

	/// Color the property starts with when it is switched on.
	pub fn default_color(self) -> [f32; 4] {
		match self {
			Self::FillColor => [1.0, 0.2, 0.2, 1.0],
			Self::StrokeColor | Self::StrokeWidth => [0.0, 0.0, 0.0, 1.0],
			Self::Opacity => [1.0; 4],
		}
	}
}

/// Which of an animator's two optional colors an edit targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimatorColorTarget {
	Fill,
	Stroke,
}

/// An edit of one animator of the selected text layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextAnimatorEdit {
	/// The "fx" switch.
	ToggleEnabled,
	/// Show / hide the animator's controls.
	ToggleExpanded,
	Remove,
	/// One step up (earlier) or down the stack.
	Move {
		up: bool,
	},
	SetUnit(RangeUnit),
	SetShape(RangeShape),
	SetAnchorGrouping(AnchorGrouping),
	/// Anchor inside each group, percent of the group bounds.
	SetGroupingAlignment {
		x: f32,
		y: f32,
	},
	ToggleRandomize,
	SetRandomSeed(u32),
	/// Edit one channel at the current time (keys it when animated).
	SetChannel {
		channel: AnimatorChannel,
		value: f32,
	},
	/// Stopwatch of a channel row.
	ToggleChannelGroupKey(AnimatorKeyGroup),
	/// Move the playhead to the previous / next key of a channel row.
	JumpToChannelGroupKey {
		group: AnimatorKeyGroup,
		forward: bool,
	},
	/// Switch an optional property on (with a default value) or off (dropping its curves).
	ToggleOptionalProperty(AnimatorOptionalProp),
	/// RGB of an optional color, keeping its alpha.
	SetColorRgb {
		target: AnimatorColorTarget,
		rgb: [f32; 3],
	},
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
	/// Search text of the font picker (panel-local).
	SetFontSearch(String),
	/// The font picker closed without a pick: drops its search text (panel-local).
	ClearFontSearch,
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

	// Appearance: color glyphs (color fonts, emoji).
	SetColorGlyphPaint(ColorGlyphPaint),
	/// `CPAL` palette; a fraction blends two neighbors.
	SetPalette(f32),
	/// Color a palette entry is replaced with (adds the override when there is none).
	SetPaletteColor {
		entry: u16,
		color: [f32; 4],
	},
	/// Back to the font's color.
	RemovePaletteColor(u16),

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

	// Keyframes.
	/// Stopwatch of the Content row (source text hold keys).
	ToggleSourceTextKey,
	/// Move the playhead to the previous / next source text key.
	JumpToSourceTextKey {
		forward: bool,
	},
	/// Stopwatch of a layer property row (all of its channels).
	TogglePropertyKey(TextPropertyKeyGroup),
	/// Move the playhead to the previous / next key of a layer property row.
	JumpToPropertyKey {
		group: TextPropertyKeyGroup,
		forward: bool,
	},

	// Animators.
	/// Append a blank animator.
	AddAnimator,
	/// Append a keyed preset animator.
	AddAnimatorPreset(TextAnimatorPreset),
	/// Edit animator `id` of the selected text layer.
	Animator {
		id: u32,
		edit: TextAnimatorEdit,
	},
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
	/// Whether a solid layer has the size of its composition (it follows composition resizes).
	SetSolidMatchesComposition(bool),
	/// Scale the layer so its picture fits the composition frame.
	FitToComposition,
	/// Composition frame size in pixels.
	SetCompositionSize {
		width: u32,
		height: u32,
	},
	/// Composition length in seconds.
	SetCompositionDuration(f32),
	/// Trim / extend the composition to end with its last layer.
	FitCompositionToLayers,
	/// Composition background color (RGB, 0..1).
	SetCompositionBackground([f32; 3]),
	/// View transform (tone mapping) of the composition.
	SetCompositionView(ViewTransform),
	/// Look of the composition's view transform.
	SetCompositionLook(Look),
	/// Exposure of the composition's view, in stops.
	SetCompositionExposure(f32),
	/// Parent layer (None = no parent); keeps the layer where it is.
	SetParent(Option<InstanceId>),
	SetBlendMode(BlendMode),
	/// Pass of a multi-layer OpenEXR source the layer shows.
	SetExrLayer(String),
	/// Color space the footage of a media layer's asset is in.
	SetFootageColorSpace(InputColorSpace),
	/// View transform applied as the footage of a media layer's asset comes
	/// in (`None`: kept as scene-linear light).
	SetFootageView(Option<ViewTransform>),
	/// How the footage of a media layer's asset stores its alpha.
	SetFootageAlpha(AlphaMode),
	/// Look of the footage's input view.
	SetFootageLook(Look),
	/// Exposure of the footage's input view, in stops.
	SetFootageExposure(f32),
	/// Pick other footage for the asset (Replace Footage).
	ReplaceFootage,
	/// Frames per second the asset's image sequence plays at (`None`: the
	/// composition's rate).
	SetFootageRate(Option<f32>),
	/// Open the composition a comp layer plays.
	OpenNestedComposition,
	/// Place the shown composition as a layer in another composition.
	NestInto(CompositionId),
	/// Which stack the Effects section edits (text layers only).
	SetEffectTarget(EffectTarget),
	/// Append an effect to the targeted stack of the selected layer.
	AddEffect(EffectKind),
	RemoveAllEffects,
	/// Edit effect `id` of the targeted stack of the selected layer.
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
	fn property_key_groups_cover_distinct_channels() {
		let groups = [
			TextPropertyKeyGroup::FontSize,
			TextPropertyKeyGroup::Tracking,
			TextPropertyKeyGroup::LineHeight,
			TextPropertyKeyGroup::FillColor,
			TextPropertyKeyGroup::StrokeWidth(1),
			TextPropertyKeyGroup::StrokeColor(1),
			TextPropertyKeyGroup::Palette,
			TextPropertyKeyGroup::PaletteColor(1),
			TextPropertyKeyGroup::Variation(FontTag::WEIGHT),
		];
		let mut seen: Vec<TextPropertyChannel> = Vec::new();
		for group in groups {
			assert!(!group.label().is_empty());
			for channel in group.channels() {
				assert!(!seen.contains(&channel), "{channel:?} is in two rows");
				seen.push(channel);
			}
		}
		assert_eq!(TextPropertyKeyGroup::FillColor.channels().len(), 4);
		assert_eq!(TextPropertyKeyGroup::StrokeColor(3).channels().len(), 4);
		assert_eq!(
			TextPropertyKeyGroup::StrokeWidth(2).channels(),
			vec![TextPropertyChannel::StrokeWidth(2)]
		);
	}

	#[test]
	fn animator_key_groups_cover_their_rows() {
		let groups = [
			AnimatorKeyGroup::SelectorStart,
			AnimatorKeyGroup::SelectorEnd,
			AnimatorKeyGroup::SelectorOffset,
			AnimatorKeyGroup::SelectorAmount,
			AnimatorKeyGroup::SelectorEaseHigh,
			AnimatorKeyGroup::SelectorEaseLow,
			AnimatorKeyGroup::Position,
			AnimatorKeyGroup::Scale,
			AnimatorKeyGroup::Rotation,
			AnimatorKeyGroup::Skew,
			AnimatorKeyGroup::Tracking,
			AnimatorKeyGroup::Opacity,
			AnimatorKeyGroup::FillColor,
			AnimatorKeyGroup::StrokeColor,
			AnimatorKeyGroup::StrokeWidth,
		];
		let mut seen: Vec<AnimatorChannel> = Vec::new();
		for group in groups {
			assert!(!group.label().is_empty());
			assert!(!group.channels().is_empty());
			for channel in group.channels() {
				assert!(!seen.contains(channel), "{channel:?} is in two rows");
				seen.push(*channel);
			}
		}
		assert_eq!(
			AnimatorKeyGroup::Position.channels(),
			&[AnimatorChannel::PositionX, AnimatorChannel::PositionY]
		);
		assert_eq!(AnimatorKeyGroup::FillColor.channels().len(), 4);
		assert_eq!(seen.len(), AnimatorChannel::ALL.len(), "every channel has a row");
	}

	#[test]
	fn optional_animator_properties_have_defaults() {
		assert_eq!(AnimatorOptionalProp::ALL.len(), 4);
		assert_eq!(AnimatorOptionalProp::Opacity.default_scalar(), 0.0);
		assert_eq!(AnimatorOptionalProp::StrokeWidth.default_scalar(), 4.0);
		assert_eq!(AnimatorOptionalProp::FillColor.default_color(), [1.0, 0.2, 0.2, 1.0]);
		assert_eq!(AnimatorOptionalProp::StrokeColor.default_color(), [0.0, 0.0, 0.0, 1.0]);
		for prop in AnimatorOptionalProp::ALL {
			assert!(!prop.label().is_empty());
		}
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
