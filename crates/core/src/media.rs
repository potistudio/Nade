//! Facts about imported media files.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Stream facts probed from a media file on disk.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct MediaInfo {
	/// Picture width in pixels (0 for audio-only files).
	pub width: u32,
	/// Picture height in pixels (0 for audio-only files).
	pub height: u32,
	/// Playable length in seconds. `None` for still images.
	pub duration: Option<f32>,
	/// Average video frame rate. `None` for stills and audio.
	pub fps: Option<f32>,
	pub has_video: bool,
	pub has_audio: bool,
}

impl MediaInfo {
	/// Still image of the given size.
	pub fn still(width: u32, height: u32) -> Self {
		Self {
			width,
			height,
			has_video: true,
			..Self::default()
		}
	}

	/// Whether the file has moving pictures (not a still image).
	pub fn is_moving(&self) -> bool {
		self.has_video && self.duration.is_some()
	}
}

/// Numbered still images played one per composition frame.
///
/// The frames are exactly the files that were imported together. Numbers in
/// `first..=last` that were not imported are listed in `missing`; they show
/// the frame before them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImageSequence {
	/// Folder holding the frames.
	pub directory: PathBuf,
	/// File name before the frame number (`shot_` in `shot_0001.png`).
	pub prefix: String,
	/// File name after the frame number, extension included (`.png`).
	pub suffix: String,
	/// Frame numbers are zero-padded to at least this many digits.
	pub padding: usize,
	pub first: i64,
	pub last: i64,
	/// Sorted, disjoint, inclusive ranges of frame numbers that are absent.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub missing: Vec<[i64; 2]>,
}

impl ImageSequence {
	/// Frames from the first to the last number, missing ones included.
	pub fn frame_count(&self) -> i64 {
		(self.last - self.first + 1).max(1)
	}

	/// Number of absent frames between the first and the last.
	pub fn missing_count(&self) -> i64 {
		self.missing.iter().map(|[from, to]| to - from + 1).sum()
	}

	/// Name for the whole sequence: the text before the frame number without
	/// trailing separators (`shot` for `shot_0001.png`), or the folder name
	/// when that text is empty.
	pub fn base_name(&self) -> String {
		let name = self
			.prefix
			.trim_end_matches(|c: char| matches!(c, '_' | '.' | '-') || c.is_whitespace());
		if !name.is_empty() {
			return name.to_string();
		}
		self.directory
			.file_name()
			.map(|folder| folder.to_string_lossy().into_owned())
			.unwrap_or_else(|| "Image Sequence".to_string())
	}

	/// File names of the whole sequence: `shot_[0001-0240].png`.
	pub fn pattern_name(&self) -> String {
		let padding = self.padding;
		format!(
			"{}[{:0padding$}-{:0padding$}]{}",
			self.prefix, self.first, self.last, self.suffix
		)
	}

	/// Playing time when each frame lasts one frame at `fps`.
	pub fn duration(&self, fps: f32) -> f32 {
		self.frame_count() as f32 / fps.max(1.0)
	}

	/// File of frame `number`.
	pub fn path(&self, number: i64) -> PathBuf {
		self.directory.join(self.file_name(number))
	}

	/// File name of frame `number`.
	pub fn file_name(&self, number: i64) -> String {
		let padding = self.padding;
		format!("{}{number:0padding$}{}", self.prefix, self.suffix)
	}

	/// Frame number shown at the 0-based `index` (clamped to the sequence):
	/// a missing frame shows the frame before it.
	pub fn shown_number(&self, index: i64) -> i64 {
		let number = self.first + index.clamp(0, self.frame_count() - 1);
		match self.missing.iter().find(|[from, to]| (*from..=*to).contains(&number)) {
			Some([from, _]) => from - 1,
			None => number,
		}
	}

	/// Missing frames as 0-based `[from, to]` index ranges (inclusive).
	pub fn missing_indices(&self) -> impl Iterator<Item = [i64; 2]> + '_ {
		self.missing
			.iter()
			.map(|[from, to]| [from - self.first, to - self.first])
	}

	/// Sequence of the frame `numbers` (any order, duplicates ignored).
	/// `None` when `numbers` is empty.
	pub fn from_numbers(
		directory: PathBuf,
		prefix: String,
		suffix: String,
		padding: usize,
		numbers: impl IntoIterator<Item = i64>,
	) -> Option<Self> {
		let mut numbers: Vec<i64> = numbers.into_iter().collect();
		numbers.sort_unstable();
		numbers.dedup();
		let (&first, &last) = (numbers.first()?, numbers.last()?);
		let missing = numbers
			.windows(2)
			.filter(|pair| pair[1] - pair[0] > 1)
			.map(|pair| [pair[0] + 1, pair[1] - 1])
			.collect();
		Some(Self {
			directory,
			prefix,
			suffix,
			padding,
			first,
			last,
			missing,
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn sequence(numbers: &[i64]) -> ImageSequence {
		ImageSequence::from_numbers(
			PathBuf::from("/shots"),
			"shot_".into(),
			".png".into(),
			4,
			numbers.iter().copied(),
		)
		.unwrap()
	}

	#[test]
	fn formats_padded_paths() {
		let sequence = sequence(&[1, 2]);
		assert_eq!(sequence.path(7), PathBuf::from("/shots/shot_0007.png"));
		assert_eq!(sequence.file_name(12345), "shot_12345.png");
		assert_eq!(sequence.pattern_name(), "shot_[0001-0002].png");
	}

	#[test]
	fn gaps_become_missing_ranges() {
		let sequence = sequence(&[10, 4, 5, 9, 5, 12]);
		assert_eq!((sequence.first, sequence.last), (4, 12));
		assert_eq!(sequence.missing, vec![[6, 8], [11, 11]]);
		assert_eq!(sequence.frame_count(), 9);
		assert_eq!(sequence.missing_count(), 4);
		assert_eq!(sequence.missing_indices().collect::<Vec<_>>(), vec![[2, 4], [7, 7]]);
	}

	#[test]
	fn missing_frames_show_the_previous_frame() {
		let sequence = sequence(&[1, 2, 5, 6]);
		assert_eq!(sequence.shown_number(0), 1);
		assert_eq!(sequence.shown_number(1), 2);
		assert_eq!(sequence.shown_number(2), 2);
		assert_eq!(sequence.shown_number(3), 2);
		assert_eq!(sequence.shown_number(4), 5);
		// 範囲外は端のフレームに丸める
		assert_eq!(sequence.shown_number(-3), 1);
		assert_eq!(sequence.shown_number(99), 6);
	}
}
