use nade_core::{
	AnimationCurve, AssetId, BlendMode, CompositionId, ImageSequence, MediaInfo, NodeId, Transform, id::InstanceId,
};
use nade_typography::{FillStyle, TextDocument, TextKeyRef};
use std::path::PathBuf;

use nade_effect_model::{EffectKind, EffectStack, EvaluatedEffect, LayerEffect};

/// A scalar channel of an instance transform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum TransformProperty {
	PositionX,
	PositionY,
	PositionZ,
	RotationX,
	RotationY,
	RotationZ,
	ScaleX,
	ScaleY,
	ScaleZ,
	Opacity,
	AnchorX,
	AnchorY,
}

impl TransformProperty {
	pub const ALL: [Self; 12] = [
		Self::AnchorX,
		Self::AnchorY,
		Self::PositionX,
		Self::PositionY,
		Self::PositionZ,
		Self::RotationX,
		Self::RotationY,
		Self::RotationZ,
		Self::ScaleX,
		Self::ScaleY,
		Self::ScaleZ,
		Self::Opacity,
	];

	pub fn label(self) -> &'static str {
		match self {
			Self::PositionX => "Position X",
			Self::PositionY => "Position Y",
			Self::PositionZ => "Position Z",
			Self::RotationX => "Rotation X",
			Self::RotationY => "Rotation Y",
			Self::RotationZ => "Rotation Z",
			Self::ScaleX => "Scale X",
			Self::ScaleY => "Scale Y",
			Self::ScaleZ => "Scale Z",
			Self::Opacity => "Opacity",
			Self::AnchorX => "Anchor X",
			Self::AnchorY => "Anchor Y",
		}
	}

	pub fn value(self, transform: &Transform) -> f32 {
		match self {
			Self::PositionX => transform.position[0],
			Self::PositionY => transform.position[1],
			Self::PositionZ => transform.position[2],
			Self::RotationX => transform.rotation[0],
			Self::RotationY => transform.rotation[1],
			Self::RotationZ => transform.rotation[2],
			Self::ScaleX => transform.scale[0],
			Self::ScaleY => transform.scale[1],
			Self::ScaleZ => transform.scale[2],
			Self::Opacity => transform.opacity,
			Self::AnchorX => transform.anchor[0],
			Self::AnchorY => transform.anchor[1],
		}
	}

	fn set_value(self, transform: &mut Transform, value: f32) {
		match self {
			Self::PositionX => transform.position[0] = value,
			Self::PositionY => transform.position[1] = value,
			Self::PositionZ => transform.position[2] = value,
			Self::RotationX => transform.rotation[0] = value,
			Self::RotationY => transform.rotation[1] = value,
			Self::RotationZ => transform.rotation[2] = value,
			Self::ScaleX => transform.scale[0] = value,
			Self::ScaleY => transform.scale[1] = value,
			Self::ScaleZ => transform.scale[2] = value,
			Self::Opacity => transform.opacity = value.clamp(0.0, 1.0),
			Self::AnchorX => transform.anchor[0] = value,
			Self::AnchorY => transform.anchor[1] = value,
		}
	}
}

/// Keyframe curves for every scalar transform channel.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TransformAnimation {
	curves: [AnimationCurve; 10],
	/// Anchor X / Y (stored apart so files written before anchors still load).
	#[serde(default)]
	anchor: [AnimationCurve; 2],
}

impl TransformAnimation {
	pub fn curve(&self, property: TransformProperty) -> &AnimationCurve {
		match property {
			TransformProperty::AnchorX => &self.anchor[0],
			TransformProperty::AnchorY => &self.anchor[1],
			_ => &self.curves[property as usize],
		}
	}

	pub fn curve_mut(&mut self, property: TransformProperty) -> &mut AnimationCurve {
		match property {
			TransformProperty::AnchorX => &mut self.anchor[0],
			TransformProperty::AnchorY => &mut self.anchor[1],
			_ => &mut self.curves[property as usize],
		}
	}

	/// Move every key of every channel by `delta` seconds.
	pub fn shift(&mut self, delta: f32) {
		for curve in self.curves.iter_mut().chain(self.anchor.iter_mut()) {
			curve.shift_times(delta);
		}
	}

	/// Times of all keys on every channel (unsorted, may repeat).
	pub fn key_times(&self) -> impl Iterator<Item = f32> + '_ {
		self.curves
			.iter()
			.chain(self.anchor.iter())
			.flat_map(|curve| curve.keys().iter().map(|key| key.time))
	}

	/// Easy Ease every key sitting on `time` (all keys when `time` is None).
	/// Returns how many keys changed.
	pub fn easy_ease(&mut self, time: Option<f32>) -> usize {
		let mut count = 0;
		for property in TransformProperty::ALL {
			let curve = self.curve_mut(property);
			let ids: Vec<u64> = match time {
				Some(time) => curve.key_at(time).map(|key| key.id).into_iter().collect(),
				None => curve.keys().iter().map(|key| key.id).collect(),
			};
			for id in ids {
				count += usize::from(curve.easy_ease(id));
			}
		}
		count
	}

	pub fn evaluate(&self, base: Transform, time: f32) -> Transform {
		let mut result = base;
		for property in TransformProperty::ALL {
			let value = self.curve(property).evaluate(property.value(&base), time);
			property.set_value(&mut result, value);
		}
		result
	}
}

/// Handle to one keyframe of a layer, pinned when a timeline key drag starts
/// ([`Instance::keys_at`]) and moved with [`Instance::move_key`]. Handles keep following their
/// key when it gets clamped by neighbours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstanceKey {
	Transform {
		property: TransformProperty,
		id: u64,
	},
	Effect {
		effect: u32,
		slot: usize,
		id: u64,
	},
	/// Text property, source text or text animator key.
	Text(TextKeyRef),
}

/// Kind of footage a media layer plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum MediaKind {
	Image,
	Video,
	Audio,
	/// Numbered stills, one per frame of the composition the layer is in.
	ImageSequence,
}

/// Footage referenced by a media layer.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MediaSource {
	/// Asset the layer was created from.
	pub asset: AssetId,
	pub kind: MediaKind,
	/// File on disk (the first frame of an image sequence).
	pub path: PathBuf,
	/// Stream facts. An image sequence carries the frame rate of the
	/// composition it was placed in and the matching duration.
	pub info: MediaInfo,
	/// Frames of an image sequence.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub sequence: Option<ImageSequence>,
	/// OpenEXR pass shown from a multi-layer render (`Beauty.Depth`; `None`:
	/// the file's default one).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub exr_layer: Option<String>,
}

impl MediaSource {
	/// Image sequence layer playing one frame per frame of a composition
	/// running at `fps`. `info` holds the probed frame size.
	pub fn image_sequence(asset: AssetId, path: PathBuf, info: MediaInfo, sequence: ImageSequence, fps: f32) -> Self {
		let fps = fps.max(1.0);
		Self {
			asset,
			kind: MediaKind::ImageSequence,
			path,
			info: MediaInfo {
				fps: Some(fps),
				duration: Some(sequence.duration(fps)),
				has_video: true,
				has_audio: false,
				..info
			},
			sequence: Some(sequence),
			exr_layer: None,
		}
	}

	/// Size of the picture in composition pixels (zero for audio).
	pub fn size(&self) -> [f32; 2] {
		match self.kind {
			MediaKind::Audio => [0.0, 0.0],
			MediaKind::Image | MediaKind::Video | MediaKind::ImageSequence => {
				[self.info.width as f32, self.info.height as f32]
			}
		}
	}

	/// Whether the footage carries sound.
	pub fn has_audio(&self) -> bool {
		matches!(self.kind, MediaKind::Video | MediaKind::Audio) && self.info.has_audio
	}
}

/// インスタンスが持つ描画コンテンツ
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(from = "InstanceContentWire")]
pub enum InstanceContent {
	/// 中身のないプレースホルダ
	#[default]
	Empty,
	/// テキストレイヤー（リッチテキスト・段落・アピアランス・アニメーション）
	Text(Box<TextDocument>),
	/// 単色の平面（ソリッド）
	///
	/// `matches_composition` の間はコンポと同じ大きさで描き、`width` / `height` は
	/// 固定サイズへ戻したときの大きさとして持つだけになる。
	Solid {
		width: f32,
		height: f32,
		color: [f32; 4],
		#[serde(default)]
		matches_composition: bool,
	},
	/// 画像・動画・音声フッテージ
	Media(MediaSource),
	/// 別のコンポジション（ネスト / プリコンポーズ）
	Composition(CompositionId),
}

/// On-disk shape of [`InstanceContent`]: identical to the serialized form except that `Text`
/// also accepts the flat legacy layout.
#[derive(serde::Deserialize)]
enum InstanceContentWire {
	Empty,
	Text(TextWire),
	Solid {
		width: f32,
		height: f32,
		color: [f32; 4],
		#[serde(default)]
		matches_composition: bool,
	},
	Media(MediaSource),
	Composition(CompositionId),
}

/// Text payload of a `.nade` file.
///
/// The JSON object is inspected before choosing a shape: an object carrying the legacy-only keys
/// (`font_path` / `spacing`) and none of the format 3 keys (`default_style` / `paragraph`) is
/// decoded strictly as [`LegacyText`], so a malformed legacy object is an explicit error rather
/// than a silently defaulted document. Anything else is decoded as a [`TextDocument`], keeping its
/// field-level error messages.
enum TextWire {
	Legacy(LegacyText),
	Modern(Box<TextDocument>),
}

impl TextWire {
	const LEGACY_KEYS: [&'static str; 2] = ["font_path", "spacing"];
	const MODERN_KEYS: [&'static str; 2] = ["default_style", "paragraph"];
	/// Every top-level key of a serialized [`TextDocument`].
	const DOCUMENT_KEYS: [&'static str; 9] = [
		"text",
		"default_style",
		"paragraph",
		"appearance",
		"spans",
		"kerning_overrides",
		"animation",
		"source_text",
		"animators",
	];

	fn is_legacy(object: &serde_json::Map<String, serde_json::Value>) -> bool {
		Self::LEGACY_KEYS.iter().any(|key| object.contains_key(*key))
			&& !Self::MODERN_KEYS.iter().any(|key| object.contains_key(*key))
	}
}

impl<'de> serde::Deserialize<'de> for TextWire {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		use serde::de::Error;

		let value = serde_json::Value::deserialize(deserializer)?;
		let legacy = value.as_object().is_some_and(Self::is_legacy);
		// `TextDocument` defaults every field, so an empty (or wholly unrecognized) object would
		// otherwise load as a silently blank layer instead of reporting the corrupt file.
		if let Some(object) = value.as_object() {
			if object.is_empty() {
				return Err(D::Error::custom("invalid text document: empty object"));
			}
			if !legacy && !Self::DOCUMENT_KEYS.iter().any(|key| object.contains_key(*key)) {
				return Err(D::Error::custom("invalid text document: no recognized text fields"));
			}
		}
		if legacy {
			serde_json::from_value(value)
				.map(Self::Legacy)
				.map_err(|error| D::Error::custom(format_args!("invalid legacy text layer: {error}")))
		} else {
			serde_json::from_value(value)
				.map(Self::Modern)
				.map_err(|error| D::Error::custom(format_args!("invalid text document: {error}")))
		}
	}
}

/// Text layer fields before format 3.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyText {
	text: String,
	font_path: String,
	font_size: f32,
	spacing: f32,
	fill_color: [f32; 4],
}

impl From<InstanceContentWire> for InstanceContent {
	fn from(wire: InstanceContentWire) -> Self {
		match wire {
			InstanceContentWire::Empty => Self::Empty,
			InstanceContentWire::Text(TextWire::Modern(document)) => Self::Text(document),
			InstanceContentWire::Text(TextWire::Legacy(legacy)) => Self::from_text_document(TextDocument::from_legacy(
				legacy.text,
				&legacy.font_path,
				legacy.font_size,
				legacy.spacing,
				legacy.fill_color,
			)),
			InstanceContentWire::Solid {
				width,
				height,
				color,
				matches_composition,
			} => Self::Solid {
				width,
				height,
				color,
				matches_composition,
			},
			InstanceContentWire::Media(source) => Self::Media(source),
			InstanceContentWire::Composition(id) => Self::Composition(id),
		}
	}
}

impl InstanceContent {
	/// デフォルトのテキストコンテンツ
	pub fn text_default() -> Self {
		Self::from_text_document(TextDocument::default())
	}

	/// 指定文字列のテキストコンテンツ
	pub fn text(text: impl Into<String>) -> Self {
		Self::from_text_document(TextDocument::new(text))
	}

	pub fn from_text_document(document: TextDocument) -> Self {
		Self::Text(Box::new(document))
	}

	pub fn as_text_document(&self) -> Option<&TextDocument> {
		match self {
			Self::Text(document) => Some(document),
			_ => None,
		}
	}

	pub fn text_document_mut(&mut self) -> Option<&mut TextDocument> {
		match self {
			Self::Text(document) => Some(document),
			_ => None,
		}
	}

	/// Static text content (shown when the source text track has no keys).
	pub fn text_mut(&mut self) -> Option<&mut String> {
		self.text_document_mut().map(|document| &mut document.text)
	}

	/// Default font size (px) of a text layer.
	pub fn font_size_mut(&mut self) -> Option<&mut f32> {
		self.text_document_mut()
			.map(|document| &mut document.default_style.font_size)
	}

	/// Default tracking (1/1000 em) of a text layer.
	pub fn tracking_mut(&mut self) -> Option<&mut f32> {
		self.text_document_mut()
			.map(|document| &mut document.default_style.tracking)
	}

	/// Solid color of a solid layer, or of a text layer whose fill is solid (gradient fills have
	/// no single color).
	pub fn fill_color_mut(&mut self) -> Option<&mut [f32; 4]> {
		match self {
			Self::Text(document) => match &mut document.appearance.fill {
				FillStyle::Solid(color) => Some(color),
				_ => None,
			},
			Self::Solid { color, .. } => Some(color),
			_ => None,
		}
	}

	/// A solid of a fixed size (composition pixels) and color.
	pub fn solid(width: f32, height: f32, color: [f32; 4]) -> Self {
		Self::Solid {
			width,
			height,
			color,
			matches_composition: false,
		}
	}

	/// A solid that always has the size of its composition. `frame` is the composition size
	/// now, kept as the size the solid returns to when it stops matching.
	pub fn composition_solid(frame: [f32; 2], color: [f32; 4]) -> Self {
		Self::Solid {
			width: frame[0],
			height: frame[1],
			color,
			matches_composition: true,
		}
	}

	/// Drawn `[width, height]` and color of a solid in a composition of size `frame`.
	pub fn as_solid(&self, frame: [f32; 2]) -> Option<([f32; 2], [f32; 4])> {
		match self {
			Self::Solid {
				width,
				height,
				color,
				matches_composition,
			} => Some((if *matches_composition { frame } else { [*width, *height] }, *color)),
			_ => None,
		}
	}

	/// Whether a solid has the size of its composition (`None` for other layers).
	pub fn solid_matches_composition(&self) -> Option<bool> {
		match self {
			Self::Solid {
				matches_composition, ..
			} => Some(*matches_composition),
			_ => None,
		}
	}

	/// Gives a solid a fixed size; it stops matching the composition. Returns `false` for other
	/// layers.
	pub fn set_solid_size(&mut self, size: [f32; 2]) -> bool {
		match self {
			Self::Solid {
				width,
				height,
				matches_composition,
				..
			} => {
				[*width, *height] = size;
				*matches_composition = false;
				true
			}
			_ => false,
		}
	}

	/// Makes a solid follow its composition size, or fixes it at the size it has now in a
	/// composition of size `frame` (so turning it off does not change the picture). Returns
	/// `false` for other layers.
	pub fn set_solid_matches_composition(&mut self, matches: bool, frame: [f32; 2]) -> bool {
		let Some((size, _)) = self.as_solid(frame) else {
			return false;
		};
		if let Self::Solid {
			width,
			height,
			matches_composition,
			..
		} = self
		{
			[*width, *height] = size;
			*matches_composition = matches;
		}
		true
	}

	pub fn as_media(&self) -> Option<&MediaSource> {
		match self {
			Self::Media(source) => Some(source),
			_ => None,
		}
	}

	/// Composition a nested-comp layer plays.
	pub fn as_composition(&self) -> Option<CompositionId> {
		match self {
			Self::Composition(id) => Some(*id),
			_ => None,
		}
	}

	/// Whether the layer's length is bound to footage that has its own timing.
	pub fn is_timed_media(&self) -> bool {
		self.as_media().is_some_and(|source| {
			matches!(
				source.kind,
				MediaKind::Video | MediaKind::Audio | MediaKind::ImageSequence
			)
		})
	}

	/// Human readable layer kind.
	pub fn kind_label(&self) -> &'static str {
		match self {
			Self::Empty => "Null Object",
			Self::Text(_) => "Text Layer",
			Self::Solid { .. } => "Solid Layer",
			Self::Media(source) => match source.kind {
				MediaKind::Image => "Image Layer",
				MediaKind::Video => "Video Layer",
				MediaKind::Audio => "Audio Layer",
				MediaKind::ImageSequence => "Image Sequence Layer",
			},
			Self::Composition(_) => "Composition Layer",
		}
	}
}

/// コンポジション上のインスタンス（タイムラインクリップのソース）
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Instance {
	/// ID of the instance
	id: InstanceId,

	target_node_id: NodeId,

	/// Name of the instance
	pub name: String,

	/// Start time of the instance (sec)
	pub start_time: f32,

	/// Duration of the instance (sec)
	pub duration: f32,

	/// タイムライン上のトラック（レイヤー）インデックス。0 が最前面。
	pub track_index: usize,

	/// フッテージの再生開始位置（秒）。`start_time` の瞬間に表示されるソース時刻。
	pub source_offset: f32,

	/// Transform of the instance
	pub transform: Transform,

	/// Time-varying transform channels
	pub animation: TransformAnimation,

	/// Drawable content
	pub content: InstanceContent,

	/// Layer whose transform this one inherits (AE-style parenting).
	#[serde(default)]
	pub parent: Option<InstanceId>,

	/// How this layer composites onto the layers below.
	#[serde(default)]
	pub blend_mode: BlendMode,

	/// Effect stack, applied top to bottom before compositing.
	#[serde(default)]
	pub effects: EffectStack,
}

impl Instance {
	/// Create a new instance
	pub fn new(id: InstanceId, target_node_id: NodeId, name: &str, start_time: f32, duration: f32) -> Self {
		Self {
			id,
			target_node_id,
			name: name.to_string(),
			start_time,
			duration,
			track_index: 0,
			source_offset: 0.0,
			transform: Transform::default(),
			animation: TransformAnimation::default(),
			content: InstanceContent::default(),
			parent: None,
			blend_mode: BlendMode::Normal,
			effects: EffectStack::new(),
		}
	}

	pub fn id(&self) -> InstanceId {
		self.id
	}

	pub(crate) fn set_id(&mut self, id: InstanceId) {
		self.id = id;
	}

	pub fn target_node_id(&self) -> NodeId {
		self.target_node_id
	}

	pub fn name(&self) -> &str {
		&self.name
	}

	pub fn start_time(&self) -> f32 {
		self.start_time
	}

	pub fn duration(&self) -> f32 {
		self.duration
	}

	pub fn transform(&self) -> &Transform {
		&self.transform
	}

	pub fn transform_mut(&mut self) -> &mut Transform {
		&mut self.transform
	}

	pub fn set_transform(&mut self, transform: Transform) {
		self.transform = transform;
	}

	pub fn transform_at(&self, time: f32) -> Transform {
		self.animation.evaluate(self.transform, time)
	}

	pub fn content(&self) -> &InstanceContent {
		&self.content
	}

	pub fn content_mut(&mut self) -> &mut InstanceContent {
		&mut self.content
	}

	pub fn set_content(&mut self, content: InstanceContent) {
		self.content = content;
	}

	pub fn set_start_time(&mut self, time: f32) {
		self.start_time = time;
	}

	pub fn set_duration(&mut self, duration: f32) {
		self.duration = duration;
	}

	pub fn track_index(&self) -> usize {
		self.track_index
	}

	pub fn set_track_index(&mut self, track_index: usize) {
		self.track_index = track_index;
	}

	/// Get the end time of the instance
	pub fn end_time(&self) -> f32 {
		self.start_time + self.duration
	}

	/// Move the layer in time; its keyframes move with it.
	pub fn move_to(&mut self, start: f32) {
		let delta = start - self.start_time;
		self.start_time = start;
		self.animation.shift(delta);
		self.effects.shift(delta);
		if let Some(document) = self.content.text_document_mut() {
			document.shift_times(delta);
		}
	}

	/// Append `kind` to the effect stack. Returns the new effect's id.
	pub fn add_effect(&mut self, kind: EffectKind) -> u32 {
		self.effects.add(kind)
	}

	pub fn effect(&self, id: u32) -> Option<&LayerEffect> {
		self.effects.get(id)
	}

	pub fn effect_mut(&mut self, id: u32) -> Option<&mut LayerEffect> {
		self.effects.get_mut(id)
	}

	/// Remove an effect. Returns `false` when it does not exist.
	pub fn remove_effect(&mut self, id: u32) -> bool {
		self.effects.remove(id)
	}

	/// Move an effect one step up (earlier) or down the stack.
	pub fn move_effect(&mut self, id: u32, up: bool) -> bool {
		self.effects.move_by_one(id, up)
	}

	/// Enabled effects evaluated at `time`, in stack order.
	pub fn effects_at(&self, time: f32) -> Vec<EvaluatedEffect> {
		self.effects.evaluate(time)
	}

	/// Times of every transform, effect and text key (unsorted, may repeat).
	pub fn key_times(&self) -> impl Iterator<Item = f32> + '_ {
		let text_times = self
			.content
			.as_text_document()
			.map(TextDocument::key_times)
			.unwrap_or_default();
		self.animation
			.key_times()
			.chain(self.effects.key_times())
			.chain(text_times)
	}

	/// Easy Ease transform, effect and text keys on `time` (all when `None`).
	///
	/// Text documents report changes per key time, so every text key time that changed counts
	/// once.
	pub fn easy_ease(&mut self, time: Option<f32>) -> usize {
		let text = match self.content.text_document_mut() {
			Some(document) => match time {
				Some(time) => usize::from(document.easy_ease(time)),
				None => document
					.key_times()
					.into_iter()
					.map(|time| usize::from(document.easy_ease(time)))
					.sum(),
			},
			None => 0,
		};
		self.animation.easy_ease(time) + self.effects.easy_ease(time) + text
	}

	/// Every key (transform, effect, text) sitting at `time`.
	pub fn keys_at(&self, time: f32) -> Vec<InstanceKey> {
		let transform = TransformProperty::ALL.into_iter().filter_map(|property| {
			let id = self.animation.curve(property).key_at(time)?.id;
			Some(InstanceKey::Transform { property, id })
		});
		let effects = self.effects.iter().flat_map(|effect| {
			effect.keys_at(time).into_iter().map(|(slot, id)| InstanceKey::Effect {
				effect: effect.id,
				slot,
				id,
			})
		});
		transform.chain(effects).chain(self.text_keys_at(time)).collect()
	}

	/// Whether any channel has a key at `time`.
	pub fn has_keys_at(&self, time: f32) -> bool {
		!self.keys_at(time).is_empty()
	}

	/// Text keys at `time` (empty for non-text layers).
	pub fn text_keys_at(&self, time: f32) -> Vec<InstanceKey> {
		self.content
			.as_text_document()
			.map(|document| document.keys_at(time).into_iter().map(InstanceKey::Text).collect())
			.unwrap_or_default()
	}

	/// Whether the text document has a key at `time`.
	pub fn has_text_keys_at(&self, time: f32) -> bool {
		self.content
			.as_text_document()
			.is_some_and(|document| document.has_keys_at(time))
	}

	/// Moves one key to `time`, keeping its value (clamped by its neighbours).
	pub fn move_key(&mut self, key: InstanceKey, time: f32) {
		match key {
			InstanceKey::Transform { property, id } => {
				let curve = self.animation.curve_mut(property);
				if let Some(value) = curve.key(id).map(|key| key.value) {
					curve.set_key(id, time, value);
				}
			}
			InstanceKey::Effect { effect, slot, id } => {
				if let Some(effect) = self.effect_mut(effect) {
					effect.move_key(slot, id, time);
				}
			}
			InstanceKey::Text(key) => {
				if let Some(document) = self.content.text_document_mut() {
					document.move_key(key, time);
				}
			}
		}
	}

	/// One-shot move of every key at `origin` to `target`. Returns how many keys moved. For
	/// interactive drags pin [`Self::keys_at`] once and call [`Self::move_key`] per update.
	pub fn move_keys_at(&mut self, origin: f32, target: f32) -> usize {
		let keys = self.keys_at(origin);
		for key in &keys {
			self.move_key(*key, target);
		}
		keys.len()
	}

	/// Like [`Self::move_keys_at`], text keys only.
	pub fn move_text_keys_at(&mut self, origin: f32, target: f32) -> usize {
		self.content
			.text_document_mut()
			.map_or(0, |document| document.move_keys_at(origin, target))
	}

	/// Footage length when the layer plays timed media.
	fn source_length(&self) -> Option<f32> {
		self.content
			.is_timed_media()
			.then(|| self.content.as_media().and_then(|source| source.info.duration))
			.flatten()
	}

	/// Has a media layer play `footage` (see [`crate::Composition::replace_footage`]);
	/// `composition_fps` is the rate of the composition it is in. Other
	/// layers stay as they are.
	pub fn play_footage(&mut self, footage: &crate::Footage, composition_fps: f32) {
		let InstanceContent::Media(source) = &mut self.content else {
			return;
		};
		source.path = footage.path.clone();
		if matches!(source.kind, MediaKind::Video | MediaKind::Audio) && footage.sequence.is_none() {
			source.kind = if footage.info.has_video {
				MediaKind::Video
			} else {
				MediaKind::Audio
			};
		}
		source.info = match &footage.sequence {
			Some(sequence) => {
				let fps = source.info.fps.unwrap_or(composition_fps).max(1.0);
				MediaInfo {
					width: footage.info.width,
					height: footage.info.height,
					duration: Some(sequence.duration(fps)),
					..source.info
				}
			}
			None => footage.info,
		};
		source.sequence = footage.sequence.clone();
		if source
			.exr_layer
			.as_ref()
			.is_some_and(|pass| !footage.exr_passes.contains(pass))
		{
			source.exr_layer = None;
		}
		self.fit_to_source();
	}

	/// Takes `found`, the image sequence the layer plays as its folder holds
	/// it now (see [`ImageSequence::grows_into`]): the frames absent there,
	/// and frames rendered past either end. The layer keeps its length and
	/// shows the same frames where it is: frames added before the first move
	/// its in point by as many. Returns whether it changed.
	pub fn take_sequence_on_disk(&mut self, found: &ImageSequence, composition_fps: f32) -> bool {
		let InstanceContent::Media(source) = &mut self.content else {
			return false;
		};
		let Some(sequence) = &source.sequence else {
			return false;
		};
		if sequence == found || !sequence.grows_into(found) {
			return false;
		}
		let fps = source.info.fps.unwrap_or(composition_fps).max(1.0);
		let earlier = (sequence.first - found.first) as f32 / fps;
		source.path = found.path(found.shown_number(0));
		source.info.duration = Some(found.duration(fps));
		source.sequence = Some(found.clone());
		self.source_offset += earlier;
		true
	}

	/// Has an image sequence layer play at `fps` (`composition_fps`: the
	/// rate of its composition, for a layer that does not know its own). It
	/// keeps showing the same frames, faster or slower: its trim scales with
	/// the rate, and one that played to the last frame still does. It keeps
	/// where it starts. Returns whether it got longer.
	pub fn set_sequence_rate(&mut self, fps: f32, composition_fps: f32) -> bool {
		let new = fps.max(1.0);
		let InstanceContent::Media(source) = &self.content else {
			return false;
		};
		let Some(sequence) = &source.sequence else {
			return false;
		};
		let old = source.info.fps.unwrap_or(composition_fps).max(1.0);
		if (old - new).abs() < 1e-4 {
			return false;
		}
		let (old_length, new_length) = (sequence.duration(old), sequence.duration(new));
		// 半フレーム以内なら最後まで流していたとみなす
		let to_the_end = self.source_offset + self.duration >= old_length - 0.5 / old;
		let scale = old / new;
		let offset = self.source_offset * scale;
		let duration = if to_the_end {
			(new_length - offset).max(1.0 / new)
		} else {
			self.duration * scale
		};
		let grown = duration > self.duration;
		self.source_offset = offset;
		self.duration = duration;
		if let InstanceContent::Media(source) = &mut self.content {
			source.info.fps = Some(new);
			source.info.duration = Some(new_length);
		}
		grown
	}

	/// Keeps the layer within its footage after the footage got shorter: the
	/// in point and the length are cut to what the footage still holds.
	pub fn fit_to_source(&mut self) {
		const MIN: f32 = 1.0 / 240.0;
		let Some(length) = self.source_length() else {
			return;
		};
		self.source_offset = self.source_offset.clamp(0.0, (length - MIN).max(0.0));
		self.duration = self.duration.min(length - self.source_offset).max(MIN);
	}

	/// Alt+[: move the in point to `time`, keeping the out point and the
	/// footage in place. Returns `false` when nothing would remain.
	pub fn trim_in(&mut self, time: f32) -> bool {
		const MIN: f32 = 1.0 / 240.0;
		let end = self.end_time();
		// フッテージの先頭より前には伸ばせない
		let time = if self.source_length().is_some() {
			time.max(self.start_time - self.source_offset)
		} else {
			time
		};
		if time >= end - MIN {
			return false;
		}
		self.source_offset = (self.source_offset + time - self.start_time).max(0.0);
		self.start_time = time;
		self.duration = end - time;
		true
	}

	/// Alt+]: move the out point to `time` (not past the footage end).
	pub fn trim_out(&mut self, time: f32) -> bool {
		const MIN: f32 = 1.0 / 240.0;
		let mut duration = time - self.start_time;
		if let Some(length) = self.source_length() {
			duration = duration.min(length - self.source_offset);
		}
		if duration < MIN {
			return false;
		}
		self.duration = duration;
		true
	}

	/// Whether the layer is shown at composition time `time`.
	pub fn is_active_at(&self, time: f32) -> bool {
		time >= self.start_time && time < self.end_time()
	}

	/// Footage time shown at composition time `time`.
	pub fn source_time_at(&self, time: f32) -> f32 {
		(time - self.start_time + self.source_offset).max(0.0)
	}

	/// Cut the layer at `time`. Shortens `self` to end at `time` and returns
	/// the right half (same id until the composition assigns a new one), or
	/// `None` when `time` does not fall strictly inside the layer.
	pub fn split_at(&mut self, time: f32) -> Option<Self> {
		const MIN_PART: f32 = 1.0 / 240.0;
		if time <= self.start_time + MIN_PART || time >= self.end_time() - MIN_PART {
			return None;
		}
		let mut right = self.clone();
		let left_duration = time - self.start_time;
		right.start_time = time;
		right.duration = self.duration - left_duration;
		right.source_offset = self.source_offset + left_duration;
		self.duration = left_duration;
		Some(right)
	}

	/// Whether the channel has keyframes.
	pub fn is_animated(&self, property: TransformProperty) -> bool {
		!self.animation.curve(property).is_empty()
	}

	/// Evaluated channel value at `time`.
	pub fn property_at(&self, property: TransformProperty, time: f32) -> f32 {
		self.animation
			.curve(property)
			.evaluate(property.value(&self.transform), time)
	}

	/// Write a channel the way motion graphics tools do: animated channels get
	/// a keyframe at `time`, static channels change the base value.
	pub fn set_property_at(&mut self, property: TransformProperty, time: f32, value: f32) {
		let value = match property {
			TransformProperty::Opacity => value.clamp(0.0, 1.0),
			_ => value,
		};
		if self.is_animated(property) {
			self.animation.curve_mut(property).add_key(time, value);
		} else {
			property.set_value(&mut self.transform, value);
		}
	}

	/// Stopwatch toggle: removes the key at `time`, or keys the current value.
	/// Returns `true` when a key was added.
	pub fn toggle_key_at(&mut self, property: TransformProperty, time: f32) -> bool {
		let value = self.property_at(property, time);
		let curve = self.animation.curve_mut(property);
		if let Some(id) = curve.key_at(time).map(|key| key.id) {
			curve.remove_key(id);
			// 最後のキーを消したら静的な値として残す
			if curve.is_empty() {
				property.set_value(&mut self.transform, value);
			}
			false
		} else {
			curve.add_key(time, value);
			true
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_core::NodeId;

	#[test]
	fn text_default_has_visible_string() {
		let content = InstanceContent::text_default();
		let document = content.as_text_document().expect("text content");
		assert_eq!(document.text, "Text");
		assert!((document.default_style.font_size - 48.0).abs() < f32::EPSILON);
		assert_eq!(content.kind_label(), "Text Layer");
	}

	#[test]
	fn text_accessors_edit_the_document() {
		let mut content = InstanceContent::text("Hi");
		*content.text_mut().unwrap() = "Hello".into();
		*content.font_size_mut().unwrap() = 20.0;
		*content.tracking_mut().unwrap() = 50.0;
		content.fill_color_mut().unwrap()[0] = 0.25;
		let document = content.as_text_document().unwrap();
		assert_eq!(document.text, "Hello");
		assert_eq!(document.default_style.font_size, 20.0);
		assert_eq!(document.default_style.tracking, 50.0);
		assert_eq!(document.appearance.fill, FillStyle::Solid([0.25, 1.0, 1.0, 1.0]));

		// Gradients have no single color to edit.
		content.text_document_mut().unwrap().appearance.fill = FillStyle::LinearGradient {
			angle_deg: 0.0,
			stops: Vec::new(),
			scope: nade_typography::GradientScope::Block,
		};
		assert!(content.fill_color_mut().is_none());
		assert!(InstanceContent::Empty.text_mut().is_none());
	}

	#[test]
	fn new_text_documents_round_trip_through_json() {
		let mut document = TextDocument::new("縦書き Text");
		document.paragraph.writing_mode = nade_typography::WritingMode::VerticalRl;
		document.default_style.tracking = 25.0;
		document.animation.font_size.add_key(1.0, 72.0);
		document.source_text.add_key(2.0, "Bye", Vec::new());
		let content = InstanceContent::from_text_document(document);
		let json = serde_json::to_string(&content).unwrap();
		assert!(json.contains("default_style"), "{json}");
		assert_eq!(serde_json::from_str::<InstanceContent>(&json).unwrap(), content);

		// A modern document that happens to hold only `text` is still not legacy.
		let sparse: InstanceContent = serde_json::from_str(r#"{"Text":{"text":"Hi"}}"#).unwrap();
		assert_eq!(sparse, InstanceContent::text("Hi"));
	}

	#[test]
	fn legacy_text_json_migrates_to_a_document() {
		let json = r#"{"Text":{"text":"Old","font_path":"assets/fonts/Rubik/Rubik_regular.ttf","font_size":40.0,"spacing":2.0,"fill_color":[0.5,0.25,1.0,1.0]}}"#;
		let content: InstanceContent = serde_json::from_str(json).unwrap();
		let document = content.as_text_document().expect("text content");
		assert_eq!(document.text, "Old");
		assert_eq!(document.default_style.font.family, "Rubik");
		assert_eq!(document.default_style.font_size, 40.0);
		assert!((document.default_style.tracking_px() - 2.0).abs() < 1e-4);
		assert_eq!(document.appearance.fill, FillStyle::Solid([0.5, 0.25, 1.0, 1.0]));
		assert_eq!(document.paragraph.alignment, nade_typography::TextAlign::Center);

		// Other variants keep their serialized form.
		let solid = InstanceContent::solid(10.0, 20.0, [1.0; 4]);
		let json = serde_json::to_string(&solid).unwrap();
		assert_eq!(serde_json::from_str::<InstanceContent>(&json).unwrap(), solid);
		let empty: InstanceContent = serde_json::from_str(r#""Empty""#).unwrap();
		assert_eq!(empty, InstanceContent::Empty);
	}

	#[test]
	fn malformed_legacy_text_is_an_error() {
		let json = r#"{"Text":{"text":"Old","font_path":"a.ttf","font_size":40.0,"spacing":2.0,"fill_color":[1.0,1.0,1.0,1.0],"bogus":1}}"#;
		let error = serde_json::from_str::<InstanceContent>(json).unwrap_err().to_string();
		assert!(error.contains("legacy") && error.contains("bogus"), "{error}");

		let missing = r#"{"Text":{"text":"Old","font_path":"a.ttf","spacing":2.0}}"#;
		let error = serde_json::from_str::<InstanceContent>(missing)
			.unwrap_err()
			.to_string();
		assert!(error.contains("legacy") && error.contains("font_size"), "{error}");
	}

	#[test]
	fn corrupt_modern_text_reports_the_field_error() {
		let json = r#"{"Text":{"text":"Hi","default_style":{"font_size":"big"}}}"#;
		let error = serde_json::from_str::<InstanceContent>(json).unwrap_err().to_string();
		assert!(error.contains("invalid text document"), "{error}");
		assert!(error.contains("invalid type"), "{error}");
		assert!(!error.contains("did not match any variant"), "{error}");
	}

	#[test]
	fn empty_or_unrecognized_text_objects_are_errors() {
		let error = serde_json::from_str::<InstanceContent>(r#"{"Text":{}}"#)
			.unwrap_err()
			.to_string();
		assert!(error.contains("empty object"), "{error}");

		let error = serde_json::from_str::<InstanceContent>(r#"{"Text":{"bogus":1,"other":"x"}}"#)
			.unwrap_err()
			.to_string();
		assert!(error.contains("no recognized text fields"), "{error}");

		// One recognized key is enough; unknown siblings are tolerated like before.
		let content: InstanceContent = serde_json::from_str(r#"{"Text":{"animators":[],"extra":1}}"#).unwrap();
		assert!(content.as_text_document().is_some());
	}

	#[test]
	fn effect_ids_do_not_overflow() {
		let mut instance = Instance::new(InstanceId::new(0), NodeId::new(0), "Clip", 0.0, 4.0);
		let first = instance.add_effect(EffectKind::GaussianBlur);
		instance.effect_mut(first).unwrap().id = u32::MAX;
		let second = instance.add_effect(EffectKind::Tint);
		assert_eq!(second, 0);
		let third = instance.add_effect(EffectKind::Tint);
		assert_eq!(third, 1);
		let mut ids: Vec<u32> = instance.effects.iter().map(|effect| effect.id).collect();
		ids.sort_unstable();
		ids.dedup();
		assert_eq!(ids.len(), 3);
	}

	#[test]
	fn legacy_keys_next_to_modern_keys_decode_as_a_document() {
		// `spacing` alone is not enough to treat a format 3 document as legacy.
		let json = r#"{"Text":{"text":"Hi","paragraph":{},"spacing":3.0}}"#;
		let content: InstanceContent = serde_json::from_str(json).unwrap();
		assert_eq!(content.as_text_document().unwrap().text, "Hi");
	}

	#[test]
	fn layer_time_operations_include_text_keys() {
		let mut instance = Instance::new(InstanceId::new(0), NodeId::new(0), "Title", 1.0, 4.0);
		let mut document = TextDocument::new("Hi");
		document.animation.font_size.add_key(2.0, 24.0);
		document.animation.font_size.add_key(3.0, 48.0);
		document.source_text.add_key(2.5, "Bye", Vec::new());
		instance.set_content(InstanceContent::from_text_document(document));

		let mut times: Vec<f32> = instance.key_times().collect();
		times.sort_by(f32::total_cmp);
		assert_eq!(times, vec![2.0, 2.5, 3.0]);

		instance.move_to(2.0);
		let mut times: Vec<f32> = instance.key_times().collect();
		times.sort_by(f32::total_cmp);
		assert_eq!(times, vec![3.0, 3.5, 4.0]);
		let document = instance.content().as_text_document().unwrap();
		assert_eq!(document.source_text.keys[0].time, 3.5);

		assert_eq!(instance.easy_ease(Some(3.0)), 1);
		let document = instance.content().as_text_document().unwrap();
		let key = document.animation.font_size.key_at(3.0).unwrap();
		assert_eq!(key.interpolation, nade_core::Interpolation::Bezier);
		// Source text keys hold, so only the two font size keys ease.
		assert_eq!(instance.easy_ease(None), 2);
	}

	#[test]
	fn new_instance_starts_empty() {
		let instance = Instance::new(InstanceId::new(0), NodeId::new(0), "A", 0.0, 5.0);
		assert!(matches!(instance.content(), InstanceContent::Empty));
	}

	#[test]
	fn transform_at_evaluates_animated_channels_only() {
		let mut instance = Instance::new(InstanceId::new(0), NodeId::new(0), "A", 0.0, 5.0);
		instance.transform.position = [10.0, 20.0, 30.0];
		let curve = instance.animation.curve_mut(TransformProperty::PositionX);
		let first = curve.add_key(0.0, 0.0);
		curve.add_key(2.0, 100.0);
		curve.set_interpolation(first, nade_core::Interpolation::Linear);

		let transform = instance.transform_at(1.0);
		assert!((transform.position[0] - 50.0).abs() < 0.001);
		assert_eq!(transform.position[1], 20.0);
	}

	#[test]
	fn editing_animated_channel_sets_key() {
		let mut instance = Instance::new(InstanceId::new(0), NodeId::new(0), "A", 0.0, 5.0);
		instance.set_property_at(TransformProperty::PositionX, 1.0, 40.0);
		assert_eq!(instance.transform.position[0], 40.0);
		assert!(!instance.is_animated(TransformProperty::PositionX));

		assert!(instance.toggle_key_at(TransformProperty::PositionX, 0.0));
		instance.set_property_at(TransformProperty::PositionX, 2.0, 100.0);
		let curve = instance.animation.curve(TransformProperty::PositionX);
		assert_eq!(curve.keys().len(), 2);
		assert_eq!(instance.property_at(TransformProperty::PositionX, 2.0), 100.0);
	}

	#[test]
	fn removing_last_key_keeps_value() {
		let mut instance = Instance::new(InstanceId::new(0), NodeId::new(0), "A", 0.0, 5.0);
		instance.toggle_key_at(TransformProperty::ScaleX, 1.0);
		instance.set_property_at(TransformProperty::ScaleX, 1.0, 2.5);
		assert!(!instance.toggle_key_at(TransformProperty::ScaleX, 1.0));
		assert!(!instance.is_animated(TransformProperty::ScaleX));
		assert_eq!(instance.transform.scale[0], 2.5);
	}

	#[test]
	fn split_keeps_footage_continuous() {
		let mut instance = Instance::new(InstanceId::new(0), NodeId::new(0), "A", 1.0, 4.0);
		instance.source_offset = 0.5;
		let right = instance.split_at(2.0).expect("inside the layer");

		assert_eq!(instance.duration(), 1.0);
		assert_eq!(right.start_time(), 2.0);
		assert_eq!(right.duration(), 3.0);
		assert!((right.source_offset - 1.5).abs() < 1e-6);
		// 分割点の前後でソース時刻が連続する
		assert!((instance.source_time_at(1.999) - right.source_time_at(2.0)).abs() < 0.01);
		assert!(instance.split_at(1.0).is_none());
		assert!(instance.split_at(5.0).is_none());
	}

	/// A composition solid takes the size of whatever composition it is drawn in.
	#[test]
	fn composition_solids_follow_the_frame() {
		let mut content = InstanceContent::composition_solid([1920.0, 1080.0], [1.0; 4]);
		assert_eq!(content.as_solid([1280.0, 720.0]), Some(([1280.0, 720.0], [1.0; 4])));
		assert_eq!(content.solid_matches_composition(), Some(true));

		// Turning it off keeps the size it has now.
		assert!(content.set_solid_matches_composition(false, [1280.0, 720.0]));
		assert_eq!(content.as_solid([640.0, 360.0]), Some(([1280.0, 720.0], [1.0; 4])));

		// Typing a size fixes it again.
		assert!(content.set_solid_matches_composition(true, [640.0, 360.0]));
		assert!(content.set_solid_size([10.0, 20.0]));
		assert_eq!(content.as_solid([640.0, 360.0]), Some(([10.0, 20.0], [1.0; 4])));
		assert_eq!(content.solid_matches_composition(), Some(false));
		assert!(!InstanceContent::Empty.set_solid_size([1.0, 1.0]));
	}

	/// Solids saved before the flag existed keep their fixed size.
	#[test]
	fn older_solids_read_as_fixed() {
		let content: InstanceContent =
			serde_json::from_str(r#"{"Solid":{"width":10.0,"height":20.0,"color":[1.0,1.0,1.0,1.0]}}"#).unwrap();
		assert_eq!(content, InstanceContent::solid(10.0, 20.0, [1.0; 4]));
		let json = serde_json::to_string(&InstanceContent::composition_solid([4.0, 4.0], [1.0; 4])).unwrap();
		assert_eq!(
			serde_json::from_str::<InstanceContent>(&json)
				.unwrap()
				.solid_matches_composition(),
			Some(true)
		);
	}

	#[test]
	fn solid_color_is_editable_as_fill() {
		let mut content = InstanceContent::solid(100.0, 50.0, [1.0, 0.0, 0.0, 1.0]);
		content.fill_color_mut().expect("solid has a fill")[1] = 1.0;
		assert_eq!(
			content.as_solid([1920.0, 1080.0]),
			Some(([100.0, 50.0], [1.0, 1.0, 0.0, 1.0]))
		);
		assert_eq!(content.kind_label(), "Solid Layer");
	}

	#[test]
	fn animated_opacity_is_clamped() {
		let mut animation = TransformAnimation::default();
		animation.curve_mut(TransformProperty::Opacity).add_key(0.0, 2.0);
		assert_eq!(animation.evaluate(Transform::default(), 0.0).opacity, 1.0);
	}

	#[test]
	fn moving_and_trimming_keep_keys_and_footage_in_place() {
		let mut instance = Instance::new(InstanceId::new(0), NodeId::new(0), "Clip", 1.0, 4.0);
		instance.toggle_key_at(TransformProperty::Opacity, 2.0);
		instance.move_to(3.0);
		assert_eq!(instance.start_time(), 3.0);
		assert_eq!(instance.animation.curve(TransformProperty::Opacity).keys()[0].time, 4.0);

		assert!(instance.trim_in(4.0));
		assert_eq!((instance.start_time(), instance.end_time()), (4.0, 7.0));
		assert_eq!(instance.source_offset, 1.0);
		assert!(instance.trim_out(5.5));
		assert_eq!(instance.end_time(), 5.5);
		assert!(!instance.trim_out(3.0), "out point cannot pass the in point");
		assert_eq!(instance.animation.easy_ease(Some(4.0)), 1);
	}

	#[test]
	fn effect_stack_edits_and_follows_the_layer() {
		let mut instance = Instance::new(InstanceId::new(0), NodeId::new(0), "Clip", 0.0, 4.0);
		let blur = instance.add_effect(EffectKind::GaussianBlur);
		let tint = instance.add_effect(EffectKind::Tint);
		assert_ne!(blur, tint);
		assert!(instance.move_effect(tint, true));
		assert_eq!(instance.effects[0].id, tint);
		assert!(!instance.move_effect(tint, true), "already on top");

		instance.effect_mut(blur).unwrap().toggle_key_at(0, 1.0);
		instance.move_to(2.0);
		assert_eq!(instance.effect(blur).unwrap().key_times().next(), Some(3.0));
		assert!(instance.key_times().any(|time| time == 3.0));

		instance.effect_mut(tint).unwrap().enabled = false;
		let evaluated = instance.effects_at(2.0);
		assert_eq!(evaluated.len(), 1);
		assert_eq!(evaluated[0].kind, EffectKind::GaussianBlur);
		assert!(instance.remove_effect(tint));
		assert!(!instance.remove_effect(tint));
	}

	fn animated_text_layer() -> Instance {
		let mut instance = Instance::new(InstanceId::new(0), NodeId::new(0), "Title", 0.0, 5.0);
		let mut document = TextDocument::new("Hi");
		document.animation.font_size.add_key(1.0, 24.0);
		document.animation.font_size.add_key(2.0, 48.0);
		document.source_text.add_key(1.0, "Hello", Vec::new());
		document.source_text.add_key(3.0, "Bye", Vec::new());
		let mut animator = nade_typography::TextAnimatorPreset::FadeUp.build(0);
		animator.shift_times(1.0);
		document.add_animator(animator);
		instance.set_content(InstanceContent::from_text_document(document));
		instance.toggle_key_at(TransformProperty::Opacity, 1.0);
		instance
	}

	fn sorted_key_times(instance: &Instance) -> Vec<f32> {
		let mut times: Vec<f32> = instance.key_times().collect();
		times.sort_by(f32::total_cmp);
		times.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
		times
	}

	#[test]
	fn keys_at_lists_transform_effect_and_text_keys() {
		let mut instance = animated_text_layer();
		let blur = instance.add_effect(EffectKind::GaussianBlur);
		instance.effect_mut(blur).unwrap().toggle_key_at(0, 1.0);

		let keys = instance.keys_at(1.0);
		assert!(keys.iter().any(|key| matches!(
			key,
			InstanceKey::Transform {
				property: TransformProperty::Opacity,
				..
			}
		)));
		assert!(
			keys.iter()
				.any(|key| matches!(key, InstanceKey::Effect { effect, .. } if *effect == blur))
		);
		assert!(keys.contains(&InstanceKey::Text(TextKeyRef::SourceText { index: 0 })));
		// Font size + animator offset keys.
		let curve_keys = keys
			.iter()
			.filter(|key| matches!(key, InstanceKey::Text(TextKeyRef::Curve { .. })))
			.count();
		assert_eq!(curve_keys, 2);
		assert_eq!(instance.text_keys_at(1.0).len(), 3);
		assert!(instance.has_keys_at(1.0) && instance.has_text_keys_at(3.0));
		assert!(!instance.has_keys_at(2.5) && !instance.has_text_keys_at(2.5));
		assert!(
			Instance::new(InstanceId::new(1), NodeId::new(0), "Null", 0.0, 1.0)
				.text_keys_at(0.0)
				.is_empty()
		);
	}

	#[test]
	fn pinned_key_drag_moves_text_keys_through_neighbours() {
		let mut instance = animated_text_layer();
		assert_eq!(sorted_key_times(&instance), vec![1.0, 2.0, 3.0]);
		let pinned = instance.keys_at(1.0);

		// Like the timeline drag: the pinned handles follow the pointer, clamped by neighbours.
		for time in [1.5, 2.5, 1.25] {
			for key in &pinned {
				instance.move_key(*key, time);
			}
		}
		assert_eq!(sorted_key_times(&instance), vec![1.25, 2.0, 3.0]);
		let document = instance.content().as_text_document().unwrap();
		assert_eq!(document.source_text.keys[0].time, 1.25);
		assert_eq!(document.source_text.keys[0].text, "Hello");
		assert_eq!(document.animation.font_size.keys()[0].time, 1.25);
		assert_eq!(document.animators[0].selector.offset_curve.keys()[0].time, 1.25);
		assert_eq!(
			instance.animation.curve(TransformProperty::Opacity).keys()[0].time,
			1.25
		);

		// Source text keys stop before the next source text key.
		let source = InstanceKey::Text(TextKeyRef::SourceText { index: 0 });
		instance.move_key(source, 5.0);
		let document = instance.content().as_text_document().unwrap();
		assert!(document.source_text.keys[0].time < 3.0);
		assert_eq!(document.source_text.keys[1].text, "Bye");
	}

	#[test]
	fn one_shot_key_moves() {
		let mut instance = animated_text_layer();
		assert_eq!(instance.move_text_keys_at(2.0, 2.5), 2);
		assert_eq!(sorted_key_times(&instance), vec![1.0, 2.5, 3.0]);
		assert_eq!(instance.move_keys_at(1.0, 0.5), 4);
		assert_eq!(sorted_key_times(&instance), vec![0.5, 2.5, 3.0]);
		assert_eq!(instance.move_keys_at(9.0, 1.0), 0);
	}

	#[test]
	fn layer_moves_and_eases_animator_and_source_text_keys() {
		let mut instance = animated_text_layer();
		instance.move_to(2.0);
		assert_eq!(sorted_key_times(&instance), vec![3.0, 4.0, 5.0]);
		let document = instance.content().as_text_document().unwrap();
		assert_eq!(document.animators[0].key_times(), vec![3.0, 4.0]);
		assert_eq!(document.source_text.key_times(), vec![3.0, 5.0]);

		let document = instance.content_mut().text_document_mut().unwrap();
		let offset = &mut document.animators[0].selector.offset_curve;
		let id = offset.keys()[1].id;
		offset.set_interpolation(id, nade_core::Interpolation::Linear);
		// Font size + animator offset at 4.0: text counts once per key time.
		assert_eq!(instance.easy_ease(Some(4.0)), 1);
		let document = instance.content().as_text_document().unwrap();
		let key = document.animators[0].selector.offset_curve.key_at(4.0).unwrap();
		assert_eq!(key.interpolation, nade_core::Interpolation::Bezier);
	}
}
