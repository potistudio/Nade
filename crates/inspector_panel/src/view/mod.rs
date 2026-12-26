//! Properties panel (After Effects "Effect Controls" / Cavalry "Attribute
//! Editor"): layer header, collapsible sections and keyframe-aware rows.

mod asset;
mod composition;
mod empty;
mod font_picker;
mod header;
mod labelled;
mod layer;
mod sections;

use iced::time::Instant;
use iced::widget::container;
use iced::{Element, Length};
use nade_constants::widgets;

use crate::InspectorMessage;
use crate::state::InspectorUi;
use crate::target::InspectorTarget;
use crate::view::asset::asset_view;
use crate::view::composition::composition_view;
use crate::view::empty::empty_state;
use crate::view::layer::layer_view;

pub use font_picker::font_picker_id;
pub(crate) use labelled::{LABEL_PAD, LEADING_WIDTH, keyed, labelled, note, property_name};

/// Wide enough for long row labels such as `Glyph Scale`.
pub(crate) const LABEL_WIDTH: f32 = 64.0;
/// Effect parameter names are longer than transform labels.
pub(crate) const EFFECT_LABEL_WIDTH: f32 = 92.0;
/// Width of the `[‹][◆][›]` key cluster.
pub(crate) const KEY_CLUSTER_WIDTH: f32 = 42.0;
/// Content height of one inspector control, 4 px tighter than the app-wide default.
pub(crate) const CONTROL_CONTENT_HEIGHT: f32 = nade_constants::style::CONTROL_CONTENT_HEIGHT - 4.0;
/// Height of one inspector row: [`CONTROL_CONTENT_HEIGHT`] plus its vertical padding.
pub(crate) const ROW_HEIGHT: f32 = CONTROL_CONTENT_HEIGHT + nade_constants::style::SPACE_1 * 2.0;

pub fn view<'a>(target: InspectorTarget<'a>, ui: &'a InspectorUi, now: Instant) -> Element<'a, InspectorMessage> {
	let content: Element<'a, InspectorMessage> = match target {
		InspectorTarget::Empty => empty_state(),
		InspectorTarget::Composition {
			summary,
			layers,
			background,
			color_view,
			view_unavailable,
			nest_targets,
		} => composition_view(summary, layers, background, color_view, view_unavailable, nest_targets),
		InspectorTarget::Layer(layer) => layer_view(layer, ui, now),
		InspectorTarget::Asset(asset) => asset_view(asset, ui, now),
	};

	container(content)
		.width(Length::Fill)
		.height(Length::Fill)
		.style(widgets::panel_surface)
		.into()
}
