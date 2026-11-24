//! Layer edits from the inspector: applied to the selected instance with
//! the panel's context, reporting what the shell should do next.

use std::ops::Range;

use crate::fonts::closest_variant;
use crate::message::{EffectEdit, FillKind, InspectorMessage, PropertyGroup, TextEdit};
use nade_constants::icons::Icon;
use nade_domain::{Instance, InstanceContent, LayerEffect, TransformProperty};
use nade_typography::{
	BLACK, BoxMode, CharacterStyle, CharacterStylePatch, FillStyle, FontCatalog, FontTag, GradientScope, GradientStop,
	LineHeightMode, MAX_FONT_WEIGHT, MIN_FONT_WEIGHT, OverflowMode, TextDocument, TextStroke, VariableAxisInfo,
	flatten_spans, sample_stops, style_at,
};

/// Smallest default font size (px).
const MIN_FONT_SIZE: f32 = 1.0;
/// Smallest automatic line height (multiple of the font size).
const MIN_AUTO_LINE_HEIGHT: f32 = 0.1;
/// Smallest fixed line height (px).
const MIN_FIXED_LINE_HEIGHT: f32 = 1.0;
/// Smallest area box side (px).
const MIN_AREA_SIZE: f32 = 1.0;
/// Largest area box side (px).
const MAX_AREA_SIZE: f32 = 100_000.0;
/// Limits of the glyph scale factors (1.0 = 100 %).
const MIN_GLYPH_SCALE: f32 = 0.1;
const MAX_GLYPH_SCALE: f32 = 10.0;
/// Largest synthetic emboldening (px).
const MAX_FAUX_BOLD: f32 = 20.0;
/// Largest synthetic slant (degrees, either way).
const MAX_FAUX_ITALIC: f32 = 45.0;
/// Longest run of ASCII digits set tate-chu-yoko automatically.
const MAX_AUTO_TCY_DIGITS: u8 = 4;
/// Smallest radial gradient radius (normalized units).
const MIN_GRADIENT_RADIUS: f32 = 0.01;
/// Center of a gradient converted from a solid fill.
const DEFAULT_GRADIENT_CENTER: [f32; 2] = [0.5, 0.5];
/// Radius of a gradient converted from a solid fill.
const DEFAULT_GRADIENT_RADIUS: f32 = 0.5;
/// A gradient always keeps a start and an end stop.
const MIN_GRADIENT_STOPS: usize = 2;
/// Miter limit range (it caps the spikes of `StrokeJoin::Miter`).
const MIN_MITER_LIMIT: f32 = 1.0;
const MAX_MITER_LIMIT: f32 = 50.0;
/// Background box padding sides: top, right, bottom, left.
const BACKGROUND_PADDING_SIDES: usize = 4;

/// Shell context for applying an inspector edit to a layer.
#[derive(Debug, Clone)]
pub struct EditContext {
	/// Composition time the edit applies at.
	pub time: f32,
	/// Composition fps (key toasts show its timecode).
	pub fps: f32,
	/// Lock X/Y scale together.
	pub scale_linked: bool,
	/// Pending hex color draft, consumed by `HexSubmitted`.
	pub hex_draft: Option<String>,
	/// Composition frame size in pixels (fit math).
	pub frame: [f32; 2],
	/// Selected text of the layer being edited inline (byte range into its text). While it
	/// is non-empty, character-level Text edits and the solid fill color apply to this range
	/// as a style span instead of the layer's default style.
	pub text_selection: Option<Range<usize>>,
}

impl EditContext {
	/// The selection when it covers at least one byte.
	fn span_selection(&self) -> Option<Range<usize>> {
		self.text_selection.clone().filter(|range| range.start < range.end)
	}
}

/// What the shell should do after a layer edit.
#[derive(Debug, Default)]
pub struct EditOutcome {
	/// Toast to show (icon, text).
	pub toast: Option<(Icon, String)>,
	/// Playhead time to jump to (key navigation); skips the preview refresh.
	pub jump: Option<f32>,
	/// New layer name; the shell fans it out to the timeline clips.
	pub renamed: Option<String>,
	/// Id of the added effect; the shell expands and reveals the section.
	pub added_effect: Option<u32>,
}

/// Applies a layer edit to the instance, returning the shell work.
///
/// Panel-UI, composition and orchestration messages never reach this
/// function; the shell has already classified them.
pub fn apply_layer_edit(obj: &mut Instance, msg: InspectorMessage, ctx: &EditContext) -> EditOutcome {
	let mut outcome = EditOutcome::default();
	let time = ctx.time;

	match msg {
		InspectorMessage::SetChannel { property, value } => {
			let partner = match property {
				TransformProperty::ScaleX => Some(TransformProperty::ScaleY),
				TransformProperty::ScaleY => Some(TransformProperty::ScaleX),
				_ => None,
			};
			// 縦横比を固定: 変化率をもう一方の軸にも掛ける
			if let (true, Some(partner)) = (ctx.scale_linked, partner) {
				let previous = obj.property_at(property, time);
				let other = obj.property_at(partner, time);
				let other_next = if previous.abs() > f32::EPSILON {
					other * value / previous
				} else {
					value
				};
				obj.set_property_at(partner, time, other_next);
			}
			obj.set_property_at(property, time, value);
		}
		InspectorMessage::ToggleKeyframe(group) => {
			let channels = group.channels();
			let on_key = channels
				.iter()
				.any(|property| obj.animation.curve(*property).key_at(time).is_some());
			for property in channels {
				let has_key = obj.animation.curve(*property).key_at(time).is_some();
				if has_key == on_key {
					obj.toggle_key_at(*property, time);
				}
			}
			let timecode = nade_core::timecode::format(time, ctx.fps);
			outcome.toast = Some(if on_key {
				(Icon::Keyframe, format!("Removed {} key at {timecode}", group.label()))
			} else {
				(Icon::KeyframeFilled, format!("Keyed {} at {timecode}", group.label()))
			});
		}
		InspectorMessage::JumpToKey { group, forward } => {
			let times = group.channels().iter().filter_map(|property| {
				let curve = obj.animation.curve(*property);
				if forward {
					curve.next_key_time(time)
				} else {
					curve.previous_key_time(time)
				}
			});
			outcome.jump = if forward {
				times.reduce(f32::min)
			} else {
				times.reduce(f32::max)
			};
		}
		InspectorMessage::ResetTransform => {
			for group in PropertyGroup::ALL {
				for property in group.channels() {
					obj.set_property_at(*property, time, PropertyGroup::default_value(*property));
				}
			}
			outcome.toast = Some((Icon::Reset, "Transform reset".to_string()));
		}
		InspectorMessage::Rename(name) => {
			obj.name = name.clone();
			outcome.renamed = Some(name);
		}
		InspectorMessage::Text(edit) => {
			if let Some(document) = obj.content_mut().text_document_mut() {
				edit_text(document, edit, FontCatalog::global(), ctx.text_selection.clone());
			}
		}
		// 選択範囲があるテキストは、塗り色を範囲のスタイルとして上書きする
		InspectorMessage::SetFillChannel { .. } | InspectorMessage::SetFillRgb(_) | InspectorMessage::HexSubmitted
			if ctx.span_selection().is_some() && obj.content().as_text_document().is_some() =>
		{
			if let (Some(range), Some(document)) = (ctx.span_selection(), obj.content_mut().text_document_mut()) {
				edit_selection_fill(document, range, &msg, ctx.hex_draft.as_deref());
			}
		}
		InspectorMessage::SetFillChannel { index, value } => {
			if let Some(color) = obj.content_mut().fill_color_mut()
				&& let Some(slot) = color.get_mut(index)
			{
				*slot = value.clamp(0.0, 1.0);
			}
		}
		InspectorMessage::SetFillRgb(rgb) => {
			if let Some(color) = obj.content_mut().fill_color_mut() {
				color[..3].copy_from_slice(&rgb);
			}
		}
		InspectorMessage::HexSubmitted => {
			if let Some(rgb) = ctx.hex_draft.as_deref().and_then(parse_hex_color)
				&& let Some(color) = obj.content_mut().fill_color_mut()
			{
				color[..3].copy_from_slice(&rgb);
			}
		}
		InspectorMessage::SetSolidSize { width, height } => {
			if let Some((slot_width, slot_height)) = obj.content_mut().solid_size_mut() {
				*slot_width = width.max(1.0);
				*slot_height = height.max(1.0);
			}
		}
		InspectorMessage::FitToComposition => {
			let [width, height] = match obj.content() {
				InstanceContent::Media(source) => source.size(),
				InstanceContent::Solid { width, height, .. } => [*width, *height],
				_ => [0.0, 0.0],
			};
			if width > 0.0 && height > 0.0 {
				let fit = (ctx.frame[0] / width).min(ctx.frame[1] / height);
				obj.set_property_at(TransformProperty::ScaleX, time, fit);
				obj.set_property_at(TransformProperty::ScaleY, time, fit);
				obj.set_property_at(TransformProperty::PositionX, time, 0.0);
				obj.set_property_at(TransformProperty::PositionY, time, 0.0);
				outcome.toast = Some((Icon::Fit, "Fit to composition".to_string()));
			}
		}
		InspectorMessage::SetBlendMode(mode) => obj.blend_mode = mode,
		InspectorMessage::AddEffect(kind) => {
			outcome.added_effect = Some(obj.add_effect(kind));
			outcome.toast = Some((Icon::Sparkle, format!("Added {}", kind.name())));
		}
		InspectorMessage::RemoveAllEffects => {
			let count = obj.effects.len();
			obj.effects.clear();
			outcome.toast = Some((
				Icon::Trash,
				format!("Removed {count} effect{}", if count == 1 { "" } else { "s" }),
			));
		}
		InspectorMessage::Effect { id, edit } => {
			let (toast, jump) = edit_effect(obj, id, edit, time, ctx.fps);
			outcome.toast = toast;
			outcome.jump = jump;
		}
		_ => {}
	}

	outcome
}

/// Applies a Text section edit to the layer's default style / paragraph settings, or, with a
/// non-empty `selection`, character-level edits to that range as a style span.
///
/// Numeric input is clamped (size ≥ 1 px, line height ≥ 0.1× / 1 px, weight 100..=900,
/// axis coordinates to the axis range); non-finite values are ignored.
fn edit_text(document: &mut TextDocument, edit: TextEdit, catalog: &FontCatalog, selection: Option<Range<usize>>) {
	let selection = selection.filter(|range| range.start < range.end);
	if edit == TextEdit::ClearSelectionStyle {
		if let Some(range) = selection {
			document.clear_style_in_range(range);
		}
		return;
	}
	if let Some(range) = selection
		&& is_character_edit(&edit)
	{
		edit_selection_style(document, range, edit, catalog);
		return;
	}
	if is_character_edit(&edit) {
		edit_character_style(&mut document.default_style, edit, catalog);
		return;
	}
	match edit {
		TextEdit::SetText(text) => document.text = text,
		TextEdit::SetLineHeightMode(mode) => {
			if mode.value().is_finite() {
				document.paragraph.line_height = match mode {
					LineHeightMode::Auto(value) => LineHeightMode::Auto(value.max(MIN_AUTO_LINE_HEIGHT)),
					LineHeightMode::Fixed(value) => LineHeightMode::Fixed(value.max(MIN_FIXED_LINE_HEIGHT)),
				};
			}
		}
		TextEdit::SetWritingMode(mode) => document.paragraph.writing_mode = mode,
		TextEdit::SetTextAlign(align) => document.paragraph.alignment = align,
		TextEdit::SetBoxMode(mode) => {
			document.paragraph.box_mode = match mode {
				BoxMode::Point => BoxMode::Point,
				BoxMode::Area {
					width,
					height,
					overflow,
				} => {
					let [width, height] = clamp_area_size(width, height);
					BoxMode::Area {
						width,
						height,
						overflow,
					}
				}
			};
		}
		TextEdit::SetAreaSize { width, height } => {
			if !width.is_finite() || !height.is_finite() {
				return;
			}
			let [width, height] = clamp_area_size(width, height);
			// ポイントテキストからの切り替えでは既存の設定を引き継ぐ
			let overflow = match document.paragraph.box_mode {
				BoxMode::Area { overflow, .. } => overflow,
				BoxMode::Point => OverflowMode::Visible,
			};
			document.paragraph.box_mode = BoxMode::Area {
				width,
				height,
				overflow,
			};
		}
		TextEdit::SetOverflowMode(overflow) => {
			if let BoxMode::Area { width, height, .. } = document.paragraph.box_mode {
				document.paragraph.box_mode = BoxMode::Area {
					width,
					height,
					overflow,
				};
			}
		}
		TextEdit::SetBlockAlign(align) => document.paragraph.block_alignment = align,
		TextEdit::SetLineBreakMode(mode) => document.paragraph.line_break = mode,
		TextEdit::SetParagraphSpacing(spacing) => {
			if spacing.is_finite() {
				document.paragraph.paragraph_spacing = spacing;
			}
		}
		TextEdit::SetAutoTateChuYokoDigits(digits) => {
			document.paragraph.auto_tate_chu_yoko_digits = digits.min(MAX_AUTO_TCY_DIGITS);
		}
		TextEdit::SetFillKind(kind) => {
			document.appearance.fill = fill_of_kind(&document.appearance.fill, kind);
		}
		TextEdit::SetGradientAngle(angle) => {
			if angle.is_finite()
				&& let FillStyle::LinearGradient { angle_deg, .. } = &mut document.appearance.fill
			{
				*angle_deg = angle;
			}
		}
		TextEdit::SetGradientCenter { x, y } => {
			if x.is_finite()
				&& y.is_finite()
				&& let FillStyle::RadialGradient { center, .. } = &mut document.appearance.fill
			{
				*center = [x, y];
			}
		}
		TextEdit::SetGradientRadius(radius) => {
			if radius.is_finite()
				&& let FillStyle::RadialGradient { radius: slot, .. } = &mut document.appearance.fill
			{
				*slot = radius.max(MIN_GRADIENT_RADIUS);
			}
		}
		TextEdit::SetGradientScope(scope) => {
			if let Some(slot) = gradient_scope_mut(&mut document.appearance.fill) {
				*slot = scope;
			}
		}
		TextEdit::SetGradientStopColor { index, color } => {
			if let Some(stop) = gradient_stops_mut(&mut document.appearance.fill).and_then(|stops| stops.get_mut(index))
			{
				stop.color = clamp_color(color);
			}
		}
		TextEdit::SetGradientStopOffset { index, offset } => {
			if offset.is_finite()
				&& let Some(stop) =
					gradient_stops_mut(&mut document.appearance.fill).and_then(|stops| stops.get_mut(index))
			{
				stop.offset = offset.clamp(0.0, 1.0);
			}
		}
		TextEdit::AddGradientStop => {
			if let Some(stops) = gradient_stops_mut(&mut document.appearance.fill) {
				insert_gradient_stop(stops);
			}
		}
		TextEdit::RemoveGradientStop(index) => {
			if let Some(stops) = gradient_stops_mut(&mut document.appearance.fill)
				&& stops.len() > MIN_GRADIENT_STOPS
			{
				stops.remove(index.min(stops.len() - 1));
			}
		}
		TextEdit::AddStroke => {
			document.appearance.add_stroke(TextStroke::default());
		}
		TextEdit::RemoveStroke(id) => document.appearance.strokes.retain(|stroke| stroke.id != id),
		TextEdit::MoveStroke { id, up } => move_stroke(&mut document.appearance.strokes, id, up),
		TextEdit::ToggleStrokeEnabled(id) => {
			if let Some(stroke) = document.appearance.stroke_mut(id) {
				stroke.enabled = !stroke.enabled;
			}
		}
		TextEdit::SetStrokeWidth { id, width } => {
			if width.is_finite()
				&& let Some(stroke) = document.appearance.stroke_mut(id)
			{
				stroke.width = width.max(0.0);
			}
		}
		TextEdit::SetStrokeColor { id, color } => {
			if let Some(stroke) = document.appearance.stroke_mut(id) {
				stroke.color = clamp_color(color);
			}
		}
		TextEdit::SetStrokePosition { id, position } => {
			if let Some(stroke) = document.appearance.stroke_mut(id) {
				stroke.position = position;
			}
		}
		TextEdit::SetStrokeJoin { id, join } => {
			if let Some(stroke) = document.appearance.stroke_mut(id) {
				stroke.join = join;
			}
		}
		TextEdit::SetStrokeMiterLimit { id, limit } => {
			if limit.is_finite()
				&& let Some(stroke) = document.appearance.stroke_mut(id)
			{
				stroke.miter_limit = limit.clamp(MIN_MITER_LIMIT, MAX_MITER_LIMIT);
			}
		}
		TextEdit::SetStrokeOffset { id, x, y } => {
			if x.is_finite()
				&& y.is_finite()
				&& let Some(stroke) = document.appearance.stroke_mut(id)
			{
				stroke.offset = [x, y];
			}
		}
		TextEdit::SetPaintOrder(order) => document.appearance.paint_order = order,
		TextEdit::ToggleBackground => {
			let background = &mut document.appearance.background;
			background.enabled = !background.enabled;
		}
		TextEdit::SetBackgroundScope(scope) => document.appearance.background.scope = scope,
		TextEdit::SetBackgroundColor(color) => {
			document.appearance.background.color = clamp_color(color);
		}
		TextEdit::SetBackgroundPadding { index, value } => {
			if value.is_finite() && index < BACKGROUND_PADDING_SIDES {
				document.appearance.background.padding[index] = value.max(0.0);
			}
		}
		TextEdit::SetBackgroundCornerRadius(radius) => {
			if radius.is_finite() {
				document.appearance.background.corner_radius = radius.max(0.0);
			}
		}
		TextEdit::SetBackgroundBorderWidth(width) => {
			if width.is_finite() {
				document.appearance.background.border_width = width.max(0.0);
			}
		}
		TextEdit::SetBackgroundBorderColor(color) => {
			document.appearance.background.border_color = clamp_color(color);
		}
		// パネル内 UI の状態（InspectorUi が処理済み）
		TextEdit::EditorAction(_) | TextEdit::SetFontSearch(_) => {}
		// 文字単位の編集は上で処理済み
		_ => {}
	}
}

/// Edits that change a [`CharacterStyle`] (and so can target a selected range).
fn is_character_edit(edit: &TextEdit) -> bool {
	matches!(
		edit,
		TextEdit::SetFontFamily(_)
			| TextEdit::SetFontWeight(_)
			| TextEdit::ToggleItalic
			| TextEdit::SetFontSize(_)
			| TextEdit::SetTracking(_)
			| TextEdit::SetHorizontalScale(_)
			| TextEdit::SetVerticalScale(_)
			| TextEdit::SetBaselineShift(_)
			| TextEdit::SetFauxBold(_)
			| TextEdit::SetFauxItalic(_)
			| TextEdit::SetTextTransform(_)
			| TextEdit::SetTextOrientation(_)
			| TextEdit::ToggleTateChuYoko
			| TextEdit::ToggleFeature(_)
			| TextEdit::SetVariationAxis { .. }
			| TextEdit::ResetVariationAxes
			| TextEdit::ToggleUnderline
			| TextEdit::ToggleStrikethrough
			| TextEdit::SetDecorationThickness(_)
	)
}

/// Effective (static) style of the character starting at `byte_offset`.
fn static_style_at(document: &TextDocument, byte_offset: usize) -> CharacterStyle {
	style_at(
		&document.default_style,
		&flatten_spans(&document.text, &document.spans),
		byte_offset,
	)
}

/// Applies a character-level edit to `range` as a style span.
///
/// The edit runs on the effective style of the first selected character (so toggles flip
/// what the selection starts with); the fields it changed, plus the fields it sets outright,
/// become the patch for the whole range. A value equal to the first character's still reaches
/// the rest of a mixed selection that way.
fn edit_selection_style(document: &mut TextDocument, range: Range<usize>, edit: TextEdit, catalog: &FontCatalog) {
	let base = static_style_at(document, range.start);
	let mut target = base.clone();
	let forced = edit.clone();
	edit_character_style(&mut target, edit, catalog);
	let mut patch = CharacterStylePatch::diff(&base, &target);
	match forced {
		TextEdit::SetFontFamily(_) => {
			patch.font_family = Some(target.font.family.clone());
			patch.font_weight = Some(target.font.weight);
			patch.italic = Some(target.font.italic);
			patch.variations = Some(target.font.variations.clone());
		}
		TextEdit::SetFontWeight(_) | TextEdit::SetVariationAxis { .. } | TextEdit::ResetVariationAxes => {
			patch.font_weight = Some(target.font.weight);
			patch.variations = Some(target.font.variations.clone());
		}
		TextEdit::SetFontSize(_) => patch.font_size = Some(target.font_size),
		TextEdit::SetTracking(_) => patch.tracking = Some(target.tracking),
		TextEdit::SetHorizontalScale(_) => patch.horizontal_scale = Some(target.horizontal_scale),
		TextEdit::SetVerticalScale(_) => patch.vertical_scale = Some(target.vertical_scale),
		TextEdit::SetBaselineShift(_) => patch.baseline_shift = Some(target.baseline_shift),
		TextEdit::SetFauxBold(_) => patch.faux_bold = Some(target.faux_bold),
		TextEdit::SetFauxItalic(_) => patch.faux_italic = Some(target.faux_italic),
		TextEdit::SetTextTransform(_) => patch.text_transform = Some(target.text_transform),
		TextEdit::SetTextOrientation(_) => patch.text_orientation = Some(target.text_orientation),
		TextEdit::SetDecorationThickness(_) => patch.decoration_thickness = Some(target.decoration.thickness),
		// Toggles always differ from the first character's value.
		_ => {}
	}
	document.apply_style_patch(range, patch);
}

/// Solid fill color edit (`SetFillChannel` / `SetFillRgb` / `HexSubmitted`) applied to `range`
/// as a fill color override, starting from the color the first selected character shows.
fn edit_selection_fill(document: &mut TextDocument, range: Range<usize>, msg: &InspectorMessage, hex: Option<&str>) {
	let mut color = static_style_at(document, range.start)
		.fill_color
		.unwrap_or_else(|| document.appearance.fill.sample(0.0));
	match msg {
		InspectorMessage::SetFillChannel { index, value } => {
			let Some(slot) = color.get_mut(*index) else {
				return;
			};
			*slot = value.clamp(0.0, 1.0);
		}
		InspectorMessage::SetFillRgb(rgb) => color[..3].copy_from_slice(rgb),
		InspectorMessage::HexSubmitted => {
			let Some(rgb) = hex.and_then(parse_hex_color) else {
				return;
			};
			color[..3].copy_from_slice(&rgb);
		}
		_ => return,
	}
	document.apply_style_patch(
		range,
		CharacterStylePatch {
			fill_color: Some(clamp_color(color)),
			..CharacterStylePatch::default()
		},
	);
}

/// Applies a character-level Text edit to `style` (the default style or a span's effective
/// style). Other edits are ignored.
fn edit_character_style(style: &mut CharacterStyle, edit: TextEdit, catalog: &FontCatalog) {
	match edit {
		TextEdit::SetFontFamily(family) => {
			let family = catalog.canonical_family_name(&family).unwrap_or(family);
			let font = &mut style.font;
			font.family = family;
			// カタログから選んだファミリーを優先する
			font.custom_path = None;
			let axes = catalog.variable_axes(font);
			let has_weight_axis = axes.iter().any(|axis| axis.tag == FontTag::WEIGHT);
			if !has_weight_axis
				&& let Some((weight, italic)) =
					closest_variant(&catalog.variants_for_family(&font.family), font.weight, font.italic)
			{
				font.weight = weight;
				font.italic = italic;
			}
			// 新しいフォントにある軸だけ残し、範囲に収める
			font.variations
				.retain_mut(|variation| match axes.iter().find(|axis| axis.tag == variation.tag) {
					Some(axis) => {
						variation.value = clamp_to_axis(variation.value, axis);
						true
					}
					None => false,
				});
		}
		TextEdit::SetFontWeight(weight) => {
			style.font.weight = weight.clamp(MIN_FONT_WEIGHT, MAX_FONT_WEIGHT);
			// 明示的な wght 座標を外し、ウェイトから軸を決めさせる
			style
				.font
				.variations
				.retain(|variation| variation.tag != FontTag::WEIGHT);
		}
		TextEdit::ToggleItalic => style.font.italic = !style.font.italic,
		TextEdit::SetFontSize(size) => {
			if size.is_finite() {
				style.font_size = size.max(MIN_FONT_SIZE);
			}
		}
		TextEdit::SetTracking(tracking) => {
			if tracking.is_finite() {
				style.tracking = tracking;
			}
		}
		TextEdit::SetHorizontalScale(scale) => {
			if scale.is_finite() {
				style.horizontal_scale = scale.clamp(MIN_GLYPH_SCALE, MAX_GLYPH_SCALE);
			}
		}
		TextEdit::SetVerticalScale(scale) => {
			if scale.is_finite() {
				style.vertical_scale = scale.clamp(MIN_GLYPH_SCALE, MAX_GLYPH_SCALE);
			}
		}
		TextEdit::SetBaselineShift(shift) => {
			if shift.is_finite() {
				style.baseline_shift = shift;
			}
		}
		TextEdit::SetFauxBold(px) => {
			if px.is_finite() {
				style.faux_bold = px.clamp(0.0, MAX_FAUX_BOLD);
			}
		}
		TextEdit::SetFauxItalic(degrees) => {
			if degrees.is_finite() {
				style.faux_italic = degrees.clamp(-MAX_FAUX_ITALIC, MAX_FAUX_ITALIC);
			}
		}
		TextEdit::SetTextTransform(transform) => style.text_transform = transform,
		TextEdit::SetTextOrientation(orientation) => style.text_orientation = orientation,
		TextEdit::ToggleTateChuYoko => style.tate_chu_yoko = !style.tate_chu_yoko,
		TextEdit::ToggleFeature(kind) => kind.toggle(&mut style.features),
		TextEdit::SetVariationAxis { tag, value } => {
			if !value.is_finite() {
				return;
			}
			let value = catalog
				.variable_axes(&style.font)
				.iter()
				.find(|axis| axis.tag == tag)
				.map_or(value, |axis| clamp_to_axis(value, axis));
			style.font.set_variation(tag, value);
			if tag == FontTag::WEIGHT {
				// ウェイト表示も軸に追従させる
				style.font.weight = (value.round() as u16).clamp(MIN_FONT_WEIGHT, MAX_FONT_WEIGHT);
			}
		}
		TextEdit::ResetVariationAxes => style.font.variations.clear(),
		TextEdit::ToggleUnderline => style.decoration.underline = !style.decoration.underline,
		TextEdit::ToggleStrikethrough => style.decoration.strikethrough = !style.decoration.strikethrough,
		TextEdit::SetDecorationThickness(thickness) if thickness.is_finite() => {
			style.decoration.thickness = thickness.max(0.0);
		}
		_ => {}
	}
}

fn clamp_to_axis(value: f32, axis: &VariableAxisInfo) -> f32 {
	value.clamp(axis.min_value, axis.max_value)
}

/// Color with every channel clamped into `0..=1` (non-finite channels become `0`).
fn clamp_color(color: [f32; 4]) -> [f32; 4] {
	color.map(|channel| {
		if channel.is_finite() {
			channel.clamp(0.0, 1.0)
		} else {
			0.0
		}
	})
}

/// `fill` converted to `kind`.
///
/// A solid fill becomes a start → end ramp of its own color to opaque black, so switching back
/// to solid keeps that color (`sample(0.0)`); linear ↔ radial keeps the stops and the scope.
fn fill_of_kind(fill: &FillStyle, kind: FillKind) -> FillStyle {
	let solid = || FillStyle::Solid(fill.sample(0.0));
	let stops = || match fill {
		FillStyle::Solid(color) => vec![GradientStop::new(0.0, *color), GradientStop::new(1.0, BLACK)],
		FillStyle::LinearGradient { stops, .. } | FillStyle::RadialGradient { stops, .. } => stops.clone(),
	};
	let scope = || match fill {
		FillStyle::Solid(_) => GradientScope::Block,
		FillStyle::LinearGradient { scope, .. } | FillStyle::RadialGradient { scope, .. } => *scope,
	};
	match kind {
		FillKind::Solid => solid(),
		FillKind::Linear => FillStyle::LinearGradient {
			angle_deg: match fill {
				FillStyle::LinearGradient { angle_deg, .. } => *angle_deg,
				_ => 0.0,
			},
			stops: stops(),
			scope: scope(),
		},
		FillKind::Radial => FillStyle::RadialGradient {
			center: match fill {
				FillStyle::RadialGradient { center, .. } => *center,
				_ => DEFAULT_GRADIENT_CENTER,
			},
			radius: match fill {
				FillStyle::RadialGradient { radius, .. } => *radius,
				_ => DEFAULT_GRADIENT_RADIUS,
			},
			stops: stops(),
			scope: scope(),
		},
	}
}

/// Stops of `fill` when it is a gradient.
fn gradient_stops_mut(fill: &mut FillStyle) -> Option<&mut Vec<GradientStop>> {
	match fill {
		FillStyle::Solid(_) => None,
		FillStyle::LinearGradient { stops, .. } | FillStyle::RadialGradient { stops, .. } => Some(stops),
	}
}

/// Scope of `fill` when it is a gradient.
fn gradient_scope_mut(fill: &mut FillStyle) -> Option<&mut GradientScope> {
	match fill {
		FillStyle::Solid(_) => None,
		FillStyle::LinearGradient { scope, .. } | FillStyle::RadialGradient { scope, .. } => Some(scope),
	}
}

/// Inserts a stop in the middle of the widest gap, colored like the gradient at that point.
fn insert_gradient_stop(stops: &mut Vec<GradientStop>) {
	stops.sort_by(|left, right| left.offset.total_cmp(&right.offset));
	let widest = stops
		.windows(2)
		.enumerate()
		.map(|(index, pair)| (index + 1, pair[1].offset - pair[0].offset, pair[0].offset))
		.max_by(|left, right| left.1.total_cmp(&right.1));
	let (index, offset) = match widest {
		Some((index, gap, left)) => (index, left + gap / 2.0),
		None => (stops.len(), 0.5),
	};
	let color = sample_stops(stops, offset);
	stops.insert(index, GradientStop::new(offset, color));
}

/// Moves stroke `id` one step towards the front (`up`) or the back of the stack.
fn move_stroke(strokes: &mut [TextStroke], id: u32, up: bool) {
	let Some(index) = strokes.iter().position(|stroke| stroke.id == id) else {
		return;
	};
	let target = if up { index.checked_sub(1) } else { Some(index + 1) };
	if let Some(target) = target.filter(|target| *target < strokes.len()) {
		strokes.swap(index, target);
	}
}

/// Area box sides clamped into the usable range.
fn clamp_area_size(width: f32, height: f32) -> [f32; 2] {
	let clean = |value: f32| {
		if value.is_finite() {
			value.clamp(MIN_AREA_SIZE, MAX_AREA_SIZE)
		} else {
			MIN_AREA_SIZE
		}
	};
	[clean(width), clean(height)]
}

/// Applies an effect edit (enable / reset / value / keys / ordering).
fn edit_effect(
	layer: &mut Instance,
	id: u32,
	edit: EffectEdit,
	time: f32,
	fps: f32,
) -> (Option<(Icon, String)>, Option<f32>) {
	let Some(name) = layer.effect(id).map(LayerEffect::name) else {
		return (None, None);
	};
	match edit {
		EffectEdit::Remove => {
			layer.remove_effect(id);
			return (Some((Icon::Trash, format!("Removed {name}"))), None);
		}
		EffectEdit::Move { up } => {
			layer.move_effect(id, up);
			return (None, None);
		}
		_ => {}
	}
	let Some(effect) = layer.effect_mut(id) else {
		return (None, None);
	};
	match edit {
		EffectEdit::ToggleEnabled => {
			effect.enabled = !effect.enabled;
			(None, None)
		}
		EffectEdit::Reset => {
			effect.reset();
			(Some((Icon::Reset, format!("{name} reset"))), None)
		}
		EffectEdit::SetValue { slot, value } => {
			effect.set_value_at(slot, time, value);
			(None, None)
		}
		EffectEdit::ToggleKey { param } => {
			let label = effect.kind.params().get(param).map_or("", |param| param.name);
			let timecode = nade_core::timecode::format(time, fps);
			let toast = if effect.toggle_key_at(param, time) {
				(Icon::KeyframeFilled, format!("Keyed {label} at {timecode}"))
			} else {
				(Icon::Keyframe, format!("Removed {label} key at {timecode}"))
			};
			(Some(toast), None)
		}
		EffectEdit::JumpToKey { param, forward } => (None, effect.adjacent_key_time(param, time, forward)),
		EffectEdit::ToggleExpanded | EffectEdit::Remove | EffectEdit::Move { .. } => (None, None),
	}
}

/// Parses `#RGB` / `#RRGGBB` (with or without `#`) into linear RGB.
fn parse_hex_color(input: &str) -> Option<[f32; 3]> {
	let hex = input.trim().trim_start_matches('#');
	let expanded: String = match hex.len() {
		3 => hex.chars().flat_map(|c| [c, c]).collect(),
		6 => hex.to_string(),
		_ => return None,
	};
	let channel = |index: usize| u8::from_str_radix(&expanded[index..index + 2], 16).ok();
	Some([
		channel(0)? as f32 / 255.0,
		channel(2)? as f32 / 255.0,
		channel(4)? as f32 / 255.0,
	])
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::OpenTypeFeatureKind;
	use nade_core::{InstanceId, NodeId};
	use nade_typography::{
		BackgroundScope, BlockAlign, BoxMode, LineBreakMode, OverflowMode, PaintOrder, StrokeJoin, StrokePosition,
		TextAlign, TextOrientation, TextTransform, WritingMode,
	};

	fn layer() -> Instance {
		Instance::new(InstanceId::new(0), NodeId::new(0), "Layer", 0.0, 5.0)
	}

	fn ctx() -> EditContext {
		EditContext {
			time: 1.0,
			fps: 30.0,
			scale_linked: true,
			hex_draft: None,
			frame: [1920.0, 1080.0],
			text_selection: None,
		}
	}

	/// Channel edits land at the context time.
	#[test]
	fn set_channel_applies_the_value() {
		let mut obj = layer();

		let outcome = apply_layer_edit(
			&mut obj,
			InspectorMessage::SetChannel {
				property: TransformProperty::PositionX,
				value: 12.0,
			},
			&ctx(),
		);

		assert_eq!(obj.property_at(TransformProperty::PositionX, 1.0), 12.0);
		assert_eq!(outcome.toast, None);
	}

	/// Scale-linked edits apply the change ratio to the partner axis too.
	#[test]
	fn set_channel_keeps_aspect_ratio_when_linked() {
		let mut obj = layer();

		apply_layer_edit(
			&mut obj,
			InspectorMessage::SetChannel {
				property: TransformProperty::ScaleX,
				value: 2.0,
			},
			&ctx(),
		);

		assert_eq!(obj.property_at(TransformProperty::ScaleX, 1.0), 2.0);
		assert_eq!(obj.property_at(TransformProperty::ScaleY, 1.0), 2.0);
	}

	/// Unlinked scale edits touch one axis only.
	#[test]
	fn set_channel_leaves_the_partner_alone_when_unlinked() {
		let mut obj = layer();
		let ctx = EditContext {
			scale_linked: false,
			..ctx()
		};

		apply_layer_edit(
			&mut obj,
			InspectorMessage::SetChannel {
				property: TransformProperty::ScaleX,
				value: 4.0,
			},
			&ctx,
		);

		assert_eq!(obj.property_at(TransformProperty::ScaleX, 1.0), 4.0);
		assert_eq!(obj.property_at(TransformProperty::ScaleY, 1.0), 1.0);
	}

	/// Resetting restores every channel to its group default.
	#[test]
	fn reset_transform_restores_the_defaults() {
		let mut obj = layer();
		apply_layer_edit(
			&mut obj,
			InspectorMessage::SetChannel {
				property: TransformProperty::PositionX,
				value: 99.0,
			},
			&ctx(),
		);

		let outcome = apply_layer_edit(&mut obj, InspectorMessage::ResetTransform, &ctx());

		assert_eq!(
			obj.property_at(TransformProperty::PositionX, 1.0),
			PropertyGroup::default_value(TransformProperty::PositionX)
		);
		assert!(outcome.toast.is_some());
	}

	/// The stopwatch keys every channel of the group at once.
	#[test]
	fn toggle_keyframe_keys_the_whole_group() {
		let mut obj = layer();

		let outcome = apply_layer_edit(
			&mut obj,
			InspectorMessage::ToggleKeyframe(PropertyGroup::Position),
			&ctx(),
		);

		for property in PropertyGroup::Position.channels() {
			assert!(obj.animation.curve(*property).key_at(1.0).is_some());
		}
		assert!(outcome.toast.is_some());
	}

	/// Renames land on the instance and are reported for the timeline.
	#[test]
	fn rename_reports_the_new_name() {
		let mut obj = layer();

		let outcome = apply_layer_edit(&mut obj, InspectorMessage::Rename("Renamed".to_string()), &ctx());

		assert_eq!(obj.name, "Renamed");
		assert_eq!(outcome.renamed.as_deref(), Some("Renamed"));
	}

	/// A submitted draft writes the parsed color into the text content.
	#[test]
	fn hex_submitted_consumes_the_draft() {
		let mut obj = layer();
		obj.set_content(InstanceContent::text_default());
		let ctx = EditContext {
			hex_draft: Some("#FF0000".to_string()),
			..ctx()
		};

		apply_layer_edit(&mut obj, InspectorMessage::HexSubmitted, &ctx);

		let fill_color = obj
			.content()
			.as_text_document()
			.and_then(|document| document.appearance.fill.solid_color())
			.expect("solid text fill");
		assert_eq!(&fill_color[..3], &[1.0, 0.0, 0.0]);
	}

	/// Fit scales a solid so it covers the composition frame.
	#[test]
	fn fit_to_composition_fits_solids() {
		let mut obj = layer();
		obj.set_content(InstanceContent::Solid {
			width: 100.0,
			height: 50.0,
			color: [1.0; 4],
		});

		let outcome = apply_layer_edit(&mut obj, InspectorMessage::FitToComposition, &ctx());

		// 1920 / 100 = 19.2 is smaller than 1080 / 50 = 21.6.
		assert_eq!(obj.property_at(TransformProperty::ScaleX, 1.0), 19.2);
		assert_eq!(obj.property_at(TransformProperty::ScaleY, 1.0), 19.2);
		assert!(outcome.toast.is_some());
	}

	fn text_layer() -> Instance {
		let mut obj = layer();
		obj.set_content(InstanceContent::text_default());
		obj
	}

	fn document(obj: &Instance) -> &TextDocument {
		obj.content().as_text_document().expect("text layer")
	}

	fn edit(obj: &mut Instance, edit: TextEdit) {
		apply_layer_edit(obj, InspectorMessage::Text(edit), &ctx());
	}

	/// Content, metrics and paragraph edits land on the document.
	#[test]
	fn text_edits_update_the_document() {
		let mut obj = text_layer();

		edit(&mut obj, TextEdit::SetText("Line 1\nLine 2".to_string()));
		edit(&mut obj, TextEdit::SetFontSize(72.0));
		edit(&mut obj, TextEdit::SetTracking(-25.0));
		edit(&mut obj, TextEdit::SetWritingMode(WritingMode::VerticalRl));
		edit(&mut obj, TextEdit::SetTextAlign(TextAlign::Justify));
		edit(&mut obj, TextEdit::SetLineHeightMode(LineHeightMode::Fixed(64.0)));
		edit(&mut obj, TextEdit::ToggleItalic);

		let document = document(&obj);
		assert_eq!(document.text, "Line 1\nLine 2");
		assert_eq!(document.default_style.font_size, 72.0);
		assert_eq!(document.default_style.tracking, -25.0);
		assert_eq!(document.paragraph.writing_mode, WritingMode::VerticalRl);
		assert_eq!(document.paragraph.alignment, TextAlign::Justify);
		assert_eq!(document.paragraph.line_height, LineHeightMode::Fixed(64.0));
		assert!(document.default_style.font.italic);
	}

	/// Numeric input is clamped into the usable range.
	#[test]
	fn text_metrics_are_clamped() {
		let mut obj = text_layer();

		edit(&mut obj, TextEdit::SetFontSize(-5.0));
		edit(&mut obj, TextEdit::SetFontWeight(1200));
		edit(&mut obj, TextEdit::SetLineHeightMode(LineHeightMode::Auto(0.0)));
		assert_eq!(document(&obj).default_style.font_size, 1.0);
		assert_eq!(document(&obj).default_style.font.weight, 900);
		assert_eq!(document(&obj).paragraph.line_height, LineHeightMode::Auto(0.1));

		edit(&mut obj, TextEdit::SetFontWeight(10));
		edit(&mut obj, TextEdit::SetLineHeightMode(LineHeightMode::Fixed(0.2)));
		edit(&mut obj, TextEdit::SetFontSize(f32::NAN));
		assert_eq!(document(&obj).default_style.font.weight, 100);
		assert_eq!(document(&obj).paragraph.line_height, LineHeightMode::Fixed(1.0));
		assert_eq!(document(&obj).default_style.font_size, 1.0);
	}

	/// Feature chips flip exactly one OpenType flag.
	#[test]
	fn feature_toggles_flip_one_flag() {
		let mut obj = text_layer();
		let before = document(&obj).default_style.features;

		edit(&mut obj, TextEdit::ToggleFeature(OpenTypeFeatureKind::TabularFigures));
		edit(&mut obj, TextEdit::ToggleFeature(OpenTypeFeatureKind::Kerning));

		let features = document(&obj).default_style.features;
		assert_eq!(features.tabular_figures, !before.tabular_figures);
		assert_eq!(features.kerning, !before.kerning);
		assert_eq!(features.ligatures, before.ligatures);
	}

	/// Axis coordinates are stored per tag and cleared by reset; `wght` drives the weight.
	#[test]
	fn variation_axes_update_and_reset() {
		let mut obj = text_layer();
		let width = FontTag::WIDTH;

		edit(
			&mut obj,
			TextEdit::SetVariationAxis {
				tag: width,
				value: 80.0,
			},
		);
		edit(
			&mut obj,
			TextEdit::SetVariationAxis {
				tag: width,
				value: 90.0,
			},
		);
		edit(
			&mut obj,
			TextEdit::SetVariationAxis {
				tag: FontTag::WEIGHT,
				value: 612.4,
			},
		);
		let font = &document(&obj).default_style.font;
		assert_eq!(font.variations.len(), 2);
		assert_eq!(font.weight, 612);
		// The bundled default font has no axes, so values are kept as given.
		assert_eq!(font.variation(width), Some(90.0));

		edit(&mut obj, TextEdit::SetFontWeight(700));
		assert_eq!(document(&obj).default_style.font.variation(FontTag::WEIGHT), None);

		edit(&mut obj, TextEdit::ResetVariationAxes);
		assert!(document(&obj).default_style.font.variations.is_empty());
	}

	/// Picking a catalog family drops the custom file and snaps to an existing face.
	#[test]
	fn set_font_family_clears_custom_path_and_snaps_the_face() {
		let catalog = FontCatalog::with_bundled_only();
		let mut document = TextDocument::default();
		document.default_style.font.custom_path = Some("/missing/Fancy.ttf".into());
		document.default_style.font.weight = 650;
		document.default_style.font.italic = true;
		document.default_style.font.set_variation(FontTag::WIDTH, 75.0);

		edit_text(
			&mut document,
			TextEdit::SetFontFamily("inter".to_string()),
			&catalog,
			None,
		);

		let font = &document.default_style.font;
		assert_eq!(font.family, "Inter");
		assert_eq!(font.custom_path, None);
		let variants = catalog.variants_for_family("Inter");
		assert!(
			variants
				.iter()
				.any(|variant| variant.weight == font.weight && variant.italic == font.italic)
		);
		// Static Inter has no width axis.
		assert!(font.variations.is_empty());
		assert!(!catalog.resolve_font(font).is_missing);
	}

	/// Hex colors parse from #RGB and #RRGGBB forms.
	#[test]
	fn parses_hex_colors() {
		assert_eq!(parse_hex_color("#FF0000"), Some([1.0, 0.0, 0.0]));
		assert_eq!(parse_hex_color("0f0"), Some([0.0, 1.0, 0.0]));
		assert_eq!(parse_hex_color("#12345"), None);
		assert_eq!(parse_hex_color("#GG0000"), None);
	}

	/// Box mode switches between point and area text; area sides are clamped.
	#[test]
	fn box_mode_and_area_size() {
		let mut obj = text_layer();
		assert_eq!(document(&obj).paragraph.box_mode, BoxMode::Point);

		edit(
			&mut obj,
			TextEdit::SetAreaSize {
				width: 320.0,
				height: 180.0,
			},
		);
		assert_eq!(
			document(&obj).paragraph.box_mode,
			BoxMode::Area {
				width: 320.0,
				height: 180.0,
				overflow: OverflowMode::Visible,
			}
		);

		// Negative and huge sides are clamped, non-finite input is ignored.
		edit(
			&mut obj,
			TextEdit::SetAreaSize {
				width: -5.0,
				height: 1e9,
			},
		);
		assert_eq!(
			document(&obj).paragraph.box_mode,
			BoxMode::Area {
				width: 1.0,
				height: 100_000.0,
				overflow: OverflowMode::Visible,
			}
		);
		edit(
			&mut obj,
			TextEdit::SetAreaSize {
				width: f32::NAN,
				height: 100.0,
			},
		);
		assert_eq!(
			document(&obj).paragraph.box_mode,
			BoxMode::Area {
				width: 1.0,
				height: 100_000.0,
				overflow: OverflowMode::Visible,
			}
		);

		edit(
			&mut obj,
			TextEdit::SetBoxMode(BoxMode::Area {
				width: 0.0,
				height: 240.0,
				overflow: OverflowMode::Clip,
			}),
		);
		assert_eq!(
			document(&obj).paragraph.box_mode,
			BoxMode::Area {
				width: 1.0,
				height: 240.0,
				overflow: OverflowMode::Clip,
			}
		);

		edit(&mut obj, TextEdit::SetBoxMode(BoxMode::Point));
		assert_eq!(document(&obj).paragraph.box_mode, BoxMode::Point);
	}

	/// Overflow only means something for an area box.
	#[test]
	fn overflow_applies_to_area_boxes() {
		let mut obj = text_layer();

		edit(&mut obj, TextEdit::SetOverflowMode(OverflowMode::ShrinkToFit));
		assert_eq!(document(&obj).paragraph.box_mode, BoxMode::Point);

		edit(
			&mut obj,
			TextEdit::SetAreaSize {
				width: 200.0,
				height: 100.0,
			},
		);
		edit(&mut obj, TextEdit::SetOverflowMode(OverflowMode::Clip));
		assert_eq!(
			document(&obj).paragraph.box_mode,
			BoxMode::Area {
				width: 200.0,
				height: 100.0,
				overflow: OverflowMode::Clip,
			}
		);
	}

	/// Anchor, wrap mode and paragraph gap land on the paragraph settings.
	#[test]
	fn paragraph_layout_edits_apply() {
		let mut obj = text_layer();

		edit(&mut obj, TextEdit::SetBlockAlign(BlockAlign::FirstBaseline));
		edit(&mut obj, TextEdit::SetLineBreakMode(LineBreakMode::Anywhere));
		edit(&mut obj, TextEdit::SetParagraphSpacing(12.5));
		edit(&mut obj, TextEdit::SetParagraphSpacing(f32::INFINITY));

		let paragraph = &document(&obj).paragraph;
		assert_eq!(paragraph.block_alignment, BlockAlign::FirstBaseline);
		assert_eq!(paragraph.line_break, LineBreakMode::Anywhere);
		assert_eq!(paragraph.paragraph_spacing, 12.5);
	}

	/// Glyph scales clamp to 10…1000 % and the baseline shift is kept in px.
	#[test]
	fn glyph_scales_and_baseline_shift() {
		let mut obj = text_layer();

		edit(&mut obj, TextEdit::SetHorizontalScale(2.5));
		edit(&mut obj, TextEdit::SetVerticalScale(100.0));
		assert_eq!(document(&obj).default_style.horizontal_scale, 2.5);
		assert_eq!(document(&obj).default_style.vertical_scale, 10.0);

		edit(&mut obj, TextEdit::SetHorizontalScale(0.0));
		edit(&mut obj, TextEdit::SetVerticalScale(f32::NAN));
		assert_eq!(document(&obj).default_style.horizontal_scale, 0.1);
		assert_eq!(document(&obj).default_style.vertical_scale, 10.0);

		edit(&mut obj, TextEdit::SetBaselineShift(-8.0));
		edit(&mut obj, TextEdit::SetBaselineShift(f32::NAN));
		assert_eq!(document(&obj).default_style.baseline_shift, -8.0);
	}

	/// Synthetic bold / slant clamp to their usable ranges.
	#[test]
	fn faux_styles_are_clamped() {
		let mut obj = text_layer();

		edit(&mut obj, TextEdit::SetFauxBold(50.0));
		edit(&mut obj, TextEdit::SetFauxItalic(-90.0));
		assert_eq!(document(&obj).default_style.faux_bold, 20.0);
		assert_eq!(document(&obj).default_style.faux_italic, -45.0);

		edit(&mut obj, TextEdit::SetFauxBold(-1.0));
		edit(&mut obj, TextEdit::SetFauxItalic(90.0));
		assert_eq!(document(&obj).default_style.faux_bold, 0.0);
		assert_eq!(document(&obj).default_style.faux_italic, 45.0);
	}

	/// Case conversion lands on the default style.
	#[test]
	fn text_transform_applies() {
		let mut obj = text_layer();

		edit(&mut obj, TextEdit::SetTextTransform(TextTransform::SmallCaps));
		assert_eq!(document(&obj).default_style.text_transform, TextTransform::SmallCaps);

		edit(&mut obj, TextEdit::SetTextTransform(TextTransform::Uppercase));
		assert_eq!(document(&obj).default_style.text_transform, TextTransform::Uppercase);
	}

	/// Vertical typography: glyph orientation, automatic TCY runs and the manual TCY switch.
	#[test]
	fn vertical_typography_edits() {
		let mut obj = text_layer();

		edit(&mut obj, TextEdit::SetTextOrientation(TextOrientation::Upright));
		edit(&mut obj, TextEdit::SetAutoTateChuYokoDigits(9));
		edit(&mut obj, TextEdit::ToggleTateChuYoko);

		assert_eq!(document(&obj).default_style.text_orientation, TextOrientation::Upright);
		assert_eq!(document(&obj).paragraph.auto_tate_chu_yoko_digits, 4);
		assert!(document(&obj).default_style.tate_chu_yoko);

		edit(&mut obj, TextEdit::SetTextOrientation(TextOrientation::Sideways));
		edit(&mut obj, TextEdit::SetAutoTateChuYokoDigits(2));
		edit(&mut obj, TextEdit::ToggleTateChuYoko);

		assert_eq!(document(&obj).default_style.text_orientation, TextOrientation::Sideways);
		assert_eq!(document(&obj).paragraph.auto_tate_chu_yoko_digits, 2);
		assert!(!document(&obj).default_style.tate_chu_yoko);
	}

	/// Fill of the text layer.
	fn fill(obj: &Instance) -> &FillStyle {
		&document(obj).appearance.fill
	}

	fn solid_color(obj: &Instance) -> [f32; 4] {
		fill(obj).solid_color().expect("solid fill")
	}

	fn stops(obj: &Instance) -> &[GradientStop] {
		match fill(obj) {
			FillStyle::LinearGradient { stops, .. } | FillStyle::RadialGradient { stops, .. } => stops,
			other => panic!("expected a gradient, got {other:?}"),
		}
	}

	fn stroke(obj: &Instance, id: u32) -> TextStroke {
		*document(obj)
			.appearance
			.stroke(id)
			.unwrap_or_else(|| panic!("stroke {id}"))
	}

	fn stroke_ids(obj: &Instance) -> Vec<u32> {
		document(obj)
			.appearance
			.strokes
			.iter()
			.map(|stroke| stroke.id)
			.collect()
	}

	/// Switching the fill kind keeps the color and carries the gradient stops over.
	#[test]
	fn fill_kind_switches_preserve_the_primary_color() {
		let mut obj = text_layer();
		apply_layer_edit(&mut obj, InspectorMessage::SetFillRgb([1.0, 0.0, 0.0]), &ctx());
		edit(&mut obj, TextEdit::SetFillKind(FillKind::Solid));
		assert_eq!(solid_color(&obj), [1.0, 0.0, 0.0, 1.0]);

		// Solid → linear: a start → end ramp that begins on the current color.
		edit(&mut obj, TextEdit::SetFillKind(FillKind::Linear));
		assert_eq!(
			fill(&obj),
			&FillStyle::LinearGradient {
				angle_deg: 0.0,
				stops: vec![
					GradientStop::new(0.0, [1.0, 0.0, 0.0, 1.0]),
					GradientStop::new(1.0, BLACK)
				],
				scope: GradientScope::Block,
			}
		);

		// Linear ↔ radial keeps scope and stops.
		edit(&mut obj, TextEdit::SetGradientScope(GradientScope::PerLine));
		edit(&mut obj, TextEdit::SetGradientAngle(45.0));
		edit(&mut obj, TextEdit::SetFillKind(FillKind::Radial));
		match fill(&obj) {
			FillStyle::RadialGradient {
				center,
				radius,
				stops,
				scope,
			} => {
				assert_eq!(center, &[0.5, 0.5]);
				assert_eq!(radius, &0.5);
				assert_eq!(scope, &GradientScope::PerLine);
				assert_eq!(stops.len(), 2);
			}
			other => panic!("expected a radial gradient, got {other:?}"),
		}

		edit(&mut obj, TextEdit::SetFillKind(FillKind::Linear));
		match fill(&obj) {
			FillStyle::LinearGradient { angle_deg, scope, .. } => {
				// The angle only exists on linear gradients.
				assert_eq!(angle_deg, &0.0);
				assert_eq!(scope, &GradientScope::PerLine);
			}
			other => panic!("expected a linear gradient, got {other:?}"),
		}

		// Back to solid: the first stop is the color.
		edit(&mut obj, TextEdit::SetFillKind(FillKind::Solid));
		assert_eq!(solid_color(&obj), [1.0, 0.0, 0.0, 1.0]);
	}

	/// Angle, center, radius and scope stick to their gradient kind and are clamped.
	#[test]
	fn gradient_geometry_edits() {
		let mut obj = text_layer();

		// Solid fills ignore gradient geometry.
		edit(&mut obj, TextEdit::SetGradientAngle(30.0));
		edit(&mut obj, TextEdit::SetGradientRadius(2.0));
		edit(&mut obj, TextEdit::SetGradientScope(GradientScope::PerGlyph));
		assert_eq!(solid_color(&obj), [1.0, 1.0, 1.0, 1.0]);

		edit(&mut obj, TextEdit::SetFillKind(FillKind::Linear));
		edit(&mut obj, TextEdit::SetGradientAngle(-30.0));
		edit(&mut obj, TextEdit::SetGradientAngle(f32::NAN));
		match fill(&obj) {
			FillStyle::LinearGradient { angle_deg, .. } => assert_eq!(angle_deg, &-30.0),
			other => panic!("expected a linear gradient, got {other:?}"),
		}

		edit(&mut obj, TextEdit::SetFillKind(FillKind::Radial));
		edit(&mut obj, TextEdit::SetGradientCenter { x: 0.25, y: 0.75 });
		edit(
			&mut obj,
			TextEdit::SetGradientCenter {
				x: f32::INFINITY,
				y: 0.5,
			},
		);
		edit(&mut obj, TextEdit::SetGradientRadius(0.0));
		edit(&mut obj, TextEdit::SetGradientRadius(f32::NAN));
		match fill(&obj) {
			FillStyle::RadialGradient { center, radius, .. } => {
				assert_eq!(center, &[0.25, 0.75]);
				assert_eq!(radius, &MIN_GRADIENT_RADIUS);
			}
			other => panic!("expected a radial gradient, got {other:?}"),
		}

		edit(&mut obj, TextEdit::SetGradientScope(GradientScope::PerGlyph));
		match fill(&obj) {
			FillStyle::RadialGradient { scope, .. } => assert_eq!(scope, &GradientScope::PerGlyph),
			other => panic!("expected a radial gradient, got {other:?}"),
		}
	}

	/// Stops can be recolored, moved, added and removed, but never below two.
	#[test]
	fn gradient_stop_edits() {
		let mut obj = text_layer();
		edit(&mut obj, TextEdit::SetFillKind(FillKind::Linear));

		// Out-of-range indices are ignored, channels and offsets are clamped.
		edit(
			&mut obj,
			TextEdit::SetGradientStopColor {
				index: 7,
				color: [0.0; 4],
			},
		);
		edit(
			&mut obj,
			TextEdit::SetGradientStopColor {
				index: 1,
				color: [2.0, -1.0, 0.0, 1.0],
			},
		);
		assert_eq!(stops(&obj)[1].color, [1.0, 0.0, 0.0, 1.0]);

		// A new stop fills the widest gap with the color the gradient already has there.
		edit(
			&mut obj,
			TextEdit::SetGradientStopColor {
				index: 1,
				color: [0.0, 0.0, 1.0, 1.0],
			},
		);
		edit(&mut obj, TextEdit::AddGradientStop);
		let added = stops(&obj);
		assert_eq!(added.len(), 3);
		assert_eq!(added[1].offset, 0.5);
		assert_eq!(added[1].color, [0.5, 0.5, 1.0, 1.0]);

		edit(&mut obj, TextEdit::SetGradientStopOffset { index: 1, offset: -1.0 });
		assert_eq!(stops(&obj)[1].offset, 0.0);
		edit(&mut obj, TextEdit::SetGradientStopOffset { index: 1, offset: 9.0 });
		assert_eq!(stops(&obj)[1].offset, 1.0);
		edit(
			&mut obj,
			TextEdit::SetGradientStopOffset {
				index: 1,
				offset: f32::NAN,
			},
		);
		assert_eq!(stops(&obj)[1].offset, 1.0);

		edit(&mut obj, TextEdit::RemoveGradientStop(1));
		assert_eq!(stops(&obj).len(), 2);
		// The two remaining stops stay put.
		edit(&mut obj, TextEdit::RemoveGradientStop(0));
		edit(&mut obj, TextEdit::RemoveGradientStop(99));
		assert_eq!(stops(&obj).len(), 2);
	}

	/// Strokes stack like effects: add, edit, reorder and remove.
	#[test]
	fn stroke_stack_edits() {
		let mut obj = text_layer();
		assert!(document(&obj).appearance.strokes.is_empty());
		// Edits of missing strokes are ignored.
		edit(&mut obj, TextEdit::SetStrokeWidth { id: 42, width: 2.0 });
		edit(&mut obj, TextEdit::RemoveStroke(42));

		edit(&mut obj, TextEdit::AddStroke);
		edit(&mut obj, TextEdit::AddStroke);
		let ids = stroke_ids(&obj);
		assert_eq!(ids.len(), 2);
		assert_ne!(ids[0], ids[1]);
		let (front, back) = (ids[0], ids[1]);

		// New strokes are black, 4 px, outside and round.
		let added = stroke(&obj, front);
		assert!(added.enabled);
		assert_eq!(added.color, BLACK);
		assert_eq!(added.width, 4.0);
		assert_eq!(added.position, StrokePosition::Outside);
		assert_eq!(added.join, StrokeJoin::Round);
		assert_eq!(added.miter_limit, 4.0);
		assert_eq!(added.offset, [0.0, 0.0]);

		edit(&mut obj, TextEdit::ToggleStrokeEnabled(front));
		edit(&mut obj, TextEdit::SetStrokeWidth { id: back, width: -3.0 });
		edit(
			&mut obj,
			TextEdit::SetStrokeColor {
				id: back,
				color: [0.0, 2.0, 0.0, 1.0],
			},
		);
		edit(
			&mut obj,
			TextEdit::SetStrokePosition {
				id: back,
				position: StrokePosition::Center,
			},
		);
		edit(
			&mut obj,
			TextEdit::SetStrokeJoin {
				id: back,
				join: StrokeJoin::Miter,
			},
		);
		edit(&mut obj, TextEdit::SetStrokeMiterLimit { id: back, limit: 100.0 });
		edit(
			&mut obj,
			TextEdit::SetStrokeOffset {
				id: back,
				x: 3.0,
				y: -2.5,
			},
		);
		let edited = stroke(&obj, back);
		assert!(!stroke(&obj, front).enabled);
		assert_eq!(edited.width, 0.0);
		assert_eq!(edited.color, [0.0, 1.0, 0.0, 1.0]);
		assert_eq!(edited.position, StrokePosition::Center);
		assert_eq!(edited.join, StrokeJoin::Miter);
		assert_eq!(edited.miter_limit, MAX_MITER_LIMIT);
		assert_eq!(edited.offset, [3.0, -2.5]);

		edit(&mut obj, TextEdit::SetStrokeMiterLimit { id: back, limit: 0.0 });
		edit(
			&mut obj,
			TextEdit::SetStrokeWidth {
				id: back,
				width: f32::NAN,
			},
		);
		let edited = stroke(&obj, back);
		assert_eq!(edited.miter_limit, MIN_MITER_LIMIT);
		assert_eq!(edited.width, 0.0);

		// Reordering moves one step and stops at the ends of the stack.
		edit(&mut obj, TextEdit::MoveStroke { id: back, up: true });
		assert_eq!(stroke_ids(&obj), [back, front]);
		edit(&mut obj, TextEdit::MoveStroke { id: back, up: true });
		assert_eq!(stroke_ids(&obj), [back, front]);
		edit(&mut obj, TextEdit::MoveStroke { id: front, up: false });
		assert_eq!(stroke_ids(&obj), [back, front]);
		edit(&mut obj, TextEdit::MoveStroke { id: back, up: false });
		assert_eq!(stroke_ids(&obj), [front, back]);
		edit(&mut obj, TextEdit::MoveStroke { id: 99, up: true });
		assert_eq!(stroke_ids(&obj), [front, back]);

		edit(&mut obj, TextEdit::RemoveStroke(front));
		assert_eq!(stroke_ids(&obj), [back]);
	}

	/// The paint order selects which pass sits on top.
	#[test]
	fn paint_order_edit() {
		let mut obj = text_layer();
		assert_eq!(document(&obj).appearance.paint_order, PaintOrder::default());

		edit(&mut obj, TextEdit::SetPaintOrder(PaintOrder::StrokeOverFill));
		assert_eq!(document(&obj).appearance.paint_order, PaintOrder::StrokeOverFill);

		edit(&mut obj, TextEdit::SetPaintOrder(PaintOrder::FillOverStroke));
		assert_eq!(document(&obj).appearance.paint_order, PaintOrder::FillOverStroke);
	}

	/// The background box (座布団): scope, color, padding, corner and border.
	#[test]
	fn background_box_edits() {
		let mut obj = text_layer();
		let default = document(&obj).appearance.background;
		assert!(!default.enabled);

		edit(&mut obj, TextEdit::ToggleBackground);
		edit(&mut obj, TextEdit::SetBackgroundScope(BackgroundScope::PerLine));
		edit(&mut obj, TextEdit::SetBackgroundColor([1.0, -1.0, 0.5, 0.25]));
		edit(&mut obj, TextEdit::SetBackgroundPadding { index: 0, value: -4.0 });
		edit(&mut obj, TextEdit::SetBackgroundPadding { index: 3, value: 20.0 });
		// Out-of-range sides and non-finite values are ignored.
		edit(&mut obj, TextEdit::SetBackgroundPadding { index: 4, value: 20.0 });
		edit(
			&mut obj,
			TextEdit::SetBackgroundPadding {
				index: 1,
				value: f32::NAN,
			},
		);
		edit(&mut obj, TextEdit::SetBackgroundCornerRadius(-1.0));
		edit(&mut obj, TextEdit::SetBackgroundCornerRadius(6.0));
		edit(&mut obj, TextEdit::SetBackgroundBorderWidth(-2.0));
		edit(&mut obj, TextEdit::SetBackgroundBorderWidth(2.5));
		edit(&mut obj, TextEdit::SetBackgroundBorderColor([0.0, 1.0, 0.0, 1.0]));

		let background = document(&obj).appearance.background;
		assert!(background.enabled);
		assert_eq!(background.scope, BackgroundScope::PerLine);
		assert_eq!(background.color, [1.0, 0.0, 0.5, 0.25]);
		assert_eq!(background.padding, [0.0, default.padding[1], default.padding[2], 20.0]);
		assert_eq!(background.corner_radius, 6.0);
		assert_eq!(background.border_width, 2.5);
		assert_eq!(background.border_color, [0.0, 1.0, 0.0, 1.0]);

		edit(&mut obj, TextEdit::ToggleBackground);
		assert!(!document(&obj).appearance.background.enabled);
	}

	/// Underline / strikethrough and their thickness (`0` = automatic).
	#[test]
	fn decoration_edits() {
		let mut obj = text_layer();
		let decoration = |obj: &Instance| document(obj).default_style.decoration;
		assert!(!decoration(&obj).is_visible());

		edit(&mut obj, TextEdit::ToggleUnderline);
		edit(&mut obj, TextEdit::ToggleStrikethrough);
		assert!(decoration(&obj).underline);
		assert!(decoration(&obj).strikethrough);

		edit(&mut obj, TextEdit::SetDecorationThickness(-2.0));
		assert_eq!(decoration(&obj).thickness, 0.0);
		edit(&mut obj, TextEdit::SetDecorationThickness(3.5));
		assert_eq!(decoration(&obj).thickness, 3.5);
		edit(&mut obj, TextEdit::SetDecorationThickness(f32::NAN));
		assert_eq!(decoration(&obj).thickness, 3.5);

		edit(&mut obj, TextEdit::ToggleUnderline);
		assert!(!decoration(&obj).underline);
		assert!(decoration(&obj).strikethrough);
	}

	// ---- Selection-span styling (inline text editing) ----------------------------------

	fn selected_text_layer() -> Instance {
		let mut obj = layer();
		obj.set_content(InstanceContent::text_default());
		obj.content_mut().text_document_mut().unwrap().text = "Hello world".to_string();
		obj
	}

	fn selection_ctx() -> EditContext {
		EditContext {
			text_selection: Some(0..5),
			..ctx()
		}
	}

	fn style_of(obj: &Instance, byte_offset: usize) -> CharacterStyle {
		document(obj).evaluate(0.0).style_at(byte_offset)
	}

	/// Asserts every span lies inside the selection.
	fn assert_spans_inside_selection(obj: &Instance) {
		let spans = &document(obj).spans;
		assert!(!spans.is_empty(), "a span was created");
		for span in spans {
			assert!(span.end <= 5, "span {}..{} leaks", span.start, span.end);
		}
	}

	/// Character edits on a selection become a span over it and leave the default style alone.
	#[test]
	fn selection_edits_apply_a_span_without_touching_the_default_style() {
		let mut obj = selected_text_layer();
		let defaults = document(&obj).default_style.clone();
		let fill = document(&obj).appearance.fill.clone();
		let ctx = selection_ctx();

		for edit in [
			TextEdit::SetFontSize(20.0),
			TextEdit::SetFontWeight(700),
			TextEdit::SetTracking(80.0),
			TextEdit::ToggleTateChuYoko,
			TextEdit::ToggleUnderline,
		] {
			apply_layer_edit(&mut obj, InspectorMessage::Text(edit), &ctx);
		}
		apply_layer_edit(&mut obj, InspectorMessage::SetFillRgb([1.0, 0.0, 0.0]), &ctx);

		assert_eq!(document(&obj).default_style, defaults);
		assert_eq!(document(&obj).appearance.fill, fill);
		assert_spans_inside_selection(&obj);

		let selected = style_of(&obj, 0);
		assert_eq!(selected.font_size, 20.0);
		assert_eq!(selected.font.weight, 700);
		assert_eq!(selected.tracking, 80.0);
		assert!(selected.tate_chu_yoko);
		assert!(selected.decoration.underline);
		assert_eq!(selected.fill_color, Some([1.0, 0.0, 0.0, 1.0]));
		assert_eq!(style_of(&obj, 4), selected);
		// Outside the selection: the default style.
		assert_eq!(style_of(&obj, 6), defaults);
	}

	/// Fill channel edits and hex drafts start from the selected text's own color.
	#[test]
	fn selection_fill_channel_and_hex_edits() {
		let mut obj = selected_text_layer();
		apply_layer_edit(
			&mut obj,
			InspectorMessage::SetFillChannel { index: 1, value: 0.25 },
			&selection_ctx(),
		);
		assert_eq!(style_of(&obj, 0).fill_color, Some([1.0, 0.25, 1.0, 1.0]));

		let ctx = EditContext {
			hex_draft: Some("#0000FF".to_string()),
			..selection_ctx()
		};
		apply_layer_edit(&mut obj, InspectorMessage::HexSubmitted, &ctx);
		assert_eq!(style_of(&obj, 2).fill_color, Some([0.0, 0.0, 1.0, 1.0]));
		assert_eq!(document(&obj).appearance.fill, FillStyle::Solid([1.0, 1.0, 1.0, 1.0]));
	}

	/// A value equal to the first selected character's still reaches the rest of the range.
	#[test]
	fn mixed_selections_take_the_value_everywhere() {
		let mut obj = selected_text_layer();
		let narrow = EditContext {
			text_selection: Some(0..2),
			..ctx()
		};
		apply_layer_edit(&mut obj, InspectorMessage::Text(TextEdit::SetFontSize(20.0)), &narrow);
		assert_eq!(style_of(&obj, 3).font_size, 48.0);

		apply_layer_edit(
			&mut obj,
			InspectorMessage::Text(TextEdit::SetFontSize(20.0)),
			&selection_ctx(),
		);
		for offset in 0..5 {
			assert_eq!(style_of(&obj, offset).font_size, 20.0, "offset {offset}");
		}
	}

	/// Clear Span drops the styling of the selection only.
	#[test]
	fn clear_selection_style_removes_the_span() {
		let mut obj = selected_text_layer();
		apply_layer_edit(
			&mut obj,
			InspectorMessage::Text(TextEdit::SetFontSize(20.0)),
			&selection_ctx(),
		);
		assert!(!document(&obj).spans.is_empty());

		apply_layer_edit(
			&mut obj,
			InspectorMessage::Text(TextEdit::ClearSelectionStyle),
			&selection_ctx(),
		);
		assert!(document(&obj).spans.is_empty());
		assert_eq!(style_of(&obj, 0).font_size, 48.0);
	}

	/// Without a selection (or with a collapsed one) edits still change the default style.
	#[test]
	fn collapsed_selections_edit_the_default_style() {
		let mut obj = selected_text_layer();
		let ctx = EditContext {
			text_selection: Some(3..3),
			..ctx()
		};
		apply_layer_edit(&mut obj, InspectorMessage::Text(TextEdit::SetFontSize(30.0)), &ctx);
		apply_layer_edit(&mut obj, InspectorMessage::SetFillRgb([0.0, 1.0, 0.0]), &ctx);
		assert!(document(&obj).spans.is_empty());
		assert_eq!(document(&obj).default_style.font_size, 30.0);
		assert_eq!(document(&obj).appearance.fill, FillStyle::Solid([0.0, 1.0, 0.0, 1.0]));

		// Clear Span without a selection is a no-op.
		apply_layer_edit(&mut obj, InspectorMessage::Text(TextEdit::ClearSelectionStyle), &ctx);
		assert_eq!(document(&obj).default_style.font_size, 30.0);
	}
}
