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
	/// The video is known to have no alpha channel. `false` for anything
	/// else, projects saved before this was probed included.
	#[serde(default)]
	pub opaque: bool,
	/// How the video stores its pictures, where they can be taken as they
	/// are (opaque, in a common YUV format).
	#[serde(default)]
	pub yuv: Option<YuvFormat>,
	/// The video is HEVC (H.265).
	#[serde(default)]
	pub hevc: bool,
}

/// How the planes of a YUV video are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct YuvFormat {
	pub chroma: Chroma,
	/// Bits per sample: 8, 10, 12 or 16.
	pub depth: u8,
	pub matrix: YuvMatrix,
	/// Codes span the whole range, instead of 16–235 (240 for color).
	pub full_range: bool,
}

/// Resolution of the two color planes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Chroma {
	/// Half the columns and rows.
	C420,
	/// Half the columns.
	C422,
	/// Every pixel.
	C444,
}

/// Weights that made Y, U and V out of RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum YuvMatrix {
	Bt601,
	Bt709,
	/// Non-constant luminance.
	Bt2020,
}

impl Chroma {
	/// Columns and rows of pixels per color sample.
	pub fn step(self) -> [u32; 2] {
		match self {
			Self::C420 => [2, 2],
			Self::C422 => [2, 1],
			Self::C444 => [1, 1],
		}
	}
}

impl YuvFormat {
	pub fn sample_bytes(&self) -> usize {
		if self.depth > 8 { 2 } else { 1 }
	}

	/// Y, U and V codes → encoded RGB (`0..=1`): for each channel, what the
	/// three codes are multiplied with and what is added.
	pub fn to_rgb(&self) -> [[f32; 4]; 3] {
		let (red, blue) = match self.matrix {
			YuvMatrix::Bt601 => (0.299, 0.114),
			YuvMatrix::Bt709 => (0.2126, 0.0722),
			YuvMatrix::Bt2020 => (0.2627, 0.0593),
		};
		let green = 1.0 - red - blue;
		// 8 ビットのコード値で決められた範囲を、深さに合わせて広げる
		let codes = f64::from(1u32 << self.depth);
		let unit = codes / 256.0;
		let (black, luma, chroma) = if self.full_range {
			(0.0, 1.0 / (codes - 1.0), 1.0 / (codes - 1.0))
		} else {
			(16.0 * unit, 1.0 / (219.0 * unit), 1.0 / (224.0 * unit))
		};
		let middle = codes / 2.0;
		let row = |u: f64, v: f64| {
			let (u, v) = (u * chroma, v * chroma);
			[luma, u, v, -black * luma - middle * (u + v)].map(|value| value as f32)
		};
		[
			row(0.0, 2.0 * (1.0 - red)),
			row(-2.0 * blue * (1.0 - blue) / green, -2.0 * red * (1.0 - red) / green),
			row(2.0 * (1.0 - blue), 0.0),
		]
	}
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
	/// Whether `other` names the same frame files (its missing frames
	/// aside): same folder, name around the number and frame range.
	pub fn same_frames(&self, other: &Self) -> bool {
		self.same_files(other) && self.first == other.first && self.last == other.last
	}

	/// Whether `other` is this sequence as the folder holds it now: the same
	/// files, its range the same or wider (frames rendered past either end).
	pub fn grows_into(&self, other: &Self) -> bool {
		self.same_files(other) && other.first <= self.first && other.last >= self.last
	}

	/// Same folder, name around the number and padding: frames of one
	/// sequence, whatever range is read of it.
	fn same_files(&self, other: &Self) -> bool {
		self.directory == other.directory
			&& self.prefix == other.prefix
			&& self.suffix == other.suffix
			&& self.padding == other.padding
	}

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
	/// a missing frame shows the frame before it, or the one after the gap
	/// when the sequence starts missing.
	pub fn shown_number(&self, index: i64) -> i64 {
		let number = self.first + index.clamp(0, self.frame_count() - 1);
		match self.missing.iter().find(|[from, to]| (*from..=*to).contains(&number)) {
			Some([from, to]) if *from <= self.first => to + 1,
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

/// Name of an OpenEXR pass for display: `Beauty › Combined` for
/// `Beauty.Combined` (plain `R`/`G`/`B` channels have an empty name).
pub fn exr_pass_label(pass: &str) -> String {
	if pass.is_empty() {
		"RGBA".to_string()
	} else {
		pass.replace('.', " › ")
	}
}

/// Layer name for `pass` of the asset named `base`: `render · Beauty › Depth`.
pub fn exr_layer_name(base: &str, pass: &str) -> String {
	format!("{base} · {}", exr_pass_label(pass))
}

/// Whether `pass` holds data rather than color (depth, normals, vectors,
/// object indices, Cryptomatte): such passes are always read as Non-Color.
pub fn is_data_pass(pass: &str) -> bool {
	let name = pass.rsplit('.').next().unwrap_or(pass).to_ascii_lowercase();
	const DATA: [&str; 10] = [
		"depth",
		"z",
		"mist",
		"normal",
		"vector",
		"position",
		"uv",
		"indexob",
		"indexma",
		"denoising normal",
	];
	DATA.contains(&name.as_str()) || name.starts_with("crypto") || name == "denoising depth"
}

/// Pass a layer shows unless told otherwise: plain `R`/`G`/`B`, else the
/// first `Combined` pass, else the first pass that is not data, else the
/// first pass. The decoder and the panels both go by it.
pub fn default_exr_pass(passes: &[String]) -> Option<&String> {
	let combined = |pass: &&String| {
		pass.rsplit('.')
			.next()
			.is_some_and(|name| name.eq_ignore_ascii_case("Combined"))
	};
	passes
		.iter()
		.find(|pass| pass.is_empty())
		.or_else(|| passes.iter().find(combined))
		.or_else(|| passes.iter().find(|pass| !is_data_pass(pass)))
		.or_else(|| passes.first())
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
	fn names_and_picks_exr_passes() {
		assert_eq!(exr_pass_label("Beauty.Combined"), "Beauty › Combined");
		assert_eq!(exr_pass_label(""), "RGBA");
		let passes = ["Beauty.Depth", "Beauty.Combined", "Sky.Combined"].map(String::from);
		assert_eq!(default_exr_pass(&passes).map(String::as_str), Some("Beauty.Combined"));
		assert_eq!(default_exr_pass(&passes[..1]).map(String::as_str), Some("Beauty.Depth"));
		let passes = ["Beauty.Depth", "Beauty.Diffuse"].map(String::from);
		assert_eq!(default_exr_pass(&passes).map(String::as_str), Some("Beauty.Diffuse"));
		assert_eq!(default_exr_pass(&[]), None);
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
		// 頭が欠けていれば、欠けの後の最初のフレーム
		let late = ImageSequence {
			missing: vec![[1, 2]],
			..sequence
		};
		assert_eq!(late.shown_number(0), 3);
		assert_eq!(late.shown_number(3), 4);
	}

	#[test]
	fn data_passes_are_told_from_color() {
		for pass in ["Beauty.Depth", "Birds.CryptoObject00", "ViewLayer.Normal", "Vector"] {
			assert!(is_data_pass(pass), "{pass}");
		}
		for pass in [
			"Beauty.Combined",
			"Sky.Environment",
			"",
			"Beauty.Noisy Image",
			"DiffCol",
		] {
			assert!(!is_data_pass(pass), "{pass}");
		}
	}
}
