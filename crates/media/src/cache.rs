//! Per-thread cache of decoded stills, sequence frames and running video
//! decoders.

use nade_core::color::{InputColor, InputColorKey};
use nade_core::{Chroma, ImageSequence, MediaInfo, YuvFormat};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::Picture;
use crate::frames::FrameCache;
use crate::video::VideoDecoder;

/// Coarsest mip level kept for stills and decoded video.
const MAX_LEVEL: u32 = 4;
/// Renders a video decoder may stay unused before its process is stopped.
const VIDEO_IDLE_RENDERS: u64 = 120;
/// Decoded stills kept before the least recently drawn ones are dropped.
const STILL_BUDGET_BYTES: usize = 512 * 1024 * 1024;

/// Mip level (number of halvings) good enough for drawing at `scale`.
pub fn mip_level(scale: f32) -> u32 {
	if !scale.is_finite() || scale <= 0.0 {
		return MAX_LEVEL;
	}
	if scale >= 0.5 {
		return 0;
	}
	((1.0 / scale).log2().floor() as u32).min(MAX_LEVEL)
}

/// Next mip level: `picture` halved in both directions.
pub(crate) fn build_mip(picture: &Picture) -> Picture {
	picture.half_size()
}

fn level_size(width: u32, height: u32, level: u32) -> (u32, u32) {
	((width >> level).max(1), (height >> level).max(1))
}

struct VideoSlot {
	decoder: VideoDecoder,
	level: u32,
	/// Planes the decoder was asked for.
	yuv: Option<YuvFormat>,
	/// Revision of the file the decoder reads.
	revision: u64,
	last_used: u64,
	interpreted: Option<Interpreted>,
}

/// The last decoded video frame, read as the input color says.
struct Interpreted {
	/// The frame as it was decoded.
	source: Arc<Picture>,
	color: InputColorKey,
	/// Whether the footage was known to have no alpha channel.
	opaque: bool,
	picture: Arc<Picture>,
}

/// Mip chain of a premultiplied still (`None` when the file failed to load),
/// and the revision of the file it was read from.
struct StillChain {
	revision: u64,
	chain: Option<Vec<Arc<Picture>>>,
	/// Render that last drew it.
	last_used: u64,
}

impl StillChain {
	fn bytes(&self) -> usize {
		self.chain.iter().flatten().map(|picture| picture.byte_size()).sum()
	}
}

/// Decoded footage shared by consecutive renders on one thread.
pub struct MediaCache {
	/// Mip chains of premultiplied stills by file, OpenEXR layer and input
	/// color.
	stills: HashMap<(PathBuf, Option<String>, InputColorKey), StillChain>,
	frames: FrameCache,
	videos: HashMap<(PathBuf, u64), VideoSlot>,
	renders: u64,
}

impl Default for MediaCache {
	fn default() -> Self {
		Self::new()
	}
}

impl MediaCache {
	pub fn new() -> Self {
		Self {
			stills: HashMap::new(),
			frames: FrameCache::new(),
			videos: HashMap::new(),
			renders: 0,
		}
	}

	/// Premultiplied still picture suitable for drawing at `scale`, read as
	/// `color` says. `exr_layer` picks the OpenEXR layer to read (`None` for
	/// the default one).
	pub fn still(
		&mut self,
		path: &Path,
		exr_layer: Option<&str>,
		color: &InputColor,
		scale: f32,
	) -> Option<Arc<Picture>> {
		let renders = self.renders;
		let still = self
			.stills
			.entry((path.to_path_buf(), exr_layer.map(str::to_owned), color.key()))
			.or_insert_with(|| load_still(path, exr_layer, color));
		// ディスク上で変わっていたら読み直す
		if still.revision != crate::revision::revision(path) {
			*still = load_still(path, exr_layer, color);
		}
		still.last_used = renders;
		let chain = still.chain.as_mut()?;
		let level = mip_level(scale) as usize;
		while chain.len() <= level {
			let previous = chain.last().expect("chain starts with the full picture");
			if previous.width() <= 1 && previous.height() <= 1 {
				break;
			}
			let smaller = build_mip(previous);
			chain.push(Arc::new(smaller));
		}
		chain.get(level).or(chain.last()).cloned()
	}

	/// Frame at the 0-based `index` of an image sequence for the layer
	/// identified by `key` (a missing frame shows the one before it), read as
	/// `color` says, at a resolution suitable for drawing at `scale`.
	pub fn sequence_frame(
		&mut self,
		sequence: &ImageSequence,
		exr_layer: Option<&str>,
		color: &InputColor,
		key: u64,
		index: i64,
		scale: f32,
	) -> Option<Arc<Picture>> {
		self.frames.frame(sequence, exr_layer, color, key, index, scale)
	}

	/// Video frame at `source_time` for the layer identified by `key`, decoded
	/// at a resolution suitable for drawing at `scale` and read as `color`
	/// says.
	pub fn video_frame(
		&mut self,
		path: &Path,
		key: u64,
		info: &MediaInfo,
		color: &InputColor,
		source_time: f32,
		scale: f32,
	) -> Option<Arc<Picture>> {
		if info.width == 0 || info.height == 0 {
			return None;
		}
		let level = mip_level(scale);
		// 縮めた絵は色差も同じ大きさで受け取る（元の色差の細かさが残る）
		let yuv = info.yuv.map(|format| match level {
			0 => format,
			_ => YuvFormat {
				chroma: Chroma::C444,
				..format
			},
		});
		// ハードウェアで明らかに軽くなるのは、どの GPU も扱える 4:2:0 10 ビットの HEVC
		let hardware = info.hevc
			&& info
				.yuv
				.is_some_and(|format| format.chroma == Chroma::C420 && format.depth == 10);
		let renders = self.renders;
		let decoder = || {
			let revision = crate::revision::note_read(path);
			let decoder = VideoDecoder::new(
				path,
				info.fps.unwrap_or(30.0),
				info.duration,
				level_size(info.width, info.height, level),
			)
			.with_yuv(yuv)
			.with_hardware(hardware);
			(decoder, revision)
		};
		let slot = self.videos.entry((path.to_path_buf(), key)).or_insert_with(|| {
			let (decoder, revision) = decoder();
			VideoSlot {
				decoder,
				level,
				yuv,
				revision,
				last_used: renders,
				interpreted: None,
			}
		});
		// 解像度や画素形式が変わったか、ファイルが書き換わったら開き直す
		if slot.level != level || slot.yuv != yuv || slot.revision != crate::revision::revision(path) {
			(slot.decoder, slot.revision) = decoder();
			slot.level = level;
			slot.yuv = yuv;
			slot.interpreted = None;
		}
		slot.last_used = renders;
		let frame = slot.decoder.frame_at(source_time)?;
		// 止まっている間は同じフレームが返るので、解釈し直さない
		let key = color.key();
		if let Some(known) = &slot.interpreted
			&& Arc::ptr_eq(&known.source, &frame)
			&& known.color == key
			&& known.opaque == info.opaque
		{
			return Some(Arc::clone(&known.picture));
		}
		// 動画は乗算されていない α で届く。不透明ならそのまま使う
		let picture = if crate::interpret::leaves_alone(&frame, color, None, info.opaque) {
			Arc::clone(&frame)
		} else {
			Arc::new(crate::interpret::interpret((*frame).clone(), color, None))
		};
		slot.interpreted = Some(Interpreted {
			source: frame,
			color: key,
			opaque: info.opaque,
			picture: Arc::clone(&picture),
		});
		Some(picture)
	}

	/// Call once per rendered frame: stops decoders that went unused.
	pub fn finish_render(&mut self) {
		self.renders += 1;
		let renders = self.renders;
		self.videos
			.retain(|_, slot| renders.saturating_sub(slot.last_used) <= VIDEO_IDLE_RENDERS);
		self.evict_stills(STILL_BUDGET_BYTES);
	}

	/// Drops the least recently drawn stills until they fit `budget` (an
	/// input exposure dragged through many values leaves one per value).
	/// What the last render drew stays.
	fn evict_stills(&mut self, budget: usize) {
		let mut total: usize = self.stills.values().map(StillChain::bytes).sum();
		if total <= budget {
			return;
		}
		let mut order: Vec<_> = self
			.stills
			.iter()
			.map(|(key, still)| (still.last_used, key.clone()))
			.collect();
		order.sort_unstable_by_key(|(last_used, _)| *last_used);
		let drawn = self.renders.saturating_sub(1);
		for (last_used, key) in order {
			if total <= budget || last_used >= drawn {
				break;
			}
			if let Some(still) = self.stills.remove(&key) {
				total -= still.bytes();
			}
		}
	}
}

fn load_still(path: &Path, exr_layer: Option<&str>, color: &InputColor) -> StillChain {
	let revision = crate::revision::note_read(path);
	let chain = match crate::decode::decode_still(path, exr_layer) {
		Ok(picture) => Some(vec![Arc::new(crate::interpret::interpret(picture, color, exr_layer))]),
		Err(error) => {
			tracing::warn!("media: failed to load {}: {error:#}", path.display());
			None
		}
	};
	StillChain {
		revision,
		chain,
		last_used: 0,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn picks_mip_levels() {
		assert_eq!(mip_level(1.0), 0);
		assert_eq!(mip_level(0.5), 0);
		assert_eq!(mip_level(0.49), 1);
		assert_eq!(mip_level(0.25), 2);
		assert_eq!(mip_level(0.01), MAX_LEVEL);
		assert_eq!(mip_level(0.0), MAX_LEVEL);
	}

	#[test]
	fn stills_are_premultiplied_and_mipmapped() {
		let dir = std::env::temp_dir().join(format!("nade-media-still-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("half.png");
		image::RgbaImage::from_pixel(8, 4, image::Rgba([200, 100, 0, 128]))
			.save(&path)
			.unwrap();

		let mut cache = MediaCache::new();
		let full = cache
			.still(&path, None, &InputColor::default(), 1.0)
			.expect("png loads");
		assert_eq!(full.dimensions(), (8, 4));
		let Picture::Srgb8(image) = &*full else {
			panic!("8-bit footage stays sRGB");
		};
		assert_eq!(image.get_pixel(0, 0).0, [100, 50, 0, 128]);
		assert_eq!(
			cache
				.still(&path, None, &InputColor::default(), 0.25)
				.expect("mip")
				.dimensions(),
			(2, 1)
		);
		assert!(
			cache
				.still(&dir.join("missing.png"), None, &InputColor::default(), 1.0)
				.is_none()
		);
	}

	#[test]
	fn stills_past_the_budget_are_dropped_oldest_first() {
		let dir = std::env::temp_dir().join(format!("nade-media-still-budget-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("plate.png");
		image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]))
			.save(&path)
			.unwrap();
		let mut cache = MediaCache::new();
		// 露出を変えるたびに別の読み方として残る
		for stops in 0..5 {
			let color = InputColor {
				view: Some(nade_core::color::ColorView {
					exposure: stops as f32,
					..nade_core::color::ColorView::default()
				}),
				..InputColor::default()
			};
			cache.still(&path, None, &color, 1.0).expect("png loads");
			cache.finish_render();
		}
		assert_eq!(cache.stills.len(), 5);
		let one = cache.stills.values().next().unwrap().bytes();
		cache.evict_stills(one * 2);
		assert_eq!(cache.stills.len(), 2);
		let mut kept: Vec<u64> = cache.stills.values().map(|still| still.last_used).collect();
		kept.sort_unstable();
		assert_eq!(kept, [3, 4], "the latest draws stay");
	}

	#[test]
	fn stills_changed_on_disk_are_read_again() {
		let dir = std::env::temp_dir().join(format!("nade-media-still-changed-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("frame.png");
		let red = |cache: &mut MediaCache| {
			let picture = cache
				.still(&path, None, &InputColor::default(), 1.0)
				.expect("png loads");
			let Picture::Srgb8(image) = &*picture else {
				panic!("8-bit footage stays sRGB");
			};
			image.get_pixel(0, 0).0[0]
		};
		image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 0, 0, 255]))
			.save(&path)
			.unwrap();
		let mut cache = MediaCache::new();
		assert_eq!(red(&mut cache), 10);

		// 書き出し直し（大きさも変えて、更新時刻の粒度によらず変わったと分かるようにする）
		image::RgbaImage::from_pixel(4, 4, image::Rgba([20, 0, 0, 255]))
			.save(&path)
			.unwrap();
		// 他のテストの reload_all が先に気づくこともあるので、結果ではなく読み直されたことを見る
		crate::refresh([path.as_path()]);
		assert_eq!(red(&mut cache), 20);
	}

	#[test]
	fn video_decoders_are_reused_and_evicted() {
		let Some(path) = crate::video::tests::numbered_clip() else {
			return;
		};
		let info = MediaInfo {
			width: 64,
			height: 36,
			duration: Some(2.0),
			fps: Some(30.0),
			has_video: true,
			..MediaInfo::default()
		};
		let mut cache = MediaCache::new();
		assert_eq!(
			cache
				.video_frame(&path, 1, &info, &InputColor::default(), 0.0, 1.0)
				.unwrap()
				.dimensions(),
			(64, 36)
		);
		assert_eq!(
			cache
				.video_frame(&path, 1, &info, &InputColor::default(), 0.1, 0.3)
				.unwrap()
				.dimensions(),
			(32, 18)
		);
		assert_eq!(cache.videos.len(), 1);
		for _ in 0..=VIDEO_IDLE_RENDERS + 1 {
			cache.finish_render();
		}
		assert!(cache.videos.is_empty());
	}

	/// Footage without an alpha channel is not searched for transparency;
	/// footage with one still has it multiplied in.
	#[test]
	fn video_alpha_is_read_where_there_is_one() {
		let (Some(clear), Some(solid)) = (
			crate::video::tests::red_clip("yuva420p"),
			crate::video::tests::red_clip("yuv420p"),
		) else {
			return;
		};
		let color = InputColor::default();
		let mut cache = MediaCache::new();
		let mut pixel = |path: &Path, info: &MediaInfo| {
			let picture = cache.video_frame(path, 1, info, &color, 0.0, 1.0).unwrap();
			let rgb = match &*picture {
				Picture::Yuv(frame) => frame.rgb(),
				_ => &picture,
			};
			let Picture::Srgb8(image) = &**rgb else {
				panic!("video read as sRGB stays 8-bit");
			};
			image.get_pixel(32, 18).0
		};

		let solid_info = crate::probe(&solid).unwrap();
		assert!(solid_info.opaque && solid_info.yuv.is_some());
		let [red, .., alpha] = pixel(&solid, &solid_info);
		assert!(red > 245 && alpha == 255, "red {red}, alpha {alpha}");

		let clear_info = crate::probe(&clear).unwrap();
		assert!(!clear_info.opaque && clear_info.yuv.is_none());
		// ファイルが差し替わり、事実があとから届いたとき: 止まっているフレームも読み直す
		let stale = MediaInfo {
			opaque: true,
			..clear_info
		};
		assert!(pixel(&clear, &stale)[0] > 245);
		let [red, .., alpha] = pixel(&clear, &clear_info);
		assert!(
			red.abs_diff(127) <= 3 && alpha.abs_diff(127) <= 2,
			"red {red}, alpha {alpha}"
		);
	}
}
