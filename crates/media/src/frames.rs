//! Decoded frames of image sequences.
//!
//! Frames are kept by file within a memory budget (least recently used ones
//! go first). While a layer plays forward, the next frames are decoded on the
//! rayon pool so playback does not wait on PNG/EXR decoding. A frame whose
//! file changed on disk is decoded again.

use nade_core::ImageSequence;
use nade_core::color::{InputColor, InputColorKey};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use crate::Picture;
use crate::cache::{build_mip, mip_level};

/// Decoded frames kept before the least recently used ones are dropped.
const BUDGET_BYTES: usize = 512 * 1024 * 1024;
/// Upper bound on kept files, failed ones included.
const MAX_ENTRIES: usize = 2048;
/// Frames decoded ahead of a layer that plays forward.
const PREFETCH_FRAMES: i64 = 6;
/// Largest step between two requests still treated as forward playback.
const MAX_PLAY_STEP: i64 = 2;

/// One frame being decoded, shared with the thread decoding it ahead.
#[derive(Default)]
struct Decoding {
	/// Full-size frame (`None` when it failed to load) and the revision of
	/// the file it was read from.
	done: OnceLock<(u64, Option<Arc<Picture>>)>,
	/// A thread took on decoding it.
	started: AtomicBool,
}

type Slot = Arc<Decoding>;
/// Frame file, the OpenEXR layer read from it and how it is interpreted.
type FrameKey = (PathBuf, Option<String>, InputColorKey);

struct Entry {
	slot: Slot,
	/// Halvings of the full frame, level 1 first.
	mips: Vec<Arc<Picture>>,
	last_used: u64,
}

impl Entry {
	fn bytes(&self) -> usize {
		let full = self.slot.done.get().and_then(|(_, picture)| picture.as_ref());
		full.into_iter()
			.chain(&self.mips)
			.map(|picture| picture.byte_size())
			.sum()
	}
}

#[derive(Default)]
pub(crate) struct FrameCache {
	entries: HashMap<FrameKey, Entry>,
	/// Last frame index each layer asked for.
	cursors: HashMap<u64, i64>,
	clock: u64,
	budget: usize,
}

impl FrameCache {
	pub(crate) fn new() -> Self {
		Self {
			budget: BUDGET_BYTES,
			..Self::default()
		}
	}

	/// Frame shown at the 0-based `index` for the layer identified by `key`,
	/// read as `color` says, at a resolution suitable for drawing at `scale`.
	/// `exr_layer` picks the OpenEXR layer to read (`None` for the default
	/// one).
	pub(crate) fn frame(
		&mut self,
		sequence: &ImageSequence,
		exr_layer: Option<&str>,
		color: &InputColor,
		key: u64,
		index: i64,
		scale: f32,
	) -> Option<Arc<Picture>> {
		self.clock += 1;
		let last = self.cursors.insert(key, index);
		if last.is_some_and(|last| index > last && index - last <= MAX_PLAY_STEP) {
			self.prefetch(sequence, exr_layer, color, index);
		}

		let file = (
			sequence.path(sequence.shown_number(index)),
			exr_layer.map(str::to_owned),
			color.key(),
		);
		let (revision, full) = read(&self.touch(&file), &file, color);
		// 先読みが読んでいる間に書き換わっていたら、今のファイルを読む
		let full = if revision == crate::revision::revision(&file.0) {
			full
		} else {
			read(&self.touch(&file), &file, color).1
		}?;
		let picture = self.level(&file, full, mip_level(scale) as usize);
		self.evict();
		Some(picture)
	}

	/// Slot of `file`, marked as just used. A frame read before its file
	/// changed on disk is dropped for an empty slot.
	fn touch(&mut self, file: &FrameKey) -> Slot {
		let clock = self.clock;
		let entry = self.entries.entry(file.clone()).or_insert_with(|| Entry {
			slot: Slot::default(),
			mips: Vec::new(),
			last_used: clock,
		});
		if entry
			.slot
			.done
			.get()
			.is_some_and(|(revision, _)| *revision != crate::revision::revision(&file.0))
		{
			entry.slot = Slot::default();
			entry.mips.clear();
		}
		entry.last_used = clock;
		Arc::clone(&entry.slot)
	}

	/// Starts decoding the frames after `index` that are not decoded yet.
	fn prefetch(&mut self, sequence: &ImageSequence, exr_layer: Option<&str>, color: &InputColor, index: i64) {
		let end = (index + PREFETCH_FRAMES).min(sequence.frame_count() - 1);
		let mut previous = sequence.shown_number(index);
		for ahead in index + 1..=end {
			let number = sequence.shown_number(ahead);
			if number == previous {
				// 欠けたフレームは直前のフレームを使い回すので読む必要がない
				continue;
			}
			previous = number;
			let file = (sequence.path(number), exr_layer.map(str::to_owned), color.key());
			let slot = self.touch(&file);
			// 読み始めたフレームはもう一度は投げない
			if slot.done.get().is_none() && !slot.started.swap(true, Ordering::AcqRel) {
				let color = *color;
				rayon::spawn(move || {
					// 読みかけで止まっても、待っている描画が止まらないよう必ず埋める
					let decoded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode(&file, &color)))
						.unwrap_or((0, None));
					let _ = slot.done.set(decoded);
				});
			}
		}
	}

	/// Mip `level` of the frame `file`, built from `full` when missing.
	fn level(&mut self, file: &FrameKey, full: Arc<Picture>, level: usize) -> Arc<Picture> {
		let Some(entry) = self.entries.get_mut(file) else {
			return full;
		};
		while entry.mips.len() < level {
			let previous = entry.mips.last().unwrap_or(&full);
			if previous.width() <= 1 && previous.height() <= 1 {
				break;
			}
			let smaller = build_mip(previous);
			entry.mips.push(Arc::new(smaller));
		}
		match level {
			0 => full,
			level => Arc::clone(entry.mips.get(level - 1).or(entry.mips.last()).unwrap_or(&full)),
		}
	}

	/// Drops the least recently used frames until the cache fits its budget.
	fn evict(&mut self) {
		let mut total: usize = self.entries.values().map(Entry::bytes).sum();
		if total <= self.budget && self.entries.len() <= MAX_ENTRIES {
			return;
		}
		let mut order: Vec<(u64, FrameKey)> = self
			.entries
			.iter()
			.map(|(file, entry)| (entry.last_used, file.clone()))
			.collect();
		order.sort_unstable_by_key(|(last_used, _)| *last_used);
		for (last_used, file) in order {
			if total <= self.budget && self.entries.len() <= MAX_ENTRIES {
				break;
			}
			// 今描いているフレームは残す
			if last_used == self.clock {
				continue;
			}
			if let Some(entry) = self.entries.remove(&file) {
				total -= entry.bytes();
			}
		}
	}
}

/// The frame of `slot`: decoded already, waited for while a prefetch
/// decodes it, or decoded here. Nothing is decoded while holding the slot,
/// so a thread that helps the rayon pool meanwhile cannot wait on itself.
fn read(slot: &Slot, file: &FrameKey, color: &InputColor) -> (u64, Option<Arc<Picture>>) {
	if let Some(done) = slot.done.get() {
		return done.clone();
	}
	// rayon のワーカーは待たずに自分で読む（待つと先読みを進める手が足りなくなる）
	if slot.started.swap(true, Ordering::AcqRel) && rayon::current_thread_index().is_none() {
		return slot.done.wait().clone();
	}
	let _ = slot.done.set(decode(file, color));
	slot.done.get().cloned().unwrap_or((0, None))
}

fn decode((path, exr_layer, _): &FrameKey, color: &InputColor) -> (u64, Option<Arc<Picture>>) {
	let exr_layer = exr_layer.as_deref();
	let revision = crate::revision::note_read(path);
	let picture = match crate::decode::decode_still(path, exr_layer) {
		Ok(picture) => Some(Arc::new(crate::interpret::interpret(picture, color, exr_layer))),
		Err(error) => {
			tracing::warn!("media: failed to load sequence frame {}: {error:#}", path.display());
			None
		}
	};
	(revision, picture)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Sequence `f_001.png`, `f_002.png`, `f_004.png` of 4×2 frames whose red
	/// channel is the frame number.
	fn sequence_on_disk(name: &str) -> ImageSequence {
		let dir = std::env::temp_dir().join(format!("nade-media-frames-{name}-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let sequence = ImageSequence::from_numbers(dir, "f_".into(), ".png".into(), 3, [1, 2, 4]).unwrap();
		for number in [1, 2, 4] {
			image::RgbaImage::from_pixel(4, 2, image::Rgba([number as u8, 0, 0, 255]))
				.save(sequence.path(number))
				.unwrap();
		}
		sequence
	}

	fn red(picture: &Picture) -> u8 {
		let Picture::Srgb8(image) = picture else {
			panic!("PNG frames stay sRGB");
		};
		image.get_pixel(0, 0).0[0]
	}

	/// Frames read through a color conversion decode on the rayon pool
	/// while others are decoded ahead: playing forward must not stall.
	#[test]
	fn converted_frames_play_forward_without_stalling() {
		let dir = std::env::temp_dir().join(format!("nade-media-frames-stall-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let sequence = ImageSequence::from_numbers(dir, "f_".into(), ".png".into(), 3, 1..=40).unwrap();
		for number in 1..=40 {
			image::RgbaImage::from_pixel(96, 64, image::Rgba([number as u8, 0, 0, 200]))
				.save(sequence.path(number))
				.unwrap();
		}
		let color = InputColor {
			space: nade_core::color::InputColorSpace::AcesCg,
			..InputColor::default()
		};
		let (done, finished) = std::sync::mpsc::channel();
		std::thread::spawn(move || {
			let mut cache = FrameCache::new();
			for index in 0..40 {
				assert!(cache.frame(&sequence, None, &color, 1, index, 1.0).is_some());
			}
			done.send(()).unwrap();
		});
		finished
			.recv_timeout(std::time::Duration::from_secs(60))
			.expect("playback stalled");
	}

	#[test]
	fn missing_frames_hold_the_previous_frame() {
		let sequence = sequence_on_disk("hold");
		let mut cache = FrameCache::new();
		let shown: Vec<u8> = (0..5)
			.map(|index| {
				red(&cache
					.frame(&sequence, None, &InputColor::default(), 1, index, 1.0)
					.expect("frame decodes"))
			})
			.collect();
		assert_eq!(shown, vec![1, 2, 2, 4, 4]);
	}

	#[test]
	fn frames_are_mipmapped() {
		let sequence = sequence_on_disk("mip");
		let mut cache = FrameCache::new();
		assert_eq!(
			cache
				.frame(&sequence, None, &InputColor::default(), 1, 0, 1.0)
				.unwrap()
				.dimensions(),
			(4, 2)
		);
		assert_eq!(
			cache
				.frame(&sequence, None, &InputColor::default(), 1, 0, 0.3)
				.unwrap()
				.dimensions(),
			(2, 1)
		);
		assert_eq!(
			cache
				.frame(&sequence, None, &InputColor::default(), 1, 0, 0.01)
				.unwrap()
				.dimensions(),
			(1, 1)
		);
	}

	#[test]
	fn forward_playback_decodes_ahead() {
		let sequence = sequence_on_disk("ahead");
		let mut cache = FrameCache::new();
		cache.frame(&sequence, None, &InputColor::default(), 7, 0, 1.0);
		cache.frame(&sequence, None, &InputColor::default(), 7, 1, 1.0);
		// 2 の次に見えるのは 4（3 は欠けている）
		let ahead = Arc::clone(&cache.entries[&(sequence.path(4), None, InputColorKey::default())].slot);
		let picture = ahead.done.wait().1.clone().expect("prefetched frame decodes");
		assert_eq!(red(&picture), 4);
		assert!(
			!cache
				.entries
				.contains_key(&(sequence.path(3), None, InputColorKey::default()))
		);
	}

	#[test]
	fn frames_changed_on_disk_are_decoded_again() {
		let sequence = sequence_on_disk("changed");
		let mut cache = FrameCache::new();
		let shown = |cache: &mut FrameCache| {
			red(&cache
				.frame(&sequence, None, &InputColor::default(), 1, 0, 1.0)
				.expect("frame decodes"))
		};
		assert_eq!(shown(&mut cache), 1);
		image::RgbaImage::from_pixel(8, 4, image::Rgba([9, 0, 0, 255]))
			.save(sequence.path(1))
			.unwrap();
		crate::refresh([sequence.path(1).as_path()]);
		assert_eq!(shown(&mut cache), 9);
	}

	#[test]
	fn least_recently_used_frames_are_evicted() {
		let sequence = sequence_on_disk("evict");
		let mut cache = FrameCache::new();
		// 1 フレーム (4×2×4 = 32 バイト) だけ残せる予算
		cache.budget = 32;
		cache.frame(&sequence, None, &InputColor::default(), 1, 0, 1.0);
		cache.frame(&sequence, None, &InputColor::default(), 2, 1, 1.0);
		assert!(
			!cache
				.entries
				.contains_key(&(sequence.path(1), None, InputColorKey::default()))
		);
		assert!(
			cache
				.entries
				.contains_key(&(sequence.path(2), None, InputColorKey::default()))
		);
	}

	#[test]
	fn unreadable_frames_draw_nothing() {
		let sequence = sequence_on_disk("unreadable");
		std::fs::remove_file(sequence.path(2)).unwrap();
		let mut cache = FrameCache::new();
		assert!(
			cache
				.frame(&sequence, None, &InputColor::default(), 1, 1, 1.0)
				.is_none()
		);
		assert_eq!(
			red(&cache.frame(&sequence, None, &InputColor::default(), 1, 0, 1.0).unwrap()),
			1
		);
	}
}
