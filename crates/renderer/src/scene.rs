//! Render-ready description of one composition frame.

use nade_core::color::{ColorView, InputColor};
use nade_core::{Affine, AssetId, BlendMode, CompositionId, ImageSequence, MediaInfo};
use nade_domain::{Composition, EvaluatedEffect, Instance, InstanceContent, MediaKind, Project};
use nade_typography::EvaluatedText;
use std::path::PathBuf;

/// Where nested compositions and the footage settings of assets are
/// looked up.
pub trait CompositionLibrary {
	fn composition(&self, id: CompositionId) -> Option<&Composition>;

	/// How the footage of `asset` is read (Auto when unknown).
	fn input_color(&self, _asset: AssetId) -> InputColor {
		InputColor::default()
	}
}

impl CompositionLibrary for Project {
	fn composition(&self, id: CompositionId) -> Option<&Composition> {
		Project::composition(self, &id)
	}

	fn input_color(&self, asset: AssetId) -> InputColor {
		self.asset(asset).map(|asset| asset.color).unwrap_or_default()
	}
}

impl CompositionLibrary for [Composition] {
	fn composition(&self, id: CompositionId) -> Option<&Composition> {
		self.iter().find(|composition| composition.id() == id)
	}
}

impl CompositionLibrary for Vec<Composition> {
	fn composition(&self, id: CompositionId) -> Option<&Composition> {
		self.as_slice().composition(id)
	}
}

/// A project's compositions and asset input colors, copied so another
/// thread can render from them (exports) while the project is edited.
#[derive(Debug, Clone, Default)]
pub struct SceneLibrary {
	compositions: Vec<Composition>,
	colors: std::collections::HashMap<AssetId, InputColor>,
}

impl SceneLibrary {
	pub fn of(project: &Project) -> Self {
		Self {
			compositions: project
				.compositions()
				.iter()
				.filter_map(|id| project.composition(id).cloned())
				.collect(),
			colors: project
				.assets()
				.into_iter()
				.filter_map(|id| project.asset(id))
				.filter(|asset| !asset.color.is_default())
				.map(|asset| (asset.id(), asset.color))
				.collect(),
		}
	}
}

impl CompositionLibrary for SceneLibrary {
	fn composition(&self, id: CompositionId) -> Option<&Composition> {
		self.compositions.composition(id)
	}

	fn input_color(&self, asset: AssetId) -> InputColor {
		self.colors.get(&asset).copied().unwrap_or_default()
	}
}

/// No nested compositions (they draw nothing).
impl CompositionLibrary for () {
	fn composition(&self, _id: CompositionId) -> Option<&Composition> {
		None
	}
}

/// Nesting depth after which comp layers stop drawing (guards against loops).
const MAX_NESTING: usize = 16;

/// What a layer draws.
#[derive(Debug, Clone)]
pub enum LayerKind {
	/// Text layer evaluated at the frame time (layer px, laid out around the layer origin).
	Text(Box<EvaluatedText>),
	/// Solid rectangle of `size` composition pixels.
	Solid { size: [f32; 2], color: [f32; 4] },
	/// Still image file (`exr_layer`: the OpenEXR layer to show, if not the
	/// default one), read as `color` says.
	Still {
		path: PathBuf,
		exr_layer: Option<String>,
		color: InputColor,
		size: [f32; 2],
	},
	/// Frame at the 0-based `index` of an image sequence. `key` separates
	/// layers so each follows its own playback for decoding ahead.
	Sequence {
		sequence: ImageSequence,
		exr_layer: Option<String>,
		color: InputColor,
		key: u64,
		index: i64,
		size: [f32; 2],
	},
	/// Video frame at `source_time` seconds into the file. `key` separates
	/// layers that play the same file so each keeps its own decoder.
	Video {
		path: PathBuf,
		key: u64,
		info: MediaInfo,
		color: InputColor,
		source_time: f32,
	},
	/// Another composition rendered offscreen (transparent background) and
	/// drawn like footage over `size` layer pixels.
	Nested { scene: Box<Scene>, size: [f32; 2] },
}

/// One drawable layer, already evaluated at the frame time: the layer node of the render graph.
/// Its content is drawn (a text through its own paint nodes and their effects), then its
/// `effects` stack runs on the result before it composites with `opacity` and `blend`.
#[derive(Debug, Clone)]
pub struct SceneLayer {
	/// Layer space (origin at the layer center, layer pixels) → output pixels.
	pub matrix: Affine,
	pub opacity: f32,
	pub blend: BlendMode,
	pub kind: LayerKind,
	/// Enabled effects evaluated at the frame time, applied in order.
	pub effects: Vec<EvaluatedEffect>,
	/// Output pixels per composition pixel, for sizing effect parameters.
	pub effect_scale: f32,
	/// Composition time of the frame (animated effects such as noise).
	pub time: f32,
}

impl SceneLayer {
	/// A plain layer without effects.
	pub fn new(matrix: Affine, opacity: f32, blend: BlendMode, kind: LayerKind) -> Self {
		Self {
			matrix,
			opacity,
			blend,
			kind,
			effects: Vec::new(),
			effect_scale: 1.0,
			time: 0.0,
		}
	}
}

/// Everything needed to draw one frame, back to front.
#[derive(Debug, Clone)]
pub struct Scene {
	pub width: u32,
	pub height: u32,
	pub background: [f32; 4],
	/// How the finished frame is shown (the top-level composition's; nested
	/// scenes leave their light as it is).
	pub view: ColorView,
	pub layers: Vec<SceneLayer>,
}

impl Scene {
	/// Evaluate `composition` at `time`.
	///
	/// `factor` scales the output (preview resolution); `is_track_rendered`
	/// filters hidden / non-solo tracks of the top-level composition;
	/// `library` resolves nested compositions.
	pub fn from_composition(
		composition: &Composition,
		time: f32,
		factor: f32,
		is_track_rendered: impl Fn(usize) -> bool,
		library: &(impl CompositionLibrary + ?Sized),
	) -> Self {
		let factor = if factor.is_finite() && factor > 0.0 {
			factor
		} else {
			1.0
		};
		let mut scene = build(composition, time, factor, &is_track_rendered, library, &mut Vec::new());
		scene.background = composition.background();
		scene.view = composition.color_view();
		scene
	}
}

fn build(
	composition: &Composition,
	time: f32,
	factor: f32,
	is_track_rendered: &dyn Fn(usize) -> bool,
	library: &(impl CompositionLibrary + ?Sized),
	stack: &mut Vec<CompositionId>,
) -> Scene {
	let scaled = |value: u32| ((value as f32 * factor).round() as u32).max(1);
	let (width, height) = (scaled(composition.width()), scaled(composition.height()));
	// コンポ空間（中心原点）→ 出力画素。解像度を落とすときは全体を縮める
	let output = Affine::translate(width as f32 / 2.0, height as f32 / 2.0).then_apply(Affine::scale(factor, factor));
	stack.push(composition.id());
	let layers = composition
		.objects_in_draw_order()
		.filter(|instance| instance.is_active_at(time) && is_track_rendered(instance.track_index()))
		.filter_map(|instance| {
			let matrix = output.then_apply(composition.world_matrix(instance.id(), time));
			let kind = match instance.content().as_composition() {
				Some(id) => nested_layer(id, instance, time, matrix, library, stack)?,
				None => layer_kind(composition, instance, time, library)?,
			};
			scene_layer(instance, time, factor, matrix, kind)
		})
		.collect();
	stack.pop();
	Scene {
		width,
		height,
		// ネストしたコンポは透明背景で合成する（呼び出し元が上書きする）
		background: [0.0; 4],
		view: ColorView::default(),
		layers,
	}
}

/// A comp layer: the nested composition at the layer's source time, rendered
/// at the resolution the layer is shown at (never above 100%).
fn nested_layer(
	id: CompositionId,
	instance: &Instance,
	time: f32,
	matrix: Affine,
	library: &(impl CompositionLibrary + ?Sized),
	stack: &mut Vec<CompositionId>,
) -> Option<LayerKind> {
	if stack.contains(&id) || stack.len() >= MAX_NESTING {
		return None;
	}
	let nested = library.composition(id)?;
	let factor = matrix.max_scale().clamp(1.0 / 32.0, 1.0);
	let scene = build(nested, instance.source_time_at(time), factor, &|_| true, library, stack);
	Some(LayerKind::Nested {
		scene: Box::new(scene),
		size: [nested.width() as f32, nested.height() as f32],
	})
}

fn scene_layer(instance: &Instance, time: f32, factor: f32, matrix: Affine, kind: LayerKind) -> Option<SceneLayer> {
	let opacity = instance.property_at(nade_domain::TransformProperty::Opacity, time);
	if opacity <= 0.0 {
		return None;
	}
	Some(SceneLayer {
		effects: instance.effects_at(time),
		effect_scale: factor,
		time,
		..SceneLayer::new(matrix, opacity, instance.blend_mode, kind)
	})
}

/// Identifies a layer across compositions (media caches keep per-layer state).
fn layer_key(composition: &Composition, instance: &Instance) -> u64 {
	((composition.id().value() as u64) << 32) | instance.id().value() as u64
}

fn layer_kind(
	composition: &Composition,
	instance: &Instance,
	time: f32,
	library: &(impl CompositionLibrary + ?Sized),
) -> Option<LayerKind> {
	let frame = [composition.width() as f32, composition.height() as f32];
	let kind = match instance.content() {
		InstanceContent::Empty => return None,
		InstanceContent::Text(document) => LayerKind::Text(Box::new(document.evaluate(time))),
		InstanceContent::Solid { .. } => {
			let (size, color) = instance.content().as_solid(frame)?;
			LayerKind::Solid { size, color }
		}
		InstanceContent::Media(source) => match source.kind {
			MediaKind::Audio => return None,
			MediaKind::Image => LayerKind::Still {
				path: source.path.clone(),
				exr_layer: source.exr_layer.clone(),
				color: library.input_color(source.asset),
				size: source.size(),
			},
			MediaKind::ImageSequence => {
				let sequence = source.sequence.clone()?;
				let fps = source.info.fps.unwrap_or(composition.fps()).max(1.0);
				let source_time = f64::from(instance.source_time_at(time));
				LayerKind::Sequence {
					sequence,
					exr_layer: source.exr_layer.clone(),
					color: library.input_color(source.asset),
					key: layer_key(composition, instance),
					// 動画と同じく、境界ちょうどの時刻は次のフレームとみなす
					index: (source_time * f64::from(fps) + 1e-3).floor() as i64,
					size: source.size(),
				}
			}
			MediaKind::Video if !source.info.is_moving() => LayerKind::Still {
				path: source.path.clone(),
				exr_layer: None,
				color: library.input_color(source.asset),
				size: source.size(),
			},
			MediaKind::Video => LayerKind::Video {
				path: source.path.clone(),
				// 同じファイルを複数のコンポで使ってもデコーダを分ける
				key: layer_key(composition, instance),
				info: source.info,
				color: library.input_color(source.asset),
				source_time: instance.source_time_at(time),
			},
		},
		InstanceContent::Composition(_) => return None,
	};
	Some(kind)
}
