//! Layer edits from the inspector: applied to the selected instance with
//! the panel's context, reporting what the shell should do next.

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::fonts::{axis_value, closest_variant};
use crate::message::{
	AnimatorColorTarget, AnimatorKeyGroup, AnimatorOptionalProp, EffectEdit, EffectTarget, FillKind, InspectorMessage,
	PropertyGroup, TextAnimatorEdit, TextEdit, TextPropertyKeyGroup,
};
use crate::presets;
use nade_constants::icons::Icon;
use nade_core::AnimationCurve;
use nade_domain::{EffectStack, Instance, InstanceContent, LayerEffect, TransformProperty};
use nade_typography::{
	AnimatorChannel, BLACK, BoxMode, CharacterStyle, CharacterStylePatch, FillStyle, FontCatalog, FontTag,
	GradientScope, GradientStop, LineHeightMode, MAX_FONT_WEIGHT, MIN_FONT_WEIGHT, OverflowMode, StyleSpan,
	TextAnimator, TextDocument, TextEffectScope, TextPropertyChannel, TextStroke, VariableAxisInfo, WHITE,
	builtin_preset, flatten_spans, normalize_spans, sample_stops, style_at,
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
	/// Directory the user preset library lives in (`None` = the platform default).
	pub preset_dir: Option<PathBuf>,
	/// Stack effect edits go to. Text targets edit the selection's effects (the whole text's
	/// without a selection); on other layers they fall back to the layer's stack.
	pub effect_target: EffectTarget,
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
	/// Id of the added text animator; the shell unfolds its controls.
	pub added_animator: Option<u32>,
	/// The user preset library changed (saved or deleted); the shell reloads the panel's cache.
	pub presets_changed: bool,
	/// Name of the user preset that was just saved (the picker selects it).
	pub saved_user_preset: Option<String>,
	/// Name of the user preset that was just deleted (the picker drops it).
	pub deleted_user_preset: Option<String>,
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
		InspectorMessage::Text(TextEdit::SaveUserPreset(name)) => {
			let (toast, changed) = save_preset(obj.content().as_text_document(), &name, ctx.preset_dir.as_deref());
			outcome.toast = Some(toast);
			outcome.presets_changed = changed;
			outcome.saved_user_preset = changed.then(|| name.trim().to_string());
		}
		InspectorMessage::Text(TextEdit::DeleteUserPreset(name)) => {
			let (toast, changed) = delete_preset(&name, ctx.preset_dir.as_deref());
			outcome.toast = Some(toast);
			outcome.presets_changed = changed;
			outcome.deleted_user_preset = changed.then(|| name.trim().to_string());
		}
		InspectorMessage::Text(TextEdit::AddAnimatorPreset(preset)) => {
			// プリセットのキーはレイヤーが見えている範囲（再生ヘッドか、外ならレイヤーの先頭）に合わせる
			let anchor_time = if time >= obj.start_time() && time < obj.end_time() {
				time
			} else {
				obj.start_time()
			};
			if let Some(document) = obj.content_mut().text_document_mut() {
				let mut animator = preset.build(0);
				animator.shift_times(anchor_time);
				outcome.added_animator = Some(document.add_animator(animator));
				outcome.toast = Some((Icon::Sparkle, format!("Added {}", preset.label())));
			}
		}
		InspectorMessage::Text(edit) => {
			let adds_animator = matches!(&edit, TextEdit::AddAnimator);
			if let Some(document) = obj.content_mut().text_document_mut() {
				let (toast, jump) = edit_text(
					document,
					edit,
					FontCatalog::global(),
					ctx.text_selection.clone(),
					time,
					ctx.fps,
				);
				outcome.toast = toast;
				outcome.jump = jump;
				if adds_animator {
					outcome.added_animator = document.animators.last().map(|animator| animator.id);
				}
			}
		}
		// 選択範囲があるテキストは、塗り色を範囲のスタイルとして上書きする
		InspectorMessage::SetFillChannel { .. } | InspectorMessage::SetFillRgb(_) | InspectorMessage::HexSubmitted
			if ctx.span_selection().is_some() && obj.content().as_text_document().is_some() =>
		{
			if let (Some(range), Some(document)) = (ctx.span_selection(), obj.content_mut().text_document_mut()) {
				edit_selection_fill(document, range, &msg, ctx.hex_draft.as_deref(), time);
			}
		}
		InspectorMessage::SetFillChannel { index, value } => {
			if let Some(document) = obj.content_mut().text_document_mut() {
				edit_fill(document, time, |color| {
					if let Some(slot) = color.get_mut(index) {
						*slot = value.clamp(0.0, 1.0);
					}
				});
			} else if let Some(color) = obj.content_mut().fill_color_mut()
				&& let Some(slot) = color.get_mut(index)
			{
				*slot = value.clamp(0.0, 1.0);
			}
		}
		InspectorMessage::SetFillRgb(rgb) => {
			if let Some(document) = obj.content_mut().text_document_mut() {
				edit_fill(document, time, |color| color[..3].copy_from_slice(&rgb));
			} else if let Some(color) = obj.content_mut().fill_color_mut() {
				color[..3].copy_from_slice(&rgb);
			}
		}
		InspectorMessage::HexSubmitted => {
			let Some(rgb) = ctx.hex_draft.as_deref().and_then(parse_hex_color) else {
				return outcome;
			};
			if let Some(document) = obj.content_mut().text_document_mut() {
				edit_fill(document, time, |color| color[..3].copy_from_slice(&rgb));
			} else if let Some(color) = obj.content_mut().fill_color_mut() {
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
			outcome.added_effect = Some(with_effect_stack(obj, ctx, |stack, _| stack.add(kind)));
			outcome.toast = Some((Icon::Sparkle, format!("Added {}", kind.name())));
		}
		InspectorMessage::RemoveAllEffects => {
			let count = with_effect_stack(obj, ctx, |stack, _| {
				let count = stack.len();
				stack.clear();
				count
			});
			outcome.toast = Some((
				Icon::Trash,
				format!("Removed {count} effect{}", if count == 1 { "" } else { "s" }),
			));
		}
		InspectorMessage::Effect { id, edit } => {
			let (toast, jump) = with_effect_stack(obj, ctx, |stack, keyable| {
				edit_effect(stack, id, edit, time, ctx.fps, keyable)
			});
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
/// axis coordinates to the axis range); non-finite values are ignored. Edits of an animated
/// channel key its current value at `time` instead of changing the static value.
///
/// Returns the toast to show and the time to jump to, if any.
fn edit_text(
	document: &mut TextDocument,
	edit: TextEdit,
	catalog: &FontCatalog,
	selection: Option<Range<usize>>,
	time: f32,
	fps: f32,
) -> (Option<(Icon, String)>, Option<f32>) {
	let selection = selection.filter(|range| range.start < range.end);
	if edit == TextEdit::ClearSelectionStyle {
		if let Some(range) = selection {
			document.clear_style_in_range(range);
		}
		return (None, None);
	}
	if let Some(range) = selection
		&& is_character_edit(&edit)
	{
		edit_selection_style(document, range, edit, catalog);
		return (None, None);
	}
	if is_character_edit(&edit) {
		// アニメーションしているチャンネルは、静的値を変えずに現在時刻にキーを打つ
		if let Some(channel) = keyframeable_channel(&edit)
			&& document.animation.is_animated(channel)
		{
			// 非有限値は何もしない（今の値でキーを打たない）
			if !edit_scalar(&edit).is_some_and(f32::is_finite) {
				return (None, None);
			}
			let mut probe = document.default_style.clone();
			edit_character_style(&mut probe, edit, catalog);
			if let Some(value) = style_channel_value(&probe, channel) {
				document.set_property_at(channel, time, value);
			}
			return (None, None);
		}
		edit_character_style(&mut document.default_style, edit, catalog);
		return (None, None);
	}
	match edit {
		TextEdit::SetText(text) => {
			// ソーステキストがアニメーションしているなら、現在時刻のキーを書き換える
			// (AE と同じ: キーが無ければ今の時刻に打つ)。最初のキーより前に見える
			// ベースのテキストには触れない。
			if document.source_text.is_empty() {
				// 変わった範囲だけ置き換え、前後のスタイル・カーニングを保つ
				let (range, replacement) = common_edit_range(&document.text, &text);
				document.replace_range(range, replacement);
			} else {
				let (shown, spans) = document.source_text.evaluate_at(time, &document.text, &document.spans);
				let spans = respan_edited_text(shown, spans, &text);
				document.source_text.add_key(time, text, spans);
			}
		}
		TextEdit::SetLineHeightMode(mode) => {
			if mode.value().is_finite() {
				let mode = match mode {
					LineHeightMode::Auto(value) => LineHeightMode::Auto(value.max(MIN_AUTO_LINE_HEIGHT)),
					LineHeightMode::Fixed(value) => LineHeightMode::Fixed(value.max(MIN_FIXED_LINE_HEIGHT)),
				};
				let channel = TextPropertyChannel::LineHeight;
				if document.animation.is_animated(channel) {
					// モードだけ切り替え、値は現在時刻のキーに書く
					let base = document.paragraph.line_height.value();
					document.paragraph.line_height = mode.with_value(base);
					document.set_property_at(channel, time, mode.value());
				} else {
					document.paragraph.line_height = mode;
				}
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
				return (None, None);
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
		TextEdit::RemoveStroke(id) => {
			document.appearance.strokes.retain(|stroke| stroke.id != id);
			document.animation.remove_stroke(id);
		}
		TextEdit::MoveStroke { id, up } => move_stroke(&mut document.appearance.strokes, id, up),
		TextEdit::ToggleStrokeEnabled(id) => {
			if let Some(stroke) = document.appearance.stroke_mut(id) {
				stroke.enabled = !stroke.enabled;
			}
		}
		TextEdit::SetStrokeWidth { id, width } => {
			if width.is_finite() {
				let channel = TextPropertyChannel::StrokeWidth(id);
				let width = width.max(0.0);
				if document.animation.is_animated(channel) {
					document.set_property_at(channel, time, width);
				} else if let Some(stroke) = document.appearance.stroke_mut(id) {
					stroke.width = width;
				}
			}
		}
		TextEdit::SetStrokeColor { id, color } => {
			let color = clamp_color(color);
			for (component, channel) in TextPropertyChannel::stroke_color(id).into_iter().enumerate() {
				if document.animation.is_animated(channel) {
					document.set_property_at(channel, time, color[component]);
				} else if let Some(stroke) = document.appearance.stroke_mut(id) {
					stroke.color[component] = color[component];
				}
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
		TextEdit::ToggleSourceTextKey => {
			let added = document.toggle_source_text_key(time);
			return (Some(source_text_toast(added, time, fps)), None);
		}
		TextEdit::JumpToSourceTextKey { forward } => {
			return (None, document.source_text.adjacent_key_time(time, forward));
		}
		TextEdit::TogglePropertyKey(group) => return (Some(property_key_toast(document, group, time, fps)), None),
		TextEdit::JumpToPropertyKey { group, forward } => {
			let times = group.channels().into_iter().filter_map(|channel| {
				let curve = document.animation.curve(channel)?;
				if forward {
					curve.next_key_time(time)
				} else {
					curve.previous_key_time(time)
				}
			});
			let jump = if forward {
				times.reduce(f32::min)
			} else {
				times.reduce(f32::max)
			};
			return (None, jump);
		}
		TextEdit::AddAnimator => {
			let animator = TextAnimator::new(0, format!("Animator {}", document.animators.len() + 1));
			document.add_animator(animator);
			return (Some((Icon::Sparkle, "Added animator".to_string())), None);
		}
		TextEdit::AddAnimatorPreset(preset) => {
			// Normally anchored by `apply_layer_edit`; without a layer the keys start at 0.
			document.add_animator(preset.build(0));
			return (Some((Icon::Sparkle, format!("Added {}", preset.label()))), None);
		}
		TextEdit::Animator { id, edit } => return edit_animator(document, id, edit, time, fps),
		TextEdit::ApplyPreset(preset) => {
			// The look is replaced; text, spans, keyframes and box geometry stay.
			preset.apply_to(document);
			return (Some((Icon::Sparkle, format!("Applied preset “{}”", preset.name))), None);
		}
		// パネル内 UI の状態（InspectorUi が処理済み）
		TextEdit::EditorAction(_)
		| TextEdit::SetFontSearch(_)
		| TextEdit::TogglePresetSave
		| TextEdit::SetPresetNameDraft(_)
		| TextEdit::SaveUserPreset(_)
		| TextEdit::DeleteUserPreset(_) => {}
		// 文字単位の編集は上で処理済み
		_ => {}
	}
	(None, None)
}

/// Saves `document`'s look as the user preset `name`; returns the toast and whether the
/// library changed.
fn save_preset(document: Option<&TextDocument>, name: &str, dir: Option<&Path>) -> ((Icon, String), bool) {
	let name = name.trim();
	if name.is_empty() {
		return ((Icon::Close, "Give the preset a name".to_string()), false);
	}
	if builtin_preset(name).is_some() {
		return ((Icon::Close, format!("“{name}” is a built-in preset")), false);
	}
	let Some(document) = document else {
		return ((Icon::Close, "Select a text layer first".to_string()), false);
	};
	let dir = dir.map_or_else(presets::default_preset_dir, Path::to_path_buf);
	match presets::save_user_preset(&dir, name, document) {
		Ok(_) => ((Icon::Save, format!("Saved preset “{name}”")), true),
		Err(_) => ((Icon::Close, format!("Could not save “{name}”")), false),
	}
}

/// Deletes the user preset `name`; returns the toast and whether the library changed.
fn delete_preset(name: &str, dir: Option<&Path>) -> ((Icon, String), bool) {
	let name = name.trim();
	if builtin_preset(name).is_some() {
		return ((Icon::Close, format!("“{name}” is a built-in preset")), false);
	}
	let dir = dir.map_or_else(presets::default_preset_dir, Path::to_path_buf);
	match presets::delete_user_preset(&dir, name) {
		Ok(true) => ((Icon::Trash, format!("Deleted preset “{name}”")), true),
		Ok(false) => ((Icon::Close, format!("No user preset “{name}”")), false),
		Err(_) => ((Icon::Close, format!("Could not delete “{name}”")), false),
	}
}

/// Toast of a source text stopwatch toggle.
fn source_text_toast(added: bool, time: f32, fps: f32) -> (Icon, String) {
	let timecode = nade_core::timecode::format(time, fps);
	if added {
		(Icon::KeyframeFilled, format!("Keyed Source Text at {timecode}"))
	} else {
		(Icon::Keyframe, format!("Removed Source Text key at {timecode}"))
	}
}

/// Stopwatch of a layer property row: keys or removes every channel of `group` and returns the
/// toast describing what happened.
fn property_key_toast(document: &mut TextDocument, group: TextPropertyKeyGroup, time: f32, fps: f32) -> (Icon, String) {
	let channels = group.channels();
	let on_key = channels
		.iter()
		.any(|channel| document.has_property_key_at(*channel, time));
	// 未設定の軸の最初のキーは 0 ではなく、今見えている座標で打つ
	if !on_key && let TextPropertyKeyGroup::Variation(tag) = group {
		let axes = FontCatalog::global().variable_axes(&document.default_style.font);
		seed_unset_axis(document, tag, &axes);
	}
	for channel in &channels {
		if document.has_property_key_at(*channel, time) == on_key {
			document.toggle_property_key(*channel, time);
		}
	}
	let timecode = nade_core::timecode::format(time, fps);
	if on_key {
		(Icon::Keyframe, format!("Removed {} key at {timecode}", group.label()))
	} else {
		(Icon::KeyframeFilled, format!("Keyed {} at {timecode}", group.label()))
	}
}

/// Gives an unset, static variation axis its real coordinate as the static value (the weight
/// for `wght`, else the axis default from `axes`), so keying it starts there instead of at the
/// `0.0` an unset channel evaluates to. Axes the font does not list (other than `wght`) stay
/// untouched.
fn seed_unset_axis(document: &mut TextDocument, tag: FontTag, axes: &[VariableAxisInfo]) {
	let channel = TextPropertyChannel::Variation(tag);
	let style = &document.default_style;
	if document.animation.is_animated(channel) || style.font.variation(tag).is_some() {
		return;
	}
	let value = match axes.iter().find(|axis| axis.tag == tag) {
		Some(axis) => axis_value(axis, style),
		None if tag == FontTag::WEIGHT => f32::from(style.font.weight.clamp(MIN_FONT_WEIGHT, MAX_FONT_WEIGHT)),
		None => return,
	};
	document.set_property_base(channel, value);
}

/// The edit that turns `old` into `new`: the byte range of `old` it replaces and its
/// replacement in `new`, found from the common prefix / suffix on char boundaries (the suffix
/// never overlaps the prefix).
fn common_edit_range<'a>(old: &str, new: &'a str) -> (Range<usize>, &'a str) {
	let prefix = old
		.char_indices()
		.zip(new.chars())
		.find(|((_, a), b)| a != b)
		.map_or_else(|| old.len().min(new.len()), |((index, _), _)| index);
	let max_suffix = old.len().min(new.len()) - prefix;
	let suffix = old[prefix..]
		.chars()
		.rev()
		.zip(new[prefix..].chars().rev())
		.take_while(|(a, b)| a == b)
		.map(|(a, _)| a.len_utf8())
		.scan(0, |total, len| {
			*total += len;
			Some(*total)
		})
		.take_while(|total| *total <= max_suffix)
		.last()
		.unwrap_or(0);
	(prefix..old.len() - suffix, &new[prefix..new.len() - suffix])
}

/// Spans of a source text key whose text changed from `old` to `new`: the edit
/// ([`common_edit_range`]) is applied like typing, so styled characters around it keep their
/// spans.
fn respan_edited_text(old: &str, spans: &[StyleSpan], new: &str) -> Vec<StyleSpan> {
	let (range, replacement) = common_edit_range(old, new);
	let mut scratch = TextDocument::new(old);
	scratch.spans = normalize_spans(old, spans);
	scratch.replace_range(range, replacement);
	debug_assert_eq!(scratch.text, new);
	normalize_spans(new, &scratch.spans)
}

/// Numeric value an edit carries (for the non-finite guard).
fn edit_scalar(edit: &TextEdit) -> Option<f32> {
	match edit {
		TextEdit::SetFontSize(value) | TextEdit::SetTracking(value) | TextEdit::SetVariationAxis { value, .. } => {
			Some(*value)
		}
		_ => None,
	}
}

/// Channel an edit of the default style keys when it is animated.
fn keyframeable_channel(edit: &TextEdit) -> Option<TextPropertyChannel> {
	match edit {
		TextEdit::SetFontSize(_) => Some(TextPropertyChannel::FontSize),
		TextEdit::SetTracking(_) => Some(TextPropertyChannel::Tracking),
		TextEdit::SetVariationAxis { tag, .. } => Some(TextPropertyChannel::Variation(*tag)),
		_ => None,
	}
}

/// Value of a keyframeable style field after an edit was applied to a scratch style, with the
/// clamping the edit does.
fn style_channel_value(style: &CharacterStyle, channel: TextPropertyChannel) -> Option<f32> {
	match channel {
		TextPropertyChannel::FontSize => Some(style.font_size.max(MIN_FONT_SIZE)),
		TextPropertyChannel::Tracking => Some(style.tracking),
		TextPropertyChannel::Variation(tag) => Some(style.font.variation(tag).unwrap_or_default()),
		_ => None,
	}
}

/// Solid fill edit of a text layer: every RGBA channel is written at `time`, so animated
/// channels get a key. Returns `false` when the fill is not a solid color.
fn edit_fill(document: &mut TextDocument, time: f32, edit: impl FnOnce(&mut [f32; 4])) -> bool {
	let mut color = [0.0f32; 4];
	for (index, channel) in TextPropertyChannel::FILL_COLOR.into_iter().enumerate() {
		match document.property_at(channel, time) {
			Some(value) => color[index] = value,
			None => return false,
		}
	}
	edit(&mut color);
	for (index, channel) in TextPropertyChannel::FILL_COLOR.into_iter().enumerate() {
		document.set_property_at(channel, time, color[index]);
	}
	true
}

/// Applies an animator edit (switch / fold / order / selector / properties / keys).
fn edit_animator(
	document: &mut TextDocument,
	id: u32,
	edit: TextAnimatorEdit,
	time: f32,
	fps: f32,
) -> (Option<(Icon, String)>, Option<f32>) {
	let Some(name) = document.animator(id).map(|animator| animator.name.clone()) else {
		return (None, None);
	};
	match edit {
		TextAnimatorEdit::Remove => {
			document.animators.retain(|animator| animator.id != id);
			return (Some((Icon::Trash, format!("Removed {name}"))), None);
		}
		TextAnimatorEdit::Move { up } => {
			move_animator(&mut document.animators, id, up);
			return (None, None);
		}
		_ => {}
	}
	let Some(animator) = document.animator_mut(id) else {
		return (None, None);
	};
	match edit {
		TextAnimatorEdit::ToggleEnabled => {
			animator.enabled = !animator.enabled;
			(None, None)
		}
		TextAnimatorEdit::SetUnit(unit) => {
			animator.selector.unit = unit;
			(None, None)
		}
		TextAnimatorEdit::SetShape(shape) => {
			animator.selector.shape = shape;
			(None, None)
		}
		TextAnimatorEdit::SetAnchorGrouping(grouping) => {
			animator.anchor_grouping = grouping;
			(None, None)
		}
		TextAnimatorEdit::SetGroupingAlignment { x, y } => {
			if x.is_finite() && y.is_finite() {
				animator.grouping_alignment = [x, y];
			}
			(None, None)
		}
		TextAnimatorEdit::ToggleRandomize => {
			animator.selector.randomize_order = !animator.selector.randomize_order;
			(None, None)
		}
		TextAnimatorEdit::SetRandomSeed(seed) => {
			animator.selector.random_seed = seed;
			(None, None)
		}
		TextAnimatorEdit::SetChannel { channel, value } => {
			if value.is_finite() {
				animator.set_value_at(channel, time, clamp_animator_value(channel, value));
			}
			(None, None)
		}
		TextAnimatorEdit::ToggleChannelGroupKey(group) => {
			let channels = group.channels();
			let on_key = channels.iter().any(|channel| animator.has_key_at(*channel, time));
			for channel in channels {
				if animator.has_key_at(*channel, time) == on_key {
					animator.toggle_key_at(*channel, time);
				}
			}
			let timecode = nade_core::timecode::format(time, fps);
			let toast = if on_key {
				(Icon::Keyframe, format!("Removed {} key at {timecode}", group.label()))
			} else {
				(Icon::KeyframeFilled, format!("Keyed {} at {timecode}", group.label()))
			};
			(Some(toast), None)
		}
		TextAnimatorEdit::JumpToChannelGroupKey { group, forward } => {
			let times = group.channels().iter().filter_map(|channel| {
				let curve = animator.curve(*channel)?;
				if forward {
					curve.next_key_time(time)
				} else {
					curve.previous_key_time(time)
				}
			});
			let jump = if forward {
				times.reduce(f32::min)
			} else {
				times.reduce(f32::max)
			};
			(None, jump)
		}
		TextAnimatorEdit::ToggleOptionalProperty(prop) => {
			toggle_optional_property(animator, prop);
			(None, None)
		}
		TextAnimatorEdit::SetColorRgb { target, rgb } => {
			set_animator_color(animator, target, rgb, time);
			(None, None)
		}
		TextAnimatorEdit::ToggleExpanded | TextAnimatorEdit::Remove | TextAnimatorEdit::Move { .. } => (None, None),
	}
}

/// Switches an optional animator property on with its default value, or off and drops its
/// curves.
fn toggle_optional_property(animator: &mut TextAnimator, prop: AnimatorOptionalProp) {
	let properties = &mut animator.properties;
	match prop {
		AnimatorOptionalProp::Opacity => {
			properties.opacity = properties.opacity.is_none().then(|| prop.default_scalar());
			if properties.opacity.is_none() {
				properties.opacity_curve = AnimationCurve::default();
			}
		}
		AnimatorOptionalProp::FillColor => {
			properties.fill_color = properties.fill_color.is_none().then(|| prop.default_color());
			if properties.fill_color.is_none() {
				properties.fill_color_curves = Default::default();
			}
		}
		AnimatorOptionalProp::StrokeColor => {
			properties.stroke_color = properties.stroke_color.is_none().then(|| prop.default_color());
			if properties.stroke_color.is_none() {
				properties.stroke_color_curves = Default::default();
			}
		}
		AnimatorOptionalProp::StrokeWidth => {
			properties.stroke_width = properties.stroke_width.is_none().then(|| prop.default_scalar());
			if properties.stroke_width.is_none() {
				properties.stroke_width_curve = AnimationCurve::default();
			}
		}
	}
}

/// An animator channel value in its valid range: colors and opacity `0..=1`, stroke width
/// non-negative.
fn clamp_animator_value(channel: AnimatorChannel, value: f32) -> f32 {
	match channel {
		AnimatorChannel::FillColor(_) | AnimatorChannel::StrokeColor(_) | AnimatorChannel::Opacity => {
			value.clamp(0.0, 1.0)
		}
		AnimatorChannel::StrokeWidth => value.max(0.0),
		_ => value,
	}
}

/// Writes the RGB (clamped to `0..=1`) of an optional animator color. Its alpha, static or
/// animated, is never written: a disabled color is enabled first with the default alpha.
fn set_animator_color(animator: &mut TextAnimator, target: AnimatorColorTarget, rgb: [f32; 3], time: f32) {
	let (color, default, channels) = match target {
		AnimatorColorTarget::Fill => (
			&mut animator.properties.fill_color,
			WHITE,
			AnimatorKeyGroup::FillColor.channels(),
		),
		AnimatorColorTarget::Stroke => (
			&mut animator.properties.stroke_color,
			BLACK,
			AnimatorKeyGroup::StrokeColor.channels(),
		),
	};
	color.get_or_insert(default);
	for (channel, value) in channels[..3].iter().zip(rgb) {
		if value.is_finite() {
			animator.set_value_at(*channel, time, value.clamp(0.0, 1.0));
		}
	}
}

/// Moves animator `id` one step towards the front (`up`) or the back of the stack.
fn move_animator(animators: &mut [TextAnimator], id: u32, up: bool) {
	let Some(index) = animators.iter().position(|animator| animator.id == id) else {
		return;
	};
	let target = if up { index.checked_sub(1) } else { Some(index + 1) };
	if let Some(target) = target.filter(|target| *target < animators.len()) {
		animators.swap(index, target);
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
fn edit_selection_fill(
	document: &mut TextDocument,
	range: Range<usize>,
	msg: &InspectorMessage,
	hex: Option<&str>,
	time: f32,
) {
	// 範囲に色が無ければ、今の時刻に見えているレイヤーの塗り（アニメーション込み）から始める
	let mut color = static_style_at(document, range.start)
		.fill_color
		.unwrap_or_else(|| document.evaluate(time).appearance.fill.sample(0.0));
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

/// Runs `edit` on the effect stack `ctx.effect_target` points at, with whether its parameters
/// can be keyed.
///
/// The layer target (and every target on a layer without text) edits the layer's own stack.
/// A text target edits the stack of the selection's first character and writes it, with the
/// target's scope, over the whole selection as a style span; without a selection it edits
/// the default style, i.e. the whole text. Text effects are static for now: they are not
/// keyable (their keys would not follow the layer on the timeline).
fn with_effect_stack<R>(obj: &mut Instance, ctx: &EditContext, edit: impl FnOnce(&mut EffectStack, bool) -> R) -> R {
	if let Some(scope) = ctx.effect_target.text_scope()
		&& let Some(document) = obj.content_mut().text_document_mut()
	{
		return edit_text_effects(document, ctx.span_selection(), scope, edit);
	}
	edit(&mut obj.effects, true)
}

/// [`with_effect_stack`] on a text target.
fn edit_text_effects<R>(
	document: &mut TextDocument,
	selection: Option<Range<usize>>,
	scope: TextEffectScope,
	edit: impl FnOnce(&mut EffectStack, bool) -> R,
) -> R {
	let Some(range) = selection else {
		document.default_style.effect_scope = scope;
		return edit(&mut document.default_style.effects, false);
	};
	let before = document.effects_at(range.start).clone();
	let mut stack = before.clone();
	let result = edit(&mut stack, false);
	if stack != before || document.effect_scope_at(range.start) != scope {
		document.apply_style_patch(
			range,
			CharacterStylePatch {
				effects: Some(stack),
				effect_scope: Some(scope),
				..CharacterStylePatch::default()
			},
		);
	}
	result
}

/// Applies an effect edit (enable / reset / value / keys / ordering) to `stack`. Key edits
/// are refused when the stack is not `keyable`.
fn edit_effect(
	stack: &mut EffectStack,
	id: u32,
	edit: EffectEdit,
	time: f32,
	fps: f32,
	keyable: bool,
) -> (Option<(Icon, String)>, Option<f32>) {
	let Some(name) = stack.get(id).map(LayerEffect::name) else {
		return (None, None);
	};
	match edit {
		EffectEdit::Remove => {
			stack.remove(id);
			return (Some((Icon::Trash, format!("Removed {name}"))), None);
		}
		EffectEdit::Move { up } => {
			stack.move_by_one(id, up);
			return (None, None);
		}
		EffectEdit::ToggleKey { .. } | EffectEdit::JumpToKey { .. } if !keyable => {
			return (
				Some((Icon::Keyframe, "Text effects cannot be animated yet".to_string())),
				None,
			);
		}
		_ => {}
	}
	let Some(effect) = stack.get_mut(id) else {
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
	// 全角文字（IME の「ｆ」など）は 1 文字が複数バイトなので、バイト単位で切ると panic する
	if !hex.is_ascii() {
		return None;
	}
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
	use crate::{
		AnimatorColorTarget, AnimatorKeyGroup, AnimatorOptionalProp, OpenTypeFeatureKind, TextAnimatorEdit,
		TextPropertyKeyGroup,
	};
	use nade_core::{InstanceId, NodeId};
	use nade_domain::EffectKind;
	use nade_typography::{
		AnchorGrouping, AnimatorChannel, BackgroundScope, BlockAlign, BoxMode, LineBreakMode, OverflowMode, PaintOrder,
		RangeShape, RangeUnit, StrokeJoin, StrokePosition, TextAlign, TextAnimatorPreset, TextOrientation,
		TextTransform, WritingMode,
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
			effect_target: EffectTarget::Layer,
			preset_dir: None,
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

	fn document_mut(obj: &mut Instance) -> &mut TextDocument {
		obj.content_mut().text_document_mut().expect("text layer")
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
			0.0,
			30.0,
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
		// Fullwidth IME input is several bytes per char: never sliced, never a panic.
		assert_eq!(parse_hex_color("ｆ"), None);
		assert_eq!(parse_hex_color("ｆｆ"), None);
		assert_eq!(parse_hex_color("#ｆｆｆ"), None);
		assert_eq!(parse_hex_color("aé"), None);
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

	// ---- Keyframes of text properties ---------------------------------------------------

	fn ctx_at(time: f32) -> EditContext {
		EditContext { time, ..ctx() }
	}

	fn text_edit_at(obj: &mut Instance, edit: TextEdit, time: f32) -> EditOutcome {
		apply_layer_edit(obj, InspectorMessage::Text(edit), &ctx_at(time))
	}

	fn animator_edit_at(obj: &mut Instance, id: u32, edit: TextAnimatorEdit, time: f32) -> EditOutcome {
		text_edit_at(obj, TextEdit::Animator { id, edit }, time)
	}

	fn animator_edit(obj: &mut Instance, id: u32, edit: TextAnimatorEdit) -> EditOutcome {
		animator_edit_at(obj, id, edit, 1.0)
	}

	fn animator(obj: &Instance, id: u32) -> &TextAnimator {
		document(obj).animator(id).expect("animator exists")
	}

	/// The stopwatch keys every channel of the row; later edits key the current time and
	/// leaving the key on the playhead updates it in place.
	#[test]
	fn property_stopwatch_keys_and_animated_edits_add_keys() {
		let mut obj = text_layer();
		let group = TextPropertyKeyGroup::FontSize;
		let outcome = text_edit_at(&mut obj, TextEdit::TogglePropertyKey(group), 1.0);
		assert!(outcome.toast.is_some());
		assert!(document(&obj).has_property_key_at(TextPropertyChannel::FontSize, 1.0));

		text_edit_at(&mut obj, TextEdit::SetFontSize(72.0), 2.0);
		let doc = document(&obj);
		assert_eq!(doc.animation.font_size.keys().len(), 2);
		assert_eq!(doc.property_at(TextPropertyChannel::FontSize, 2.0), Some(72.0));
		assert_eq!(
			doc.property_at(TextPropertyChannel::FontSize, 1.0),
			Some(nade_typography::DEFAULT_FONT_SIZE)
		);
		assert_eq!(
			doc.default_style.font_size,
			nade_typography::DEFAULT_FONT_SIZE,
			"the static value stays"
		);

		// A static channel still changes its base value.
		text_edit_at(&mut obj, TextEdit::SetTracking(50.0), 2.0);
		let doc = document(&obj);
		assert_eq!(doc.default_style.tracking, 50.0);
		assert!(!doc.animation.is_animated(TextPropertyChannel::Tracking));

		// Two keys at the same time collapse into one.
		text_edit_at(&mut obj, TextEdit::SetFontSize(36.0), 2.0);
		assert_eq!(document(&obj).animation.font_size.keys().len(), 2);
		assert_eq!(
			document(&obj).property_at(TextPropertyChannel::FontSize, 2.0),
			Some(36.0)
		);
	}

	/// Prev / next jumps walk the keys of the row and stop at the ends.
	#[test]
	fn property_key_jumps() {
		let mut obj = text_layer();
		let group = TextPropertyKeyGroup::Tracking;
		text_edit_at(&mut obj, TextEdit::SetTracking(10.0), 0.5);
		text_edit_at(&mut obj, TextEdit::TogglePropertyKey(group), 1.0);
		text_edit_at(&mut obj, TextEdit::TogglePropertyKey(group), 3.0);

		let jump = |obj: &mut Instance, forward: bool, time: f32| {
			text_edit_at(obj, TextEdit::JumpToPropertyKey { group, forward }, time).jump
		};
		assert_eq!(jump(&mut obj, false, 3.0), Some(1.0));
		assert_eq!(jump(&mut obj, false, 1.0), None);
		assert_eq!(jump(&mut obj, true, 1.0), Some(3.0));
		assert_eq!(jump(&mut obj, true, 3.0), None);
	}

	/// Removing the last key keeps its value as the static one.
	#[test]
	fn removing_the_last_property_key_keeps_the_value() {
		let mut obj = text_layer();
		let group = TextPropertyKeyGroup::LineHeight;
		text_edit_at(&mut obj, TextEdit::TogglePropertyKey(group), 1.0);
		text_edit_at(&mut obj, TextEdit::SetLineHeightMode(LineHeightMode::Fixed(80.0)), 1.0);
		assert!(document(&obj).animation.is_animated(TextPropertyChannel::LineHeight));

		text_edit_at(&mut obj, TextEdit::TogglePropertyKey(group), 1.0);
		let doc = document(&obj);
		assert!(!doc.animation.is_animated(TextPropertyChannel::LineHeight));
		assert_eq!(doc.paragraph.line_height, LineHeightMode::Fixed(80.0));
	}

	/// Fill color keys all four channels and keeps keying them from hex / RGB edits.
	#[test]
	fn fill_color_stopwatch_and_color_edits() {
		let mut obj = text_layer();
		let group = TextPropertyKeyGroup::FillColor;
		text_edit_at(&mut obj, TextEdit::TogglePropertyKey(group), 1.0);
		let doc = document(&obj);
		for channel in TextPropertyChannel::FILL_COLOR {
			assert!(doc.has_property_key_at(channel, 1.0));
		}

		apply_layer_edit(&mut obj, InspectorMessage::SetFillRgb([1.0, 0.0, 0.0]), &ctx_at(2.0));
		let doc = document(&obj);
		assert_eq!(doc.property_at(TextPropertyChannel::FillColor(0), 2.0), Some(1.0));
		assert_eq!(doc.property_at(TextPropertyChannel::FillColor(2), 2.0), Some(0.0));
		assert_eq!(
			doc.appearance.fill,
			FillStyle::Solid([1.0, 1.0, 1.0, 1.0]),
			"the static fill stays"
		);

		apply_layer_edit(
			&mut obj,
			InspectorMessage::SetFillChannel { index: 3, value: 0.5 },
			&ctx_at(2.0),
		);
		assert_eq!(
			document(&obj).property_at(TextPropertyChannel::FillColor(3), 2.0),
			Some(0.5)
		);

		let ctx = EditContext {
			hex_draft: Some("#00FF00".to_string()),
			..ctx_at(2.0)
		};
		apply_layer_edit(&mut obj, InspectorMessage::HexSubmitted, &ctx);
		let doc = document(&obj);
		assert_eq!(doc.property_at(TextPropertyChannel::FillColor(1), 2.0), Some(1.0));
		assert_eq!(doc.property_at(TextPropertyChannel::FillColor(0), 2.0), Some(0.0));
	}

	/// A gradient fill has no solid channels to key.
	#[test]
	fn gradient_fill_ignores_fill_keyframes() {
		let mut obj = text_layer();
		text_edit_at(&mut obj, TextEdit::SetFillKind(FillKind::Linear), 1.0);
		let outcome = text_edit_at(
			&mut obj,
			TextEdit::TogglePropertyKey(TextPropertyKeyGroup::FillColor),
			1.0,
		);
		assert!(outcome.toast.is_some());
		let doc = document(&obj);
		for channel in TextPropertyChannel::FILL_COLOR {
			assert!(!doc.has_property_key_at(channel, 1.0));
		}
		apply_layer_edit(&mut obj, InspectorMessage::SetFillRgb([1.0, 0.0, 0.0]), &ctx_at(2.0));
		assert!(document(&obj).key_times().is_empty());
	}

	/// Stroke rows key like the fill when they are animated, and a removed stroke drops its
	/// tracks.
	#[test]
	fn stroke_property_keys_follow_the_stroke() {
		let mut obj = text_layer();
		text_edit_at(&mut obj, TextEdit::AddStroke, 1.0);
		let id = document(&obj).appearance.strokes[0].id;
		let width = TextPropertyChannel::StrokeWidth(id);

		text_edit_at(
			&mut obj,
			TextEdit::TogglePropertyKey(TextPropertyKeyGroup::StrokeWidth(id)),
			1.0,
		);
		text_edit_at(
			&mut obj,
			TextEdit::TogglePropertyKey(TextPropertyKeyGroup::StrokeColor(id)),
			1.0,
		);
		assert!(document(&obj).has_property_key_at(width, 1.0));
		assert!(document(&obj).has_property_key_at(TextPropertyChannel::StrokeColor(id, 2), 1.0));

		text_edit_at(&mut obj, TextEdit::SetStrokeWidth { id, width: 12.0 }, 2.0);
		text_edit_at(
			&mut obj,
			TextEdit::SetStrokeColor {
				id,
				color: [1.0, 0.0, 0.0, 1.0],
			},
			2.0,
		);
		let doc = document(&obj);
		assert_eq!(doc.property_at(width, 2.0), Some(12.0));
		assert_eq!(doc.property_at(TextPropertyChannel::StrokeColor(id, 0), 2.0), Some(1.0));
		assert_eq!(doc.appearance.stroke(id).unwrap().width, 4.0, "the static width stays");

		text_edit_at(&mut obj, TextEdit::RemoveStroke(id), 2.0);
		let doc = document(&obj);
		assert!(!doc.animation.is_animated(width));
		assert!(!doc.animation.is_animated(TextPropertyChannel::StrokeColor(id, 0)));
	}

	/// Variable axis edits key the axis once its row is animated.
	#[test]
	fn variation_axis_edits_key_when_animated() {
		let mut obj = text_layer();
		let channel = TextPropertyChannel::Variation(FontTag::WEIGHT);
		text_edit_at(
			&mut obj,
			TextEdit::TogglePropertyKey(TextPropertyKeyGroup::Variation(FontTag::WEIGHT)),
			1.0,
		);
		text_edit_at(
			&mut obj,
			TextEdit::SetVariationAxis {
				tag: FontTag::WEIGHT,
				value: 700.0,
			},
			2.0,
		);
		let doc = document(&obj);
		assert_eq!(doc.property_at(channel, 2.0), Some(700.0));
		// The first key holds the coordinate shown (the weight), never 0.
		assert_eq!(doc.property_at(channel, 1.0), Some(400.0));
		assert_eq!(doc.animation.variations.len(), 1);

		// Static axes still change the base coordinate (and the weight readout).
		text_edit_at(
			&mut obj,
			TextEdit::SetVariationAxis {
				tag: FontTag::WIDTH,
				value: 90.0,
			},
			2.0,
		);
		let doc = document(&obj);
		assert_eq!(doc.default_style.font.variation(FontTag::WIDTH), Some(90.0));
		assert!(
			!doc.animation
				.is_animated(TextPropertyChannel::Variation(FontTag::WIDTH))
		);
	}

	/// Source text keys hold the text shown at the time; typing rewrites the key on the
	/// playhead (or keys a new one there) so the editor never fights the animation.
	#[test]
	fn source_text_keyframes_toggle_jump_and_edit() {
		let mut obj = text_layer();
		let outcome = text_edit_at(&mut obj, TextEdit::ToggleSourceTextKey, 1.0);
		assert!(outcome.toast.is_some());
		assert_eq!(document(&obj).source_text.key_at(1.0).unwrap().text, "Text");

		text_edit_at(&mut obj, TextEdit::SetText("Keyed".to_string()), 1.0);
		assert_eq!(document(&obj).source_text.key_at(1.0).unwrap().text, "Keyed");

		text_edit_at(&mut obj, TextEdit::SetText("Later".to_string()), 2.0);
		assert_eq!(document(&obj).source_text.keys.len(), 2);
		assert_eq!(document(&obj).source_text.key_at(2.0).unwrap().text, "Later");

		text_edit_at(&mut obj, TextEdit::ToggleSourceTextKey, 3.0);
		assert_eq!(document(&obj).source_text.keys.len(), 3);

		let jump = |obj: &mut Instance, forward: bool, time: f32| {
			text_edit_at(obj, TextEdit::JumpToSourceTextKey { forward }, time).jump
		};
		assert_eq!(jump(&mut obj, true, 1.0), Some(2.0));
		assert_eq!(jump(&mut obj, false, 2.0), Some(1.0));
		assert_eq!(jump(&mut obj, true, 2.0), Some(3.0));
		assert_eq!(jump(&mut obj, false, 1.0), None);

		text_edit_at(&mut obj, TextEdit::ToggleSourceTextKey, 3.0);
		assert!(document(&obj).source_text.key_at(3.0).is_none());
	}

	// ---- Animators ---------------------------------------------------------------------

	fn text_with_animators() -> (Instance, u32, u32) {
		let mut obj = text_layer();
		text_edit_at(&mut obj, TextEdit::AddAnimatorPreset(TextAnimatorPreset::FadeUp), 1.0);
		text_edit_at(
			&mut obj,
			TextEdit::AddAnimatorPreset(TextAnimatorPreset::Typewriter),
			1.0,
		);
		let ids: Vec<u32> = document(&obj).animators.iter().map(|animator| animator.id).collect();
		(obj, ids[0], ids[1])
	}

	/// A blank animator starts unkeyed, presets bring their own keys.
	#[test]
	fn adding_animators_and_presets() {
		let mut obj = text_layer();
		let outcome = text_edit_at(&mut obj, TextEdit::AddAnimator, 1.0);
		assert!(outcome.toast.is_some());
		let doc = document(&obj);
		assert_eq!(doc.animators.len(), 1);
		assert_eq!(doc.animators[0].name, "Animator 1");
		assert!(doc.animators[0].key_times().is_empty());
		// The panel unfolds the animator the edit just added.
		assert_eq!(outcome.added_animator, Some(doc.animators[0].id));

		text_edit_at(&mut obj, TextEdit::AddAnimatorPreset(TextAnimatorPreset::FadeUp), 1.0);
		text_edit_at(
			&mut obj,
			TextEdit::AddAnimatorPreset(TextAnimatorPreset::Typewriter),
			1.0,
		);
		let doc = document(&obj);
		assert_eq!(doc.animators.len(), 3);
		assert_eq!(doc.animators[1].name, "Fade Up");
		assert_eq!(doc.animators[2].name, "Typewriter");
		// Preset keys start at the playhead (inside the layer).
		assert_eq!(doc.animators[1].key_times(), vec![1.0, 2.0]);
		assert_eq!(doc.animators[2].selector.unit, RangeUnit::CharactersExcludingSpaces);
	}

	/// Outside the layer the preset keys start at the layer's in point, so they always play.
	#[test]
	fn animator_presets_anchor_inside_the_layer() {
		let mut obj = text_layer();
		obj.move_to(2.0);
		assert_eq!((obj.start_time(), obj.end_time()), (2.0, 7.0));

		let outcome = text_edit_at(&mut obj, TextEdit::AddAnimatorPreset(TextAnimatorPreset::FadeUp), 0.5);
		let doc = document(&obj);
		assert_eq!(doc.animators[0].key_times(), vec![2.0, 3.0]);
		assert_eq!(outcome.added_animator, Some(doc.animators[0].id));
		assert!(outcome.toast.is_some());

		text_edit_at(&mut obj, TextEdit::AddAnimatorPreset(TextAnimatorPreset::FadeUp), 7.0);
		assert_eq!(document(&obj).animators[1].key_times(), vec![2.0, 3.0]);
		text_edit_at(&mut obj, TextEdit::AddAnimatorPreset(TextAnimatorPreset::FadeUp), 4.0);
		assert_eq!(document(&obj).animators[2].key_times(), vec![4.0, 5.0]);
	}

	/// The switch, the stack order and removal all act on the document.
	#[test]
	fn animators_toggle_reorder_and_remove() {
		let (mut obj, first, second) = text_with_animators();
		animator_edit(&mut obj, first, TextAnimatorEdit::Move { up: false });
		assert_eq!(
			document(&obj)
				.animators
				.iter()
				.map(|animator| animator.id)
				.collect::<Vec<_>>(),
			vec![second, first]
		);
		// Already at the ends of the stack: nothing moves.
		animator_edit(&mut obj, first, TextAnimatorEdit::Move { up: false });
		animator_edit(&mut obj, second, TextAnimatorEdit::Move { up: true });
		assert_eq!(document(&obj).animators[0].id, second);

		animator_edit(&mut obj, first, TextAnimatorEdit::ToggleEnabled);
		assert!(!animator(&obj, first).enabled);
		let evaluated = document(&obj).evaluate(0.5);
		assert_eq!(evaluated.animators.len(), 1);
		assert_eq!(evaluated.animators[0].id, second);

		// Folding is panel-local and never reaches the document.
		animator_edit(&mut obj, first, TextAnimatorEdit::ToggleExpanded);
		assert!(!animator(&obj, first).enabled);

		let outcome = animator_edit(&mut obj, first, TextAnimatorEdit::Remove);
		assert!(outcome.toast.is_some());
		assert!(document(&obj).animator(first).is_none());
		assert!(document(&obj).animator(second).is_some());

		// Ids are never reused, and missing ids are ignored.
		animator_edit(&mut obj, 999, TextAnimatorEdit::ToggleEnabled);
		animator_edit(&mut obj, 999, TextAnimatorEdit::Remove);
		text_edit_at(&mut obj, TextEdit::AddAnimator, 1.0);
		assert!(document(&obj).animator(first).is_none());
		assert!(document(&obj).animators.len() == 2);
	}

	/// Selector options, channels and anchor grouping land on the animator.
	#[test]
	fn animator_selector_and_property_edits() {
		let mut obj = text_layer();
		text_edit_at(&mut obj, TextEdit::AddAnimator, 1.0);
		let id = document(&obj).animators[0].id;

		animator_edit(&mut obj, id, TextAnimatorEdit::SetUnit(RangeUnit::Words));
		animator_edit(&mut obj, id, TextAnimatorEdit::SetShape(RangeShape::RampUp));
		animator_edit(&mut obj, id, TextAnimatorEdit::SetAnchorGrouping(AnchorGrouping::Line));
		animator_edit(
			&mut obj,
			id,
			TextAnimatorEdit::SetGroupingAlignment { x: 25.0, y: -50.0 },
		);
		animator_edit(
			&mut obj,
			id,
			TextAnimatorEdit::SetGroupingAlignment { x: f32::NAN, y: 0.0 },
		);
		animator_edit(&mut obj, id, TextAnimatorEdit::ToggleRandomize);
		animator_edit(&mut obj, id, TextAnimatorEdit::SetRandomSeed(11));
		animator_edit(
			&mut obj,
			id,
			TextAnimatorEdit::SetChannel {
				channel: AnimatorChannel::PositionX,
				value: 12.0,
			},
		);
		animator_edit(
			&mut obj,
			id,
			TextAnimatorEdit::SetChannel {
				channel: AnimatorChannel::Rotation,
				value: 30.0,
			},
		);

		let current = animator(&obj, id);
		assert_eq!(current.selector.unit, RangeUnit::Words);
		assert_eq!(current.selector.shape, RangeShape::RampUp);
		assert_eq!(current.anchor_grouping, AnchorGrouping::Line);
		assert_eq!(current.grouping_alignment, [25.0, -50.0]);
		assert!(current.selector.randomize_order);
		assert_eq!(current.selector.random_seed, 11);
		assert_eq!(current.properties.position, [12.0, 0.0]);
		assert_eq!(current.properties.rotation, 30.0);
		assert!(current.key_times().is_empty(), "static edits add no keys");
	}

	/// Channel row stopwatches key their whole row and later edits key the context time.
	#[test]
	fn animator_channel_keys_and_jumps() {
		let mut obj = text_layer();
		text_edit_at(&mut obj, TextEdit::AddAnimator, 1.0);
		let id = document(&obj).animators[0].id;
		animator_edit(
			&mut obj,
			id,
			TextAnimatorEdit::SetChannel {
				channel: AnimatorChannel::ScaleX,
				value: 0.5,
			},
		);

		let outcome = animator_edit_at(
			&mut obj,
			id,
			TextAnimatorEdit::ToggleChannelGroupKey(AnimatorKeyGroup::Scale),
			1.0,
		);
		assert!(outcome.toast.is_some());
		for channel in [AnimatorChannel::ScaleX, AnimatorChannel::ScaleY] {
			assert!(animator(&obj, id).has_key_at(channel, 1.0));
		}

		animator_edit_at(
			&mut obj,
			id,
			TextAnimatorEdit::SetChannel {
				channel: AnimatorChannel::ScaleX,
				value: 2.0,
			},
			2.0,
		);
		let current = animator(&obj, id);
		assert_eq!(current.properties.scale_curves[0].keys().len(), 2);
		assert_eq!(current.value_at(AnimatorChannel::ScaleX, 2.0), Some(2.0));
		assert_eq!(current.properties.scale[0], 0.5, "the static value stays");

		let jump = |obj: &mut Instance, forward: bool, time: f32| {
			animator_edit_at(
				obj,
				id,
				TextAnimatorEdit::JumpToChannelGroupKey {
					group: AnimatorKeyGroup::Scale,
					forward,
				},
				time,
			)
			.jump
		};
		assert_eq!(jump(&mut obj, false, 2.0), Some(1.0));
		assert_eq!(jump(&mut obj, true, 1.0), Some(2.0));
		assert_eq!(jump(&mut obj, true, 2.0), None);

		// The stopwatch removes the row's keys again.
		animator_edit_at(
			&mut obj,
			id,
			TextAnimatorEdit::ToggleChannelGroupKey(AnimatorKeyGroup::Scale),
			1.0,
		);
		for channel in [AnimatorChannel::ScaleX, AnimatorChannel::ScaleY] {
			assert!(!animator(&obj, id).has_key_at(channel, 1.0));
		}
	}

	/// Optional properties switch on with a default value and off without their curves.
	#[test]
	fn optional_animator_properties() {
		let mut obj = text_layer();
		text_edit_at(&mut obj, TextEdit::AddAnimator, 1.0);
		let id = document(&obj).animators[0].id;
		let toggle = |obj: &mut Instance, prop| {
			animator_edit(obj, id, TextAnimatorEdit::ToggleOptionalProperty(prop));
		};

		assert_eq!(animator(&obj, id).properties.opacity, None);
		toggle(&mut obj, AnimatorOptionalProp::Opacity);
		assert_eq!(animator(&obj, id).properties.opacity, Some(0.0));
		toggle(&mut obj, AnimatorOptionalProp::FillColor);
		assert_eq!(animator(&obj, id).properties.fill_color, Some([1.0, 0.2, 0.2, 1.0]));
		toggle(&mut obj, AnimatorOptionalProp::StrokeColor);
		assert_eq!(animator(&obj, id).properties.stroke_color, Some([0.0, 0.0, 0.0, 1.0]));
		toggle(&mut obj, AnimatorOptionalProp::StrokeWidth);
		assert_eq!(animator(&obj, id).properties.stroke_width, Some(4.0));

		assert_eq!(animator(&obj, id).evaluate(0.0).properties.stroke_width, Some(4.0));

		// Keyed opacity drops its curve when switched off.
		animator_edit_at(
			&mut obj,
			id,
			TextAnimatorEdit::ToggleChannelGroupKey(AnimatorKeyGroup::Opacity),
			1.0,
		);
		assert!(!animator(&obj, id).properties.opacity_curve.is_empty());
		toggle(&mut obj, AnimatorOptionalProp::Opacity);
		assert_eq!(animator(&obj, id).properties.opacity, None);
		assert!(animator(&obj, id).properties.opacity_curve.is_empty());

		// Keying a disabled property does nothing.
		animator_edit_at(
			&mut obj,
			id,
			TextAnimatorEdit::ToggleChannelGroupKey(AnimatorKeyGroup::Opacity),
			2.0,
		);
		assert!(animator(&obj, id).properties.opacity_curve.is_empty());
	}

	/// Animator colors keep their alpha, enable themselves and key when animated.
	#[test]
	fn animator_color_edits() {
		let mut obj = text_layer();
		text_edit_at(&mut obj, TextEdit::AddAnimator, 1.0);
		let id = document(&obj).animators[0].id;

		animator_edit(
			&mut obj,
			id,
			TextAnimatorEdit::SetColorRgb {
				target: AnimatorColorTarget::Fill,
				rgb: [0.0, 0.5, 1.0],
			},
		);
		assert_eq!(animator(&obj, id).properties.fill_color, Some([0.0, 0.5, 1.0, 1.0]));
		animator_edit(
			&mut obj,
			id,
			TextAnimatorEdit::SetColorRgb {
				target: AnimatorColorTarget::Stroke,
				rgb: [1.0, 1.0, 0.0],
			},
		);
		assert_eq!(animator(&obj, id).properties.stroke_color, Some([1.0, 1.0, 0.0, 1.0]));

		// Keyed colors keep their base and get keys instead.
		animator_edit_at(
			&mut obj,
			id,
			TextAnimatorEdit::ToggleChannelGroupKey(AnimatorKeyGroup::FillColor),
			1.0,
		);
		animator_edit_at(
			&mut obj,
			id,
			TextAnimatorEdit::SetColorRgb {
				target: AnimatorColorTarget::Fill,
				rgb: [1.0, 0.0, 0.0],
			},
			2.0,
		);
		let current = animator(&obj, id);
		assert_eq!(current.properties.fill_color, Some([0.0, 0.5, 1.0, 1.0]));
		assert_eq!(current.value_at(AnimatorChannel::FillColor(0), 2.0), Some(1.0));
		assert_eq!(
			current.value_at(AnimatorChannel::FillColor(3), 2.0),
			Some(1.0),
			"alpha is kept"
		);

		// Non-finite channels are ignored.
		animator_edit(
			&mut obj,
			id,
			TextAnimatorEdit::SetColorRgb {
				target: AnimatorColorTarget::Stroke,
				rgb: [f32::NAN; 3],
			},
		);
		assert_eq!(animator(&obj, id).properties.stroke_color, Some([1.0, 1.0, 0.0, 1.0]));
	}

	/// Recoloring an animator color writes RGB only: animated and static alpha are kept, no
	/// alpha key is added, and RGB is clamped to `0..=1`.
	#[test]
	fn animator_color_edits_keep_animated_alpha() {
		let mut obj = text_layer();
		text_edit_at(&mut obj, TextEdit::AddAnimator, 1.0);
		let id = document(&obj).animators[0].id;
		let alpha = AnimatorChannel::FillColor(3);

		// A disabled color starts from the default alpha, clamped RGB, no keys.
		animator_edit(
			&mut obj,
			id,
			TextAnimatorEdit::SetColorRgb {
				target: AnimatorColorTarget::Stroke,
				rgb: [-1.0, 2.0, 0.5],
			},
		);
		assert_eq!(animator(&obj, id).properties.stroke_color, Some([0.0, 1.0, 0.5, 1.0]));
		assert!(
			animator(&obj, id)
				.properties
				.stroke_color_curves
				.iter()
				.all(|curve| curve.is_empty())
		);

		// Static alpha.
		animator_edit(
			&mut obj,
			id,
			TextAnimatorEdit::SetChannel {
				channel: alpha,
				value: 0.5,
			},
		);
		animator_edit(
			&mut obj,
			id,
			TextAnimatorEdit::SetColorRgb {
				target: AnimatorColorTarget::Fill,
				rgb: [0.2, 0.4, 0.6],
			},
		);
		assert_eq!(animator(&obj, id).properties.fill_color, Some([0.2, 0.4, 0.6, 0.5]));

		// Animated alpha: 0.5 at 1 s, 0.25 at 2 s.
		animator_edit_at(
			&mut obj,
			id,
			TextAnimatorEdit::ToggleChannelGroupKey(AnimatorKeyGroup::FillColor),
			1.0,
		);
		animator_edit_at(
			&mut obj,
			id,
			TextAnimatorEdit::SetChannel {
				channel: alpha,
				value: 0.25,
			},
			2.0,
		);
		for time in [1.5, 2.0, 3.0] {
			animator_edit_at(
				&mut obj,
				id,
				TextAnimatorEdit::SetColorRgb {
					target: AnimatorColorTarget::Fill,
					rgb: [1.0, 0.0, 0.0],
				},
				time,
			);
		}
		let current = animator(&obj, id);
		assert!(current.has_key_at(AnimatorChannel::FillColor(0), 3.0));
		assert!(!current.has_key_at(alpha, 1.5), "no alpha key from a recolor");
		assert!(!current.has_key_at(alpha, 3.0));
		assert_eq!(current.value_at(alpha, 1.0), Some(0.5));
		assert_eq!(current.value_at(alpha, 2.0), Some(0.25));
		assert_eq!(current.value_at(alpha, 3.0), Some(0.25));
	}

	/// Animator channel edits keep colors and opacity in `0..=1` and stroke widths
	/// non-negative, static or keyed; non-finite values are ignored.
	#[test]
	fn animator_channel_edits_are_clamped() {
		let mut obj = text_layer();
		text_edit_at(&mut obj, TextEdit::AddAnimator, 1.0);
		let id = document(&obj).animators[0].id;
		let set = |obj: &mut Instance, channel, value, time| {
			animator_edit_at(obj, id, TextAnimatorEdit::SetChannel { channel, value }, time);
		};

		set(&mut obj, AnimatorChannel::FillColor(0), 3.0, 1.0);
		set(&mut obj, AnimatorChannel::FillColor(1), -1.0, 1.0);
		set(&mut obj, AnimatorChannel::StrokeColor(3), 1.5, 1.0);
		set(&mut obj, AnimatorChannel::Opacity, 2.0, 1.0);
		set(&mut obj, AnimatorChannel::StrokeWidth, -4.0, 1.0);
		set(&mut obj, AnimatorChannel::PositionX, -40.0, 1.0);
		let properties = &animator(&obj, id).properties;
		assert_eq!(
			properties.fill_color.map(|color| [color[0], color[1]]),
			Some([1.0, 0.0])
		);
		assert_eq!(properties.stroke_color.map(|color| color[3]), Some(1.0));
		assert_eq!(properties.opacity, Some(1.0));
		assert_eq!(properties.stroke_width, Some(0.0));
		assert_eq!(properties.position[0], -40.0, "unbounded channels pass through");

		// Keyed channels get clamped keys.
		animator_edit_at(
			&mut obj,
			id,
			TextAnimatorEdit::ToggleChannelGroupKey(AnimatorKeyGroup::FillColor),
			1.0,
		);
		animator_edit_at(
			&mut obj,
			id,
			TextAnimatorEdit::ToggleChannelGroupKey(AnimatorKeyGroup::StrokeWidth),
			1.0,
		);
		set(&mut obj, AnimatorChannel::FillColor(2), 7.0, 2.0);
		set(&mut obj, AnimatorChannel::StrokeWidth, -3.0, 2.0);
		let current = animator(&obj, id);
		let key = |channel| {
			current
				.curve(channel)
				.and_then(|curve| curve.key_at(2.0))
				.map(|key| key.value)
		};
		assert_eq!(key(AnimatorChannel::FillColor(2)), Some(1.0));
		assert_eq!(key(AnimatorChannel::StrokeWidth), Some(0.0));

		set(&mut obj, AnimatorChannel::PositionY, f32::NAN, 1.0);
		assert_eq!(animator(&obj, id).properties.position[1], 0.0);
	}

	/// A negative width never reaches a keyed stroke width either.
	#[test]
	fn animated_stroke_widths_are_clamped() {
		let mut obj = text_layer();
		text_edit_at(&mut obj, TextEdit::AddStroke, 1.0);
		let id = document(&obj).appearance.strokes[0].id;
		let width = TextPropertyChannel::StrokeWidth(id);
		text_edit_at(
			&mut obj,
			TextEdit::TogglePropertyKey(TextPropertyKeyGroup::StrokeWidth(id)),
			1.0,
		);
		text_edit_at(&mut obj, TextEdit::SetStrokeWidth { id, width: -5.0 }, 2.0);
		let doc = document(&obj);
		let key = doc.animation.curve(width).and_then(|curve| curve.key_at(2.0));
		assert_eq!(key.map(|key| key.value), Some(0.0));
		// Halfway to the clamped key stays non-negative without relying on evaluation clamps.
		assert!(doc.animation.curve(width).unwrap().evaluate(4.0, 1.5) >= 0.0);
	}

	/// Content edits of a non-keyed layer replace only the changed range, so spans and manual
	/// kerning stay on their characters (multi-byte text included).
	#[test]
	fn set_text_keeps_spans_and_kerning_on_their_characters() {
		let mut obj = text_layer();
		let doc = document_mut(&mut obj);
		doc.text = "Hello 世界!".to_string();
		doc.spans.push(nade_typography::StyleSpan::new(
			6,
			12,
			nade_typography::CharacterStylePatch {
				font_weight: Some(700),
				..nade_typography::CharacterStylePatch::default()
			},
		));
		// Pairs "lo" and "界!" (a kerning override sits on the pair's first character).
		doc.kerning_overrides = vec![
			nade_typography::KerningOverride::new(3, 30.0),
			nade_typography::KerningOverride::new(9, -20.0),
		];
		let kerned = |doc: &TextDocument| -> Vec<(String, f32)> {
			doc.kerning_overrides
				.iter()
				.map(|kern| (doc.text[kern.byte_offset..].chars().take(2).collect(), kern.value))
				.collect()
		};
		let expected = vec![("lo".to_string(), 30.0), ("界!".to_string(), -20.0)];

		// "e" → "é" (one byte longer) before both.
		edit(&mut obj, TextEdit::SetText("Héllo 世界!".to_string()));
		let doc = document(&obj);
		assert_eq!(doc.text, "Héllo 世界!");
		assert_eq!(doc.spans.len(), 1);
		assert_eq!(&doc.text[doc.spans[0].start..doc.spans[0].end], "世界");
		assert_eq!(kerned(doc), expected);

		// Multi-byte text typed between the kerned pairs moves only what follows it.
		edit(&mut obj, TextEdit::SetText("Héllo, ünd 世界!".to_string()));
		let doc = document(&obj);
		assert_eq!(&doc.text[doc.spans[0].start..doc.spans[0].end], "世界");
		assert_eq!(kerned(doc), expected);
		assert_eq!(doc.kerning_at(doc.text.find('!').unwrap()), -20.0);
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

	// ---- Text style presets ------------------------------------------------------------

	/// A layer with content, a span, an animator and keyframes, to prove a preset only
	/// replaces the look.
	fn styled_text_layer() -> Instance {
		let mut obj = text_layer();
		let mut doc = document(&obj).clone();
		doc.text = "Hello 世界".to_string();
		doc.spans.push(nade_typography::StyleSpan::new(
			0,
			5,
			nade_typography::CharacterStylePatch {
				font_weight: Some(700),
				..nade_typography::CharacterStylePatch::default()
			},
		));
		doc.kerning_overrides
			.push(nade_typography::KerningOverride::new(1, -20.0));
		doc.animation.font_size.add_key(1.0, 24.0);
		doc.source_text.add_key(2.0, "Bye", Vec::new());
		doc.add_animator(nade_typography::TextAnimator::new(0, "Wiggle"));
		obj.set_content(InstanceContent::from_text_document(doc));
		obj
	}

	fn preset_dir(tag: &str) -> PathBuf {
		let dir = std::env::temp_dir().join(format!("nade_inspector_edit_preset_{tag}_{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap();
		dir
	}

	/// Applying a preset changes the look but never the content, spans or animation.
	#[test]
	fn apply_preset_keeps_content_spans_and_animation() {
		let mut obj = styled_text_layer();
		let before = document(&obj).clone();

		let preset = nade_typography::clean_subtitle_preset();
		let outcome = apply_layer_edit(
			&mut obj,
			InspectorMessage::Text(TextEdit::ApplyPreset(Box::new(preset.clone()))),
			&ctx(),
		);
		let after = document(&obj);
		assert_eq!(after.text, before.text);
		assert_eq!(after.spans, before.spans);
		assert_eq!(after.kerning_overrides, before.kerning_overrides);
		assert_eq!(after.animation, before.animation);
		assert_eq!(after.source_text.keys, before.source_text.keys);
		assert_eq!(after.animators, before.animators);
		assert_eq!(after.default_style.font_size, preset.default_style.font_size);
		assert_eq!(after.appearance, preset.appearance);
		assert_eq!(after.paragraph.alignment, TextAlign::Center);
		// The content still switches at its own keys.
		assert_eq!(after.evaluate(0.0).text, "Hello 世界");
		assert_eq!(after.evaluate(2.5).text, "Bye");

		let (icon, text) = outcome.toast.expect("toast");
		assert_eq!(icon, Icon::Sparkle);
		assert!(text.contains(&preset.name), "{text}");
		assert!(!outcome.presets_changed);
	}

	/// Saving writes the layer's look to the library; deleting removes that file again.
	#[test]
	fn save_and_delete_user_presets() {
		let dir = preset_dir("save_delete");
		let mut obj = styled_text_layer();
		document_mut(&mut obj).default_style.font_size = 88.0;
		let ctx = EditContext {
			preset_dir: Some(dir.clone()),
			..ctx()
		};

		let outcome = apply_layer_edit(
			&mut obj,
			InspectorMessage::Text(TextEdit::SaveUserPreset("My Look".to_string())),
			&ctx,
		);
		assert!(outcome.presets_changed);
		assert!(outcome.toast.is_some());
		assert_eq!(outcome.saved_user_preset.as_deref(), Some("My Look"));
		assert_eq!(outcome.deleted_user_preset, None);
		let file = dir.join("My Look.json");
		assert!(file.is_file());
		let saved = nade_typography::load_presets_from_dir(&dir);
		assert_eq!(saved.len(), 1);
		assert_eq!(saved[0].name, "My Look");
		assert_eq!(saved[0].default_style.font_size, 88.0);
		assert_eq!(saved[0].appearance, document(&obj).appearance.clone());

		// An unnamed preset and a built-in name are refused.
		let unnamed = apply_layer_edit(
			&mut obj,
			InspectorMessage::Text(TextEdit::SaveUserPreset("   ".to_string())),
			&ctx,
		);
		assert!(!unnamed.presets_changed);
		assert_eq!(unnamed.saved_user_preset, None);
		let builtin = apply_layer_edit(
			&mut obj,
			InspectorMessage::Text(TextEdit::SaveUserPreset(
				nade_typography::CLEAN_SUBTITLE_PRESET.to_string(),
			)),
			&ctx,
		);
		assert!(!builtin.presets_changed);
		assert_eq!(builtin.saved_user_preset, None, "a refused save selects nothing");
		assert_eq!(nade_typography::load_presets_from_dir(&dir).len(), 1);

		let deleted = apply_layer_edit(
			&mut obj,
			InspectorMessage::Text(TextEdit::DeleteUserPreset("My Look".to_string())),
			&ctx,
		);
		assert!(deleted.presets_changed);
		assert_eq!(deleted.deleted_user_preset.as_deref(), Some("My Look"));
		assert!(!file.exists());
		assert!(nade_typography::load_presets_from_dir(&dir).is_empty());

		// A built-in preset is never deletable, and neither is a missing user preset.
		for name in [nade_typography::CLEAN_SUBTITLE_PRESET, "Absent"] {
			let outcome = apply_layer_edit(
				&mut obj,
				InspectorMessage::Text(TextEdit::DeleteUserPreset(name.to_string())),
				&ctx,
			);
			assert!(!outcome.presets_changed);
			assert_eq!(outcome.deleted_user_preset, None);
			assert!(outcome.toast.is_some());
		}

		std::fs::remove_dir_all(&dir).unwrap();
	}

	// ---- Round 1 review fixes ------------------------------------------------------------

	fn size_patch(size: f32) -> CharacterStylePatch {
		CharacterStylePatch {
			font_size: Some(size),
			..CharacterStylePatch::default()
		}
	}

	/// A subtitle layer: blank base text and one cue key with styled words.
	fn cue_layer() -> Instance {
		let mut obj = text_layer();
		let doc = document_mut(&mut obj);
		doc.text.clear();
		doc.source_text.add_key(
			1.0,
			"Hello world",
			vec![
				nade_typography::StyleSpan::new(0, 5, size_patch(80.0)),
				nade_typography::StyleSpan::new(6, 11, size_patch(20.0)),
			],
		);
		obj
	}

	/// Editing a cue never writes the base text, so frames before the first cue stay blank.
	#[test]
	fn editing_a_cue_keeps_the_base_text_blank() {
		let mut obj = cue_layer();
		text_edit_at(&mut obj, TextEdit::SetText("Hello big world".to_string()), 1.0);
		let doc = document(&obj);
		assert_eq!(doc.text, "");
		assert_eq!(doc.evaluate(0.5).text, "");
		assert_eq!(doc.evaluate(1.0).text, "Hello big world");
		assert_eq!(doc.source_text.keys.len(), 1);
	}

	/// Cue spans follow their characters through an edit in the middle of the cue.
	#[test]
	fn editing_a_cue_keeps_its_style_spans() {
		let mut obj = cue_layer();
		text_edit_at(&mut obj, TextEdit::SetText("Hello big world".to_string()), 1.0);
		let evaluated = document(&obj).evaluate(1.0);
		assert_eq!(evaluated.style_at(0).font_size, 80.0);
		assert_eq!(evaluated.style_at(4).font_size, 80.0);
		assert_eq!(evaluated.style_at(7).font_size, 48.0, "inserted word is unstyled");
		assert_eq!(evaluated.style_at(10).font_size, 20.0);
		assert_eq!(evaluated.style_at(14).font_size, 20.0);

		// Deleting into a span shrinks it; the rest stays attached.
		text_edit_at(&mut obj, TextEdit::SetText("Help big world".to_string()), 1.0);
		let evaluated = document(&obj).evaluate(1.0);
		assert_eq!(evaluated.text, "Help big world");
		assert_eq!(evaluated.style_at(3).font_size, 80.0);
		assert_eq!(evaluated.style_at(9).font_size, 20.0);

		// Clearing and multi-byte text never panic.
		text_edit_at(&mut obj, TextEdit::SetText("世界 big world".to_string()), 1.0);
		text_edit_at(&mut obj, TextEdit::SetText(String::new()), 1.0);
		assert_eq!(document(&obj).evaluate(1.0).text, "");
		assert!(document(&obj).source_text.keys[0].spans.is_empty());
	}

	#[test]
	fn respan_handles_prefix_suffix_overlap() {
		let spans = vec![nade_typography::StyleSpan::new(0, 2, size_patch(10.0))];
		// "aa" -> "aaa": the common prefix and suffix overlap; the insert lands at the end.
		let out = respan_edited_text("aa", &spans, "aaa");
		assert_eq!(out.len(), 1);
		assert_eq!((out[0].start, out[0].end), (0, 3));
		let out = respan_edited_text("aaa", &[nade_typography::StyleSpan::new(1, 3, size_patch(10.0))], "aa");
		assert_eq!((out[0].start, out[0].end), (1, 2));
		assert!(respan_edited_text("é", &spans, "ë").len() <= 1);
	}

	/// The first key of an unset axis starts at its real coordinate.
	#[test]
	fn unset_axis_keys_start_at_the_axis_default() {
		let width = VariableAxisInfo {
			tag: FontTag::WIDTH,
			name: "Width".to_string(),
			min_value: 50.0,
			default_value: 100.0,
			max_value: 200.0,
			hidden: false,
		};
		let mut doc = TextDocument::new("A");
		doc.default_style.font.weight = 600;
		seed_unset_axis(&mut doc, FontTag::WIDTH, std::slice::from_ref(&width));
		assert_eq!(doc.default_style.font.variation(FontTag::WIDTH), Some(100.0));
		seed_unset_axis(&mut doc, FontTag::WEIGHT, &[]);
		assert_eq!(doc.default_style.font.variation(FontTag::WEIGHT), Some(600.0));

		// Set or animated axes are left alone; unknown axes too.
		doc.default_style.font.set_variation(FontTag::WIDTH, 150.0);
		seed_unset_axis(&mut doc, FontTag::WIDTH, std::slice::from_ref(&width));
		assert_eq!(doc.default_style.font.variation(FontTag::WIDTH), Some(150.0));
		let slant = FontTag::SLANT;
		seed_unset_axis(&mut doc, slant, &[]);
		assert_eq!(doc.default_style.font.variation(slant), None);

		let (_, text) = property_key_toast(&mut doc, TextPropertyKeyGroup::Variation(FontTag::WIDTH), 1.0, 30.0);
		assert!(text.starts_with("Keyed"), "{text}");
		assert_eq!(
			doc.property_at(TextPropertyChannel::Variation(FontTag::WIDTH), 1.0),
			Some(150.0)
		);
	}

	/// Non-finite input never keys an animated channel.
	#[test]
	fn non_finite_values_never_key_animated_channels() {
		let mut obj = text_layer();
		text_edit_at(
			&mut obj,
			TextEdit::TogglePropertyKey(TextPropertyKeyGroup::FontSize),
			1.0,
		);
		for value in [f32::NAN, f32::INFINITY] {
			text_edit_at(&mut obj, TextEdit::SetFontSize(value), 2.0);
			text_edit_at(&mut obj, TextEdit::SetTracking(value), 2.0);
		}
		let doc = document(&obj);
		let curve = doc.animation.curve(TextPropertyChannel::FontSize).unwrap();
		assert_eq!(curve.keys().len(), 1);
		assert!(!doc.has_property_key_at(TextPropertyChannel::FontSize, 2.0));
		assert!(doc.property_at(TextPropertyChannel::FontSize, 2.0).unwrap().is_finite());
	}

	/// A selection without its own color starts from the fill shown at the playhead.
	#[test]
	fn selection_fill_starts_from_the_animated_fill() {
		let mut obj = selected_text_layer();
		let doc = document_mut(&mut obj);
		for channel in TextPropertyChannel::FILL_COLOR {
			doc.toggle_property_key(channel, 0.0);
		}
		doc.set_property_at(TextPropertyChannel::FillColor(0), 2.0, 0.0);
		doc.set_property_at(TextPropertyChannel::FillColor(1), 2.0, 0.5);
		let ctx = EditContext {
			time: 2.0,
			..selection_ctx()
		};
		apply_layer_edit(
			&mut obj,
			InspectorMessage::SetFillChannel { index: 2, value: 0.25 },
			&ctx,
		);
		assert_eq!(style_of(&obj, 0).fill_color, Some([0.0, 0.5, 0.25, 1.0]));
	}

	fn effect_ctx(target: EffectTarget, selection: Option<Range<usize>>) -> EditContext {
		EditContext {
			effect_target: target,
			text_selection: selection,
			..ctx()
		}
	}

	/// Without a selection a text target edits the whole text's effects, never the layer's.
	#[test]
	fn text_targets_edit_the_whole_text_without_a_selection() {
		let mut obj = text_layer();
		let glyph = effect_ctx(EffectTarget::Glyph, None);
		let outcome = apply_layer_edit(&mut obj, InspectorMessage::AddEffect(EffectKind::Glow), &glyph);
		let id = outcome.added_effect.expect("added");
		assert!(obj.effects.is_empty());
		let style = &document(&obj).default_style;
		assert_eq!(style.effects.get(id).map(|effect| effect.kind), Some(EffectKind::Glow));
		assert_eq!(style.effect_scope, TextEffectScope::Glyph);
		assert!(document(&obj).spans.is_empty());

		// The layer target still edits the layer.
		apply_layer_edit(&mut obj, InspectorMessage::AddEffect(EffectKind::Invert), &ctx());
		assert_eq!(obj.effects.len(), 1);
		assert_eq!(document(&obj).default_style.effects.len(), 1);
	}

	/// With a selection the text target writes the stack over it as a span.
	#[test]
	fn text_targets_edit_the_selection_as_a_span() {
		let mut obj = text_layer();
		document_mut(&mut obj).text = "Hello world".into();
		let span = effect_ctx(EffectTarget::TextSpan, Some(6..11));
		let id = apply_layer_edit(&mut obj, InspectorMessage::AddEffect(EffectKind::GaussianBlur), &span)
			.added_effect
			.unwrap();
		apply_layer_edit(
			&mut obj,
			InspectorMessage::Effect {
				id,
				edit: EffectEdit::SetValue { slot: 0, value: 12.0 },
			},
			&span,
		);
		let text = document(&obj);
		assert!(text.default_style.effects.is_empty());
		assert!(text.effects_at(0).is_empty());
		assert_eq!(text.effects_at(6).get(id).unwrap().value_at(0, 0.0), 12.0);
		assert_eq!(text.effect_scope_at(6), TextEffectScope::Span);
		assert!(text.spans.iter().all(|span| span.start >= 6 && span.end <= 11));
		assert_eq!(EffectTarget::TextSpan.stack(&obj, Some(6..11)).len(), 1);
		assert!(EffectTarget::Layer.stack(&obj, Some(6..11)).is_empty());

		// Navigation edits that change nothing leave the spans alone.
		let spans = document(&obj).spans.clone();
		apply_layer_edit(
			&mut obj,
			InspectorMessage::Effect {
				id,
				edit: EffectEdit::ToggleExpanded,
			},
			&span,
		);
		assert_eq!(document(&obj).spans, spans);

		apply_layer_edit(&mut obj, InspectorMessage::RemoveAllEffects, &span);
		assert!(document(&obj).effects_at(6).is_empty());
	}

	/// Text effects are static: keying them is refused with a toast.
	#[test]
	fn text_effects_cannot_be_keyed_yet() {
		let mut obj = text_layer();
		let text = effect_ctx(EffectTarget::TextSpan, None);
		let id = apply_layer_edit(&mut obj, InspectorMessage::AddEffect(EffectKind::Glow), &text)
			.added_effect
			.unwrap();
		let outcome = apply_layer_edit(
			&mut obj,
			InspectorMessage::Effect {
				id,
				edit: EffectEdit::ToggleKey { param: 0 },
			},
			&text,
		);
		assert!(outcome.toast.is_some());
		assert!(!document(&obj).default_style.effects.get(id).unwrap().is_animated(0));
	}

	/// Layers without text always edit their own stack.
	#[test]
	fn text_targets_fall_back_to_the_layer_elsewhere() {
		let mut obj = layer();
		obj.set_content(InstanceContent::Solid {
			width: 100.0,
			height: 100.0,
			color: [1.0; 4],
		});
		apply_layer_edit(
			&mut obj,
			InspectorMessage::AddEffect(EffectKind::Tint),
			&effect_ctx(EffectTarget::Glyph, Some(0..2)),
		);
		assert_eq!(obj.effects.len(), 1);
		assert!(!EffectTarget::Glyph.targets_text(&obj));
	}
}
