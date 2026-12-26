//! What the panel shows: nothing, a composition, a layer or an asset.

use iced::Color;
use nade_core::color::{ColorView, InputColor};
use nade_core::{CompositionId, CompositionSummary, InstanceId};
use nade_domain::{Asset, Instance};

pub struct LayerTarget<'a> {
	pub instance: &'a Instance,
	pub time: f32,
	pub label: Color,
	pub fps: f32,
	/// Size of the layer's composition in pixels.
	pub frame: [f32; 2],
	/// Layers this one may be parented to (no cycles), plus "None".
	pub parents: Vec<ParentChoice>,
	/// Name of the composition a comp layer plays.
	pub nested: Option<&'a str>,
	/// Passes of the multi-layer OpenEXR asset a media layer shows (empty
	/// for any other source).
	pub exr_passes: &'a [String],
	/// How the asset of a media layer is read (Auto for any other layer).
	pub input_color: InputColor,
	/// Why the input view of a media layer's asset cannot be shown (the
	/// footage comes in without it), if it cannot.
	pub input_view_unavailable: Option<String>,
	/// The footage of a media layer's asset was not found on disk.
	pub footage_offline: bool,
	/// The layer's footage decodes as float pixels (see
	/// `nade_media::decodes_as_float`), which decides what Auto means.
	pub footage_float: bool,
	/// Rate set on a media layer's asset for its image sequence (`None`:
	/// the composition's).
	pub frame_rate: Option<f32>,
	/// Text selected while the layer is edited inline in the viewer (byte range). While it is
	/// non-empty the Text section shows and edits the selection's style.
	pub text_selection: Option<std::ops::Range<usize>>,
}

/// An entry of the Parent picker.
#[derive(Debug, Clone, PartialEq)]
pub struct ParentChoice {
	pub id: Option<InstanceId>,
	pub name: String,
}

impl ParentChoice {
	pub fn none() -> Self {
		Self {
			id: None,
			name: "None".to_string(),
		}
	}
}

/// An entry of the Footage "Layer" picker: one OpenEXR pass.
#[derive(Debug, Clone, PartialEq)]
pub struct PassChoice(pub String);

impl std::fmt::Display for PassChoice {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&nade_core::exr_pass_label(&self.0))
	}
}

/// An entry of the "Add to" composition picker.
#[derive(Debug, Clone, PartialEq)]
pub struct CompositionChoice {
	pub id: CompositionId,
	pub name: String,
}

impl std::fmt::Display for CompositionChoice {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&self.name)
	}
}

impl std::fmt::Display for ParentChoice {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&self.name)
	}
}

pub enum InspectorTarget<'a> {
	Empty,
	Composition {
		summary: CompositionSummary<'a>,
		layers: usize,
		background: [f32; 4],
		/// View transform, look and exposure of the composition.
		color_view: ColorView,
		/// Why the chosen view transform cannot be shown (Standard is shown
		/// instead), if it cannot.
		view_unavailable: Option<String>,
		/// Compositions this one can be nested into (no loops).
		nest_targets: Vec<CompositionChoice>,
	},
	Layer(LayerTarget<'a>),
	/// A media asset picked in the asset browser.
	Asset(AssetTarget<'a>),
}

/// A media asset: its facts and how its footage is read.
pub struct AssetTarget<'a> {
	pub asset: &'a Asset,
	/// Pass row picked under a multi-layer OpenEXR asset, if one is.
	pub pass: Option<&'a str>,
	/// Frame rate timecodes are shown in (the open composition's).
	pub fps: f32,
	/// Why the asset's input view cannot be shown (the footage comes in
	/// without it), if it cannot.
	pub input_view_unavailable: Option<String>,
	/// The footage decodes as float pixels, which decides what Auto means.
	pub float: bool,
}
