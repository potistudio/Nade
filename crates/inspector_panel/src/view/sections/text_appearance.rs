//! Text appearance rows: fill (solid, linear and radial gradients), the multi-stroke stack,
//! paint order, the background box (座布団) and underline / strikethrough.
//!
//! Every control is one [`ROW_HEIGHT`](crate::view::ROW_HEIGHT) line tall (16 px of content
//! plus its vertical padding); color wells get their own aligned row so nothing has to grow.

use iced::widget::{Space, button, column, container, row, tooltip};
use iced::{Alignment, Color, Element, Length};
use nade_constants::icons::{Icon, icon, icon_transformed};
use nade_constants::style::{
	ACCENT_BRIGHT_COLOR, AXIS_X_COLOR, AXIS_Y_COLOR, FONT_UI, SPACE_1, SPACE_2, SPACE_3, TEXT_MUTED_COLOR,
	TEXT_PRIMARY_COLOR, TEXT_SECONDARY_COLOR,
};
use nade_constants::widgets::{self, button_body_center, ui_label};
use nade_typography::{
	BackgroundScope, ColorFontInfo, ColorGlyphPaint, FillStyle, FontCatalog, GradientScope, GradientStop, PaintOrder,
	StrokeJoin, StrokePosition, TextAppearance, TextBackground, TextDecoration, TextDocument, TextLayoutCache,
	TextPropertyChannel, TextStroke,
};

use crate::draggable_number::{KeyState, number_field};
use crate::state::InspectorUi;
use crate::view::ROW_HEIGHT;
use crate::view::labelled;
use crate::view::sections::effect_block::small_button;
use crate::view::sections::fill::{
	SWATCH_WIDTH, alpha_field, color_rows, color_swatch, color_wells, keyed_alpha_field, wells_row,
};
use crate::view::sections::text::{
	fill_segment, group_key_state, property_key_cluster, segment, shows_key_cluster, toggle_button,
};
use crate::{FillKind, InspectorMessage, TextEdit, TextPropertyKeyGroup};

/// Width of a gradient stop offset field.
const OFFSET_FIELD_WIDTH: f32 = 52.0;
/// Width of the stroke width field in a card header.
const STROKE_WIDTH_FIELD_WIDTH: f32 = 62.0;
/// Smallest number of stops a gradient can be trimmed to.
const MIN_GRADIENT_STOPS: usize = 2;
/// Palette colors shown on one line.
const PALETTE_SWATCHES_PER_ROW: usize = 6;
/// Background box padding sides: top, right, bottom, left.
const PADDING_SIDES: [&str; 4] = ["T", "R", "B", "L"];

fn msg(edit: TextEdit) -> InspectorMessage {
	InspectorMessage::Text(edit)
}

/// Appearance groups of the Text section: fill, strokes, background box and decorations.
///
/// `decoration` is the decoration shown (the default style's, or the selection's);
/// `selected_fill` the solid color of the selected text, shown instead of the layer's solid
/// fill while text is selected.
pub(crate) fn appearance_groups<'a>(
	document: &'a TextDocument,
	decoration: &TextDecoration,
	selected_fill: Option<[f32; 4]>,
	ui: &'a InspectorUi,
	time: f32,
	keyed: bool,
) -> Vec<Vec<Element<'a, InspectorMessage>>> {
	let appearance = &document.appearance;
	let mut fill = fill_mode_rows(appearance);
	match (selected_fill, &appearance.fill) {
		(Some(color), FillStyle::Solid(_)) => fill.extend(color_rows("Color", color, ui, None, KeyState::Static)),
		_ => fill.extend(fill_detail_rows(document, time, keyed, ui)),
	}

	let mut strokes = Vec::new();
	if !appearance.strokes.is_empty() {
		strokes.push(paint_order_row(appearance));
	}
	strokes.push(stroke_header());
	strokes.extend(
		appearance
			.strokes
			.iter()
			.enumerate()
			.map(|(index, stroke)| stroke_card(document, stroke, index, appearance.strokes.len(), time, keyed)),
	);

	vec![
		fill,
		strokes,
		background_rows(&appearance.background),
		vec![decoration_row(decoration)],
	]
}

// ---------------------------------------------------------------------------
// Fill
// ---------------------------------------------------------------------------

fn fill_mode_rows<'a>(appearance: &TextAppearance) -> Vec<Element<'a, InspectorMessage>> {
	let kind = FillKind::of(&appearance.fill);
	let modes = row(FillKind::ALL.into_iter().map(|choice| {
		fill_segment(
			choice.label(),
			kind == choice,
			msg(TextEdit::SetFillKind(choice)),
			choice.tip(),
		)
	}))
	.spacing(SPACE_1);
	vec![labelled("Fill", modes.into())]
}

fn fill_detail_rows<'a>(
	document: &'a TextDocument,
	time: f32,
	keyed: bool,
	ui: &'a InspectorUi,
) -> Vec<Element<'a, InspectorMessage>> {
	let appearance = &document.appearance;
	match &appearance.fill {
		FillStyle::Solid(_) => {
			let color =
				TextPropertyChannel::FILL_COLOR.map(|channel| document.property_at(channel, time).unwrap_or(1.0));
			let group = TextPropertyKeyGroup::FillColor;
			let keys = shows_key_cluster(group, keyed).then(|| property_key_cluster(document, group, time));
			color_rows("Color", color, ui, keys, group_key_state(document, group, time))
		}
		FillStyle::LinearGradient {
			angle_deg,
			stops,
			scope,
		} => gradient_rows(GradientGeometry::Linear { angle_deg: *angle_deg }, *scope, stops),
		FillStyle::RadialGradient {
			center,
			radius,
			stops,
			scope,
		} => gradient_rows(
			GradientGeometry::Radial {
				center: *center,
				radius: *radius,
			},
			*scope,
			stops,
		),
	}
}

/// Where a gradient is anchored: the only difference between the two gradient kinds.
enum GradientGeometry {
	Linear { angle_deg: f32 },
	Radial { center: [f32; 2], radius: f32 },
}

fn gradient_rows<'a>(
	geometry: GradientGeometry,
	scope: GradientScope,
	stops: &'a [GradientStop],
) -> Vec<Element<'a, InspectorMessage>> {
	let scope_row = row![
		fill_segment(
			"Block",
			scope == GradientScope::Block,
			msg(TextEdit::SetGradientScope(GradientScope::Block)),
			"Stretch across the whole text block",
		),
		fill_segment(
			"Line",
			scope == GradientScope::PerLine,
			msg(TextEdit::SetGradientScope(GradientScope::PerLine)),
			"Repeat the gradient on every line",
		),
		fill_segment(
			"Glyph",
			scope == GradientScope::PerGlyph,
			msg(TextEdit::SetGradientScope(GradientScope::PerGlyph)),
			"Repeat the gradient on every glyph",
		),
	]
	.spacing(SPACE_1);

	let mut rows = vec![labelled("Scope", scope_row.into())];
	match geometry {
		GradientGeometry::Linear { angle_deg } => {
			let angle = number_field(angle_deg, |value| msg(TextEdit::SetGradientAngle(value)))
				.default_value(0.0)
				.suffix("°")
				.step(1.0)
				.precision(0);
			rows.push(labelled("Angle", angle.into()));
		}
		GradientGeometry::Radial { center, radius } => {
			let position = row![
				number_field(center[0], move |value| {
					msg(TextEdit::SetGradientCenter { x: value, y: center[1] })
				})
				.prefix("X", AXIS_X_COLOR)
				.default_value(0.5)
				.step(0.01)
				.precision(2),
				number_field(center[1], move |value| {
					msg(TextEdit::SetGradientCenter { x: center[0], y: value })
				})
				.prefix("Y", AXIS_Y_COLOR)
				.default_value(0.5)
				.step(0.01)
				.precision(2),
			]
			.spacing(SPACE_1);
			let radius = number_field(radius, |value| msg(TextEdit::SetGradientRadius(value)))
				.default_value(0.5)
				.step(0.01)
				.precision(2);
			rows.push(labelled("Center", position.into()));
			rows.push(labelled("Radius", radius.into()));
		}
	}
	rows.extend(stop_rows(stops));
	rows
}

fn stop_rows<'a>(stops: &'a [GradientStop]) -> Vec<Element<'a, InspectorMessage>> {
	let header = row![
		ui_label(
			format!("{} stop{}", stops.len(), if stops.len() == 1 { "" } else { "s" }),
			FONT_UI,
		)
		.color(TEXT_MUTED_COLOR),
		Space::new().width(Length::Fill),
		add_stop_button(),
	]
	.align_y(Alignment::Center);

	let rows = stops
		.iter()
		.enumerate()
		.flat_map(|(index, stop)| stop_card(index, stop, stops.len()))
		.collect::<Vec<_>>();
	let body = container(column(rows).spacing(SPACE_1))
		.padding([SPACE_1, SPACE_2])
		.width(Length::Fill)
		.style(widgets::well);

	vec![labelled("Stops", header.into()), body.into()]
}

/// One gradient stop: swatch, alpha, offset, its color wells and a remove button.
fn stop_card<'a>(index: usize, stop: &GradientStop, count: usize) -> Vec<Element<'a, InspectorMessage>> {
	let color = stop.color;
	let alpha = alpha_field(color[3], move |value| {
		msg(TextEdit::SetGradientStopColor {
			index,
			color: [color[0], color[1], color[2], value],
		})
	});
	let offset = number_field(stop.offset, move |value| {
		msg(TextEdit::SetGradientStopOffset { index, offset: value })
	})
	.default_value(0.0)
	.scale(100.0)
	.suffix("%")
	.step(0.005)
	.precision(0)
	.width(OFFSET_FIELD_WIDTH);
	let remove = small_button(
		icon(Icon::Minus, 10.0, TEXT_SECONDARY_COLOR),
		"Remove Stop",
		(count > MIN_GRADIENT_STOPS).then_some(msg(TextEdit::RemoveGradientStop(index))),
	);

	vec![
		row![
			color_swatch(color),
			alpha,
			offset,
			Space::new().width(Length::Fill),
			remove
		]
		.spacing(SPACE_1)
		.align_y(Alignment::Center)
		.into(),
		row![
			Space::new().width(SWATCH_WIDTH + SPACE_1),
			color_wells(color, move |rgb| {
				msg(TextEdit::SetGradientStopColor {
					index,
					color: [rgb[0], rgb[1], rgb[2], color[3]],
				})
			})
		]
		.into(),
	]
}

fn add_stop_button<'a>() -> Element<'a, InspectorMessage> {
	widgets::tip(
		button(button_body_center(
			row![
				icon(Icon::Plus, 9.0, TEXT_SECONDARY_COLOR),
				ui_label("Add", FONT_UI).color(TEXT_SECONDARY_COLOR),
			]
			.spacing(SPACE_1)
			.align_y(Alignment::Center),
		))
		.padding([0.0, SPACE_3])
		.height(ROW_HEIGHT)
		.style(widgets::button_ghost)
		.on_press(msg(TextEdit::AddGradientStop)),
		"Add a stop in the widest gap",
		tooltip::Position::Left,
	)
}

// ---------------------------------------------------------------------------
// Color glyphs
// ---------------------------------------------------------------------------

/// Colors the shown text brings along, `None` for ordinary text.
pub(crate) fn color_font_info(document: &TextDocument, time: f32) -> Option<ColorFontInfo> {
	let evaluated = document.evaluate(time);
	let layout = TextLayoutCache::global().get_or_layout(&evaluated, FontCatalog::global());
	ColorFontInfo::of(&layout, &evaluated.appearance.color_glyphs)
}

/// How the fill applies to color glyphs, the palette and the replaced palette colors.
pub(crate) fn color_glyph_rows<'a>(
	document: &TextDocument,
	info: &ColorFontInfo,
	time: f32,
) -> Vec<Element<'a, InspectorMessage>> {
	let style = &document.appearance.color_glyphs;
	let modes = row(
		[ColorGlyphPaint::Font, ColorGlyphPaint::Multiply, ColorGlyphPaint::Fill]
			.into_iter()
			.map(|choice| {
				let (label, tip) = color_paint_label(choice);
				fill_segment(
					label,
					style.paint == choice,
					msg(TextEdit::SetColorGlyphPaint(choice)),
					tip,
				)
			}),
	)
	.spacing(SPACE_1);
	let mut rows = vec![labelled("Emoji", modes.into())];
	// The fill alone hides every color of the font.
	if style.paint == ColorGlyphPaint::Fill {
		return rows;
	}
	if info.palettes > 1 {
		let group = TextPropertyKeyGroup::Palette;
		let last = f32::from(info.palettes - 1);
		let shown = document.property_at(TextPropertyChannel::Palette, time).unwrap_or(0.0);
		let palette = number_field(shown.min(last), move |value| {
			msg(TextEdit::SetPalette(value.clamp(0.0, last)))
		})
		.default_value(0.0)
		.step(0.05)
		.precision(2)
		.key_state(group_key_state(document, group, time));
		rows.push(key_row(document, group, time, true, "Palette", palette.into()));
	}
	let free: Vec<(u16, [f32; 4])> = info
		.entries
		.iter()
		.copied()
		.filter(|(entry, _)| style.override_of(*entry).is_none())
		.collect();
	for (line, entries) in free.chunks(PALETTE_SWATCHES_PER_ROW).enumerate() {
		let swatches = row(entries.iter().map(|(entry, color)| palette_swatch(*entry, *color))).spacing(SPACE_1);
		rows.push(labelled(if line == 0 { "Colors" } else { "" }, swatches.into()));
	}
	// Overrides of colors the text does not use (any more) stay listed, to be removed.
	for over in &style.overrides {
		rows.extend(palette_color_rows(document, over.entry, over.color, time));
	}
	rows
}

/// A color of the font: pressing it replaces it, starting from the color it has.
fn palette_swatch<'a>(entry: u16, color: [f32; 4]) -> Element<'a, InspectorMessage> {
	widgets::tip(
		button(color_swatch(color))
			.padding(0)
			.style(widgets::button_ghost)
			.on_press(msg(TextEdit::SetPaletteColor { entry, color })),
		"Replace This Color",
		tooltip::Position::Top,
	)
}

/// A replaced palette color: swatch, opacity and remove button, then the color wells.
fn palette_color_rows<'a>(
	document: &TextDocument,
	entry: u16,
	base: [f32; 4],
	time: f32,
) -> [Element<'a, InspectorMessage>; 2] {
	let group = TextPropertyKeyGroup::PaletteColor(entry);
	let mut color = base;
	for (value, channel) in color.iter_mut().zip(TextPropertyChannel::palette_color(entry)) {
		*value = document.property_at(channel, time).unwrap_or(*value);
	}
	let controls = row![
		color_swatch(color),
		keyed_alpha_field(color[3], group_key_state(document, group, time), move |value| {
			msg(TextEdit::SetPaletteColor {
				entry,
				color: [color[0], color[1], color[2], value],
			})
		}),
		Space::new().width(Length::Fill),
		small_button(
			icon(Icon::Close, 10.0, TEXT_SECONDARY_COLOR),
			"Use the Font's Color",
			Some(msg(TextEdit::RemovePaletteColor(entry))),
		),
	]
	.spacing(SPACE_1)
	.align_y(Alignment::Center);
	let keys = property_key_cluster(document, group, time);
	[
		crate::view::keyed(keys, format!("Color {entry}"), controls.into()),
		wells_row(color, move |rgb| {
			msg(TextEdit::SetPaletteColor {
				entry,
				color: [rgb[0], rgb[1], rgb[2], color[3]],
			})
		}),
	]
}

fn color_paint_label(paint: ColorGlyphPaint) -> (&'static str, &'static str) {
	match paint {
		ColorGlyphPaint::Font => ("Original", "Emoji and color fonts keep their own colors"),
		ColorGlyphPaint::Multiply => ("Tint", "Multiply the font's colors by the fill"),
		ColorGlyphPaint::Fill => ("Fill", "Paint the whole shape with the fill"),
	}
}

// ---------------------------------------------------------------------------
// Paint order and strokes
// ---------------------------------------------------------------------------

fn paint_order_row<'a>(appearance: &TextAppearance) -> Element<'a, InspectorMessage> {
	let order = appearance.paint_order;
	let order_row = row![
		fill_segment(
			"Fill Over",
			order == PaintOrder::FillOverStroke,
			msg(TextEdit::SetPaintOrder(PaintOrder::FillOverStroke)),
			"Strokes sit behind the fill",
		),
		fill_segment(
			"Stroke Over",
			order == PaintOrder::StrokeOverFill,
			msg(TextEdit::SetPaintOrder(PaintOrder::StrokeOverFill)),
			"Strokes are drawn on top of the fill",
		),
	]
	.spacing(SPACE_1);
	labelled("Order", order_row.into())
}

fn stroke_header<'a>() -> Element<'a, InspectorMessage> {
	let add = widgets::tip(
		button(button_body_center(
			row![
				icon(Icon::Plus, 10.0, TEXT_SECONDARY_COLOR),
				ui_label("Add Stroke", FONT_UI).color(TEXT_SECONDARY_COLOR),
			]
			.spacing(SPACE_1)
			.align_y(Alignment::Center),
		))
		.padding([0.0, SPACE_3])
		.width(Length::Fill)
		.height(ROW_HEIGHT)
		.style(widgets::button_ghost)
		.on_press(msg(TextEdit::AddStroke)),
		"Add a stroke to the stack",
		tooltip::Position::Left,
	);
	labelled("Strokes", add)
}

/// One stroke of the stack: header (switch, name, order, remove), the keyframeable width and
/// color rows (evaluated at `time`; key clusters when `keyed`), the color wells on their own
/// aligned row, and the shape / offset rows.
fn stroke_card<'a>(
	document: &TextDocument,
	stroke: &'a TextStroke,
	index: usize,
	count: usize,
	time: f32,
	keyed: bool,
) -> Element<'a, InspectorMessage> {
	let id = stroke.id;
	let enabled = stroke.enabled;
	let (width_value, color) = stroke_values(document, stroke, time);

	let switch = widgets::tip(
		button(button_body_center(icon(
			Icon::Check,
			11.0,
			if enabled { ACCENT_BRIGHT_COLOR } else { TEXT_MUTED_COLOR },
		)))
		.padding(0)
		.width(20)
		.height(ROW_HEIGHT)
		.style(widgets::button_toggle(enabled))
		.on_press(msg(TextEdit::ToggleStrokeEnabled(id))),
		if enabled { "Turn Stroke Off" } else { "Turn Stroke On" },
		tooltip::Position::Left,
	);

	let label = ui_label(format!("Stroke {}", index + 1), FONT_UI).color(if enabled {
		TEXT_PRIMARY_COLOR
	} else {
		TEXT_MUTED_COLOR
	});

	let width = number_field(width_value, move |value| {
		msg(TextEdit::SetStrokeWidth { id, width: value })
	})
	.default_value(TextStroke::default().width)
	.suffix(" px")
	.step(0.25)
	.precision(1)
	.width(STROKE_WIDTH_FIELD_WIDTH)
	.key_state(group_key_state(document, TextPropertyKeyGroup::StrokeWidth(id), time));

	let header = row![
		switch,
		label,
		Space::new().width(Length::Fill),
		move_button(id, true, index > 0),
		move_button(id, false, index + 1 < count),
		small_button(
			icon(Icon::Close, 10.0, TEXT_SECONDARY_COLOR),
			"Remove Stroke",
			Some(msg(TextEdit::RemoveStroke(id))),
		),
	]
	.spacing(SPACE_1)
	.align_y(Alignment::Center);

	let width_row = key_row(
		document,
		TextPropertyKeyGroup::StrokeWidth(id),
		time,
		keyed,
		"Width",
		row![width, Space::new().width(Length::Fill)]
			.align_y(Alignment::Center)
			.into(),
	);
	let color_row = key_row(
		document,
		TextPropertyKeyGroup::StrokeColor(id),
		time,
		keyed,
		"Color",
		row![
			color_swatch(color),
			keyed_alpha_field(
				color[3],
				group_key_state(document, TextPropertyKeyGroup::StrokeColor(id), time),
				move |value| msg(TextEdit::SetStrokeColor {
					id,
					color: [color[0], color[1], color[2], value],
				}),
			),
			Space::new().width(Length::Fill),
		]
		.spacing(SPACE_1)
		.align_y(Alignment::Center)
		.into(),
	);
	let wells = wells_row(color, move |rgb| {
		msg(TextEdit::SetStrokeColor {
			id,
			color: [rgb[0], rgb[1], rgb[2], color[3]],
		})
	});

	let position = row![
		segment(
			"Outside",
			stroke.position == StrokePosition::Outside,
			msg(TextEdit::SetStrokePosition {
				id,
				position: StrokePosition::Outside,
			}),
			"The full width lies outside the glyph",
		),
		segment(
			"Center",
			stroke.position == StrokePosition::Center,
			msg(TextEdit::SetStrokePosition {
				id,
				position: StrokePosition::Center,
			}),
			"Half inside, half outside the glyph",
		),
	]
	.spacing(SPACE_1);
	let join = row([StrokeJoin::Round, StrokeJoin::Miter, StrokeJoin::Bevel]
		.into_iter()
		.map(|choice| {
			let (label, tip) = join_label(choice);
			segment(
				label,
				stroke.join == choice,
				msg(TextEdit::SetStrokeJoin { id, join: choice }),
				tip,
			)
		}))
	.spacing(SPACE_1);
	let shape_row = row![position, Space::new().width(Length::Fill), join]
		.spacing(SPACE_1)
		.align_y(Alignment::Center);

	let offset = row![
		number_field(stroke.offset[0], move |value| msg(TextEdit::SetStrokeOffset {
			id,
			x: value,
			y: stroke.offset[1],
		}))
		.prefix("X", AXIS_X_COLOR)
		.default_value(0.0)
		.suffix(" px")
		.step(0.5)
		.precision(1),
		number_field(stroke.offset[1], move |value| msg(TextEdit::SetStrokeOffset {
			id,
			x: stroke.offset[0],
			y: value,
		}))
		.prefix("Y", AXIS_Y_COLOR)
		.default_value(0.0)
		.suffix(" px")
		.step(0.5)
		.precision(1),
	]
	.spacing(SPACE_1);
	let mut detail = row![offset].spacing(SPACE_1).align_y(Alignment::Center);
	if stroke.join == StrokeJoin::Miter {
		detail = detail.push(
			number_field(stroke.miter_limit, move |value| {
				msg(TextEdit::SetStrokeMiterLimit { id, limit: value })
			})
			.prefix("M", TEXT_MUTED_COLOR)
			.default_value(TextStroke::default().miter_limit)
			.step(0.1)
			.precision(1)
			.width(72),
		);
	}

	let mut content = column![header].spacing(SPACE_1);
	content = content.push(width_row);
	content = content.push(color_row);
	content = content.push(wells);
	content = content.push(shape_row);
	content = content.push(detail);
	container(content)
		.padding([SPACE_1, SPACE_2])
		.width(Length::Fill)
		.style(widgets::well)
		.into()
}

/// Width and RGBA of `stroke` at `time` (keys over the static values).
fn stroke_values(document: &TextDocument, stroke: &TextStroke, time: f32) -> (f32, [f32; 4]) {
	let width = document
		.property_at(TextPropertyChannel::StrokeWidth(stroke.id), time)
		.unwrap_or(stroke.width);
	let mut color = stroke.color;
	for (component, channel) in TextPropertyChannel::stroke_color(stroke.id).into_iter().enumerate() {
		if let Some(value) = document.property_at(channel, time) {
			color[component] = value;
		}
	}
	(width, color)
}

/// A labelled row with `group`'s key cluster in front when `keyed` (an empty gap otherwise).
fn key_row<'a>(
	document: &TextDocument,
	group: TextPropertyKeyGroup,
	time: f32,
	keyed: bool,
	label: &'a str,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	if shows_key_cluster(group, keyed) {
		crate::view::keyed(property_key_cluster(document, group, time), label, content)
	} else {
		labelled(label, content)
	}
}

/// Reorder arrow of a stroke card.
fn move_button<'a>(id: u32, up: bool, enabled: bool) -> Element<'a, InspectorMessage> {
	let color = if enabled {
		TEXT_SECONDARY_COLOR
	} else {
		Color {
			a: 0.3,
			..TEXT_MUTED_COLOR
		}
	};
	let rotation = if up {
		-std::f32::consts::FRAC_PI_2
	} else {
		std::f32::consts::FRAC_PI_2
	};
	small_button(
		icon_transformed(Icon::ChevronRight, 9.0, color, rotation, 1.0),
		if up { "Move Up" } else { "Move Down" },
		enabled.then_some(msg(TextEdit::MoveStroke { id, up })),
	)
}

fn join_label(join: StrokeJoin) -> (&'static str, &'static str) {
	match join {
		StrokeJoin::Round => ("Round", "Rounded corners"),
		StrokeJoin::Miter => ("Miter", "Sharp corners, capped by the miter limit"),
		StrokeJoin::Bevel => ("Bevel", "Cut off corners"),
	}
}

// ---------------------------------------------------------------------------
// Background box (座布団)
// ---------------------------------------------------------------------------

fn background_rows<'a>(background: &'a TextBackground) -> Vec<Element<'a, InspectorMessage>> {
	let enabled = background.enabled;
	let switch = toggle_button(
		if enabled { "On" } else { "Off" },
		enabled,
		msg(TextEdit::ToggleBackground),
		"Draw a box behind the text",
		Length::Shrink,
	);
	let mut rows = vec![labelled("Background", switch)];
	if !enabled {
		return rows;
	}

	let scope = row![
		fill_segment(
			"Block",
			background.scope == BackgroundScope::Block,
			msg(TextEdit::SetBackgroundScope(BackgroundScope::Block)),
			"One box around the whole text block",
		),
		fill_segment(
			"Line",
			background.scope == BackgroundScope::PerLine,
			msg(TextEdit::SetBackgroundScope(BackgroundScope::PerLine)),
			"One box per line",
		),
	]
	.spacing(SPACE_1);
	rows.push(labelled("Scope", scope.into()));

	let color = row![
		color_swatch(background.color),
		alpha_field(background.color[3], |value| {
			let [red, green, blue, _] = background.color;
			msg(TextEdit::SetBackgroundColor([red, green, blue, value]))
		}),
	]
	.spacing(SPACE_1)
	.align_y(Alignment::Center);
	rows.push(labelled("Color", color.into()));
	rows.push(wells_row(background.color, |rgb| {
		let alpha = background.color[3];
		msg(TextEdit::SetBackgroundColor([rgb[0], rgb[1], rgb[2], alpha]))
	}));

	let padding = row(PADDING_SIDES.into_iter().enumerate().map(|(index, label)| {
		number_field(background.padding[index], move |value| {
			msg(TextEdit::SetBackgroundPadding { index, value })
		})
		.prefix(label, TEXT_MUTED_COLOR)
		.default_value(TextBackground::default().padding[index])
		.suffix(" px")
		.step(0.5)
		.precision(1)
		.into()
	}))
	.spacing(SPACE_1);
	rows.push(labelled("Padding", padding.into()));

	let corner = number_field(background.corner_radius, |value| {
		msg(TextEdit::SetBackgroundCornerRadius(value))
	})
	.default_value(TextBackground::default().corner_radius)
	.suffix(" px")
	.step(0.5)
	.precision(1);
	rows.push(labelled("Corner", corner.into()));

	let border = row![
		number_field(background.border_width, |value| {
			msg(TextEdit::SetBackgroundBorderWidth(value))
		})
		.default_value(TextBackground::default().border_width)
		.suffix(" px")
		.step(0.25)
		.precision(1),
		color_swatch(background.border_color),
		alpha_field(background.border_color[3], |value| {
			let [red, green, blue, _] = background.border_color;
			msg(TextEdit::SetBackgroundBorderColor([red, green, blue, value]))
		}),
	]
	.spacing(SPACE_1)
	.align_y(Alignment::Center);
	rows.push(labelled("Border", border.into()));
	rows.push(wells_row(background.border_color, |rgb| {
		let alpha = background.border_color[3];
		msg(TextEdit::SetBackgroundBorderColor([rgb[0], rgb[1], rgb[2], alpha]))
	}));
	rows
}

// ---------------------------------------------------------------------------
// Decorations
// ---------------------------------------------------------------------------

fn decoration_row<'a>(decoration: &TextDecoration) -> Element<'a, InspectorMessage> {
	let underline = toggle_button(
		"U",
		decoration.underline,
		msg(TextEdit::ToggleUnderline),
		"Underline",
		Length::Fixed(24.0),
	);
	let strike = toggle_button(
		"S",
		decoration.strikethrough,
		msg(TextEdit::ToggleStrikethrough),
		"Strikethrough",
		Length::Fixed(24.0),
	);
	let thickness = number_field(decoration.thickness, |value| {
		msg(TextEdit::SetDecorationThickness(value))
	})
	.default_value(0.0)
	.suffix(" px")
	.step(0.1)
	.precision(1);
	labelled(
		"Decorate",
		row![underline, strike, thickness]
			.spacing(SPACE_1)
			.align_y(Alignment::Center)
			.into(),
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_typography::WHITE;

	fn gradient_stops() -> Vec<GradientStop> {
		vec![GradientStop::new(0.0, WHITE), GradientStop::new(1.0, WHITE)]
	}

	#[test]
	fn join_labels_are_short_and_tooltipped() {
		for join in [StrokeJoin::Round, StrokeJoin::Miter, StrokeJoin::Bevel] {
			let (label, tip) = join_label(join);
			assert!(!label.is_empty());
			assert!(!tip.is_empty());
		}
		assert_eq!(join_label(StrokeJoin::Miter).0, "Miter");
	}

	/// A plain text layer: fill mode + solid color, no paint order, a folded background.
	#[test]
	fn solid_fill_groups() {
		let ui = InspectorUi::default();
		let document = TextDocument::default();
		let groups = appearance_groups(&document, &document.default_style.decoration, None, &ui, 0.0, true);

		assert_eq!(groups.len(), 4);
		// Mode toggle, the swatch / hex / opacity row and the color wells.
		assert_eq!(groups[0].len(), 3);
		// Only the "Add Stroke" header: no paint order without strokes.
		assert_eq!(groups[1].len(), 1);
		// Background off: just the switch.
		assert_eq!(groups[2].len(), 1);
		assert_eq!(groups[3].len(), 1);
	}

	/// Rows follow what the font offers and what the paint mode still shows.
	#[test]
	fn color_glyph_rows_follow_the_font() {
		let mut document = TextDocument::default();
		assert_eq!(color_font_info(&document, 0.0), None, "plain text has no color rows");

		// Bitmaps: only the paint mode.
		let bitmaps = ColorFontInfo::default();
		assert_eq!(color_glyph_rows(&document, &bitmaps, 0.0).len(), 1);
		// A single palette has nothing to choose, but colors to replace.
		let mut info = ColorFontInfo {
			palettes: 1,
			entries: (0..7).map(|entry| (entry, WHITE)).collect(),
		};
		assert_eq!(color_glyph_rows(&document, &info, 0.0).len(), 3);
		info.palettes = 3;
		assert_eq!(color_glyph_rows(&document, &info, 0.0).len(), 4);
		// A replaced color moves to its own rows; unknown ones are listed too.
		document.appearance.color_glyphs.set_override(0, WHITE);
		document.appearance.color_glyphs.set_override(90, WHITE);
		assert_eq!(color_glyph_rows(&document, &info, 0.0).len(), 7);
		document.appearance.color_glyphs.paint = ColorGlyphPaint::Fill;
		assert_eq!(color_glyph_rows(&document, &info, 0.0).len(), 1);
	}

	/// Gradients add scope, geometry and the stop list.
	#[test]
	fn gradient_groups() {
		let ui = InspectorUi::default();
		let mut document = TextDocument::default();

		document.appearance.fill = FillStyle::LinearGradient {
			angle_deg: 0.0,
			stops: gradient_stops(),
			scope: GradientScope::Block,
		};
		// Mode, scope, angle, stops header, stop list.
		let linear = appearance_groups(&document, &document.default_style.decoration, None, &ui, 0.0, true)[0].len();
		assert_eq!(linear, 5);

		document.appearance.fill = FillStyle::RadialGradient {
			center: [0.5, 0.5],
			radius: 0.5,
			stops: gradient_stops(),
			scope: GradientScope::PerLine,
		};
		// One row more than linear: center and radius instead of the angle.
		let radial = appearance_groups(&document, &document.default_style.decoration, None, &ui, 0.0, true)[0].len();
		assert_eq!(radial, 6);
	}

	/// Every stroke gets a card after the paint order row.
	#[test]
	fn stroke_groups() {
		let ui = InspectorUi::default();
		let mut document = TextDocument::default();
		document.appearance.add_stroke(TextStroke::default());
		document.appearance.add_stroke(TextStroke::default());
		// Paint order, header, two cards.
		assert_eq!(
			appearance_groups(&document, &document.default_style.decoration, None, &ui, 0.0, true)[1].len(),
			4
		);
	}

	/// Enabling the background box reveals its controls.
	#[test]
	fn background_groups_expand() {
		let ui = InspectorUi::default();
		let mut document = TextDocument::default();
		let folded = appearance_groups(&document, &document.default_style.decoration, None, &ui, 0.0, true)[2].len();
		assert_eq!(folded, 1);

		document.appearance.background.enabled = true;
		// Switch, scope, color, wells, padding, corner, border, border wells.
		assert_eq!(
			appearance_groups(&document, &document.default_style.decoration, None, &ui, 0.0, true)[2].len(),
			8
		);
	}
}
