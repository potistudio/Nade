//! Layer edits from the inspector: applied to the selected instance with
//! the panel's context, reporting what the shell should do next.

use crate::fonts::closest_variant;
use crate::message::{EffectEdit, InspectorMessage, PropertyGroup, TextEdit};
use nade_constants::icons::Icon;
use nade_domain::{Instance, InstanceContent, LayerEffect, TransformProperty};
use nade_typography::{
	BoxMode, FontCatalog, FontTag, LineHeightMode, MAX_FONT_WEIGHT, MIN_FONT_WEIGHT, OverflowMode, TextDocument,
	VariableAxisInfo,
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
				edit_text(document, edit, FontCatalog::global());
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

/// Applies a Text section edit to the layer's default style / paragraph settings.
///
/// Numeric input is clamped (size ≥ 1 px, line height ≥ 0.1× / 1 px, weight 100..=900,
/// axis coordinates to the axis range); non-finite values are ignored.
fn edit_text(document: &mut TextDocument, edit: TextEdit, catalog: &FontCatalog) {
	let style = &mut document.default_style;
	match edit {
		TextEdit::SetText(text) => document.text = text,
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
		TextEdit::SetAutoTateChuYokoDigits(digits) => {
			document.paragraph.auto_tate_chu_yoko_digits = digits.min(MAX_AUTO_TCY_DIGITS);
		}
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
		// パネル内 UI の状態（InspectorUi が処理済み）
		TextEdit::EditorAction(_) | TextEdit::SetFontSearch(_) => {}
	}
}

fn clamp_to_axis(value: f32, axis: &VariableAxisInfo) -> f32 {
	value.clamp(axis.min_value, axis.max_value)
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
		BlockAlign, BoxMode, LineBreakMode, OverflowMode, TextAlign, TextOrientation, TextTransform, WritingMode,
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

		edit_text(&mut document, TextEdit::SetFontFamily("inter".to_string()), &catalog);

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
}
