//! Telling numbered image sequences apart from single files in an import.
//!
//! Only the files the user picked are looked at: the directory is never
//! scanned, so picking one frame imports one still. Once imported, a
//! sequence's folder is looked at again to tell which of its frames are
//! there (see [`frames_on_disk`]).

use anyhow::Result;
use nade_core::{ImageSequence, MediaInfo};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::probe::probe;

/// Extensions whose numbered files are combined into a sequence.
const SEQUENCE_EXTENSIONS: [&str; 2] = ["png", "exr"];
/// Longest digit run read as a frame number (fits in `i64`).
const MAX_DIGITS: usize = 18;

/// One thing to import: a file on its own or a numbered sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportSource {
	File(PathBuf),
	Sequence(ImageSequence),
}

impl ImportSource {
	/// File inspected for the stream facts (the first frame of a sequence).
	pub fn probe_path(&self) -> PathBuf {
		match self {
			Self::File(path) => path.clone(),
			Self::Sequence(sequence) => sequence.path(sequence.shown_number(0)),
		}
	}

	/// File name shown while importing and in messages.
	pub fn display_name(&self) -> String {
		match self {
			Self::File(path) => path
				.file_name()
				.map(|name| name.to_string_lossy().into_owned())
				.unwrap_or_default(),
			Self::Sequence(sequence) => sequence.pattern_name(),
		}
	}
}

fn format_number(number: i64, padding: usize) -> String {
	format!("{number:0padding$}")
}

/// What probing an import source found.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbedSource {
	/// Stream facts (a sequence takes its first frame's size).
	pub info: MediaInfo,
	/// Passes of a multi-layer OpenEXR render (see [`crate::exr_passes`]).
	/// Empty for everything else.
	pub exr_passes: Vec<String>,
}

/// Probes an import source (a sequence through its first frame).
pub fn probe_source(source: &ImportSource) -> Result<ProbedSource> {
	let path = source.probe_path();
	let info = match source {
		ImportSource::File(path) => probe(path)?,
		ImportSource::Sequence(_) => {
			let (width, height) = crate::decode::still_dimensions(&path)?;
			MediaInfo::still(width, height)
		}
	};
	let exr_passes = if crate::decode::is_exr(&path) {
		crate::exr::passes(&path)?
	} else {
		Vec::new()
	};
	Ok(ProbedSource { info, exr_passes })
}

/// A file name split around its frame number.
struct Numbered<'a> {
	prefix: &'a str,
	digits: &'a str,
	/// Text after the number, extension included.
	suffix: &'a str,
}

/// Splits `shot_v002_0001.png` into `shot_v002_`, `0001` and `.png` (the last
/// digit run before the extension). `None` for other extensions or names
/// without a number.
fn split_number(file_name: &str) -> Option<Numbered<'_>> {
	let (stem, extension) = file_name.rsplit_once('.')?;
	if !SEQUENCE_EXTENSIONS
		.iter()
		.any(|known| extension.eq_ignore_ascii_case(known))
	{
		return None;
	}
	let end = stem.rfind(|c: char| c.is_ascii_digit())? + 1;
	// 数字の直前の文字は日本語などの複数バイトのこともある
	let start = stem[..end]
		.char_indices()
		.rev()
		.find(|(_, c)| !c.is_ascii_digit())
		.map_or(0, |(index, c)| index + c.len_utf8());
	let digits = &stem[start..end];
	(digits.len() <= MAX_DIGITS).then_some(Numbered {
		prefix: &stem[..start],
		digits,
		suffix: &file_name[end..],
	})
}

/// Files of one would-be sequence, in pick order.
struct Group {
	directory: PathBuf,
	prefix: String,
	suffix: String,
	/// Picked file and its frame number digits.
	frames: Vec<(PathBuf, String)>,
}

/// Combines picked files that differ only in their frame number into
/// sequences; everything else is imported file by file. Sources keep the
/// order of their first picked file, and a sequence needs two or more frames.
pub fn group_imports(paths: impl IntoIterator<Item = PathBuf>) -> Vec<ImportSource> {
	enum Slot {
		File(PathBuf),
		Group(usize),
	}
	let mut slots = Vec::new();
	let mut groups: Vec<Group> = Vec::new();
	let mut index: HashMap<(PathBuf, String, String), usize> = HashMap::new();

	for path in paths {
		let numbered = path
			.file_name()
			.and_then(|name| name.to_str())
			.and_then(split_number)
			.map(|numbered| {
				(
					numbered.prefix.to_string(),
					numbered.digits.to_string(),
					numbered.suffix.to_string(),
				)
			});
		let Some((prefix, digits, suffix)) = numbered else {
			slots.push(Slot::File(path));
			continue;
		};
		let directory = path.parent().map(Path::to_path_buf).unwrap_or_default();
		let key = (directory.clone(), prefix.clone(), suffix.clone());
		let group = *index.entry(key).or_insert_with(|| {
			groups.push(Group {
				directory,
				prefix,
				suffix,
				frames: Vec::new(),
			});
			slots.push(Slot::Group(groups.len() - 1));
			groups.len() - 1
		});
		groups[group].frames.push((path, digits));
	}

	let mut groups: Vec<Option<Group>> = groups.into_iter().map(Some).collect();
	slots
		.into_iter()
		.flat_map(|slot| match slot {
			Slot::File(path) => vec![ImportSource::File(path)],
			Slot::Group(group) => resolve(groups[group].take().expect("each group has one slot")),
		})
		.collect()
}

/// Sources for one group: one sequence when a single zero-padding writes
/// every picked name back, otherwise one per digit count.
fn resolve(group: Group) -> Vec<ImportSource> {
	if let Some(source) = sequence_of(&group, &group.frames) {
		return vec![source];
	}
	let mut widths: Vec<usize> = group.frames.iter().map(|(_, digits)| digits.len()).collect();
	widths.sort_unstable();
	widths.dedup();
	widths
		.into_iter()
		.flat_map(|width| {
			let frames: Vec<(PathBuf, String)> = group
				.frames
				.iter()
				.filter(|(_, digits)| digits.len() == width)
				.cloned()
				.collect();
			match sequence_of(&group, &frames) {
				Some(source) => vec![source],
				None => frames.into_iter().map(|(path, _)| ImportSource::File(path)).collect(),
			}
		})
		.collect()
}

/// The sequence of `frames`, or the lone file when there is only one frame.
/// `None` when no padding reproduces every name.
fn sequence_of(group: &Group, frames: &[(PathBuf, String)]) -> Option<ImportSource> {
	let padding = frames.iter().map(|(_, digits)| digits.len()).min()?;
	let numbers: Vec<i64> = frames
		.iter()
		.map(|(_, digits)| {
			digits
				.parse()
				.ok()
				.filter(|number| format_number(*number, padding) == *digits)
		})
		.collect::<Option<_>>()?;
	let mut distinct = numbers.clone();
	distinct.sort_unstable();
	distinct.dedup();
	if distinct.len() < 2 {
		// 1 枚だけ選ばれた番号付きファイルは、そのファイルだけを取り込む
		return Some(ImportSource::File(frames[0].0.clone()));
	}
	ImageSequence::from_numbers(
		group.directory.clone(),
		group.prefix.clone(),
		group.suffix.clone(),
		padding,
		numbers,
	)
	.map(ImportSource::Sequence)
}

/// Which frames of an imported sequence its folder holds now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FramesOnDisk {
	/// The sequence as its folder holds it: the range widened to frames
	/// rendered past either end (never narrowed: frames that left the disk,
	/// the first and last included, become missing), and its missing
	/// frames: frames rendered since the import fill their gap, deleted ones
	/// open one.
	pub sequence: ImageSequence,
	/// Any frame of the sequence is there (none: the footage is missing).
	pub found: bool,
}

/// Lists the folder of `sequence` again to tell which of its frames are
/// there (see [`FramesOnDisk`]).
pub fn frames_on_disk(sequence: &ImageSequence) -> std::io::Result<FramesOnDisk> {
	let mut present = Vec::new();
	for entry in std::fs::read_dir(&sequence.directory)? {
		let entry = entry?;
		let name = entry.file_name();
		let Some(name) = name.to_str() else {
			continue;
		};
		let Some(digits) = name
			.strip_prefix(sequence.prefix.as_str())
			.and_then(|rest| rest.strip_suffix(sequence.suffix.as_str()))
		else {
			continue;
		};
		if digits.is_empty() || digits.len() > MAX_DIGITS || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
			continue;
		}
		let Ok(number) = digits.parse::<i64>() else {
			continue;
		};
		// 桁数が違う同じ番号（shot_1.png と shot_0001.png）は別の連番
		if sequence.file_name(number) == name {
			present.push(number);
		}
	}
	let found = !present.is_empty();
	present.sort_unstable();
	present.dedup();
	// 範囲の外に描かれたフレームまで広げる
	let first = present
		.first()
		.map_or(sequence.first, |number| (*number).min(sequence.first));
	let last = present
		.last()
		.map_or(sequence.last, |number| (*number).max(sequence.last));
	// 範囲の両端も、ディスクに無ければ欠け
	let mut missing = Vec::new();
	let mut next = first;
	for number in present {
		if number > next {
			missing.push([next, number - 1]);
		}
		next = number + 1;
	}
	if found && next <= last {
		missing.push([next, last]);
	}
	Ok(FramesOnDisk {
		sequence: ImageSequence {
			first,
			last,
			missing,
			..sequence.clone()
		},
		found,
	})
}

/// The sequence `frame` belongs to, over the frames from `first` to
/// `last`: its folder, the name around its frame number and that number's
/// zero-padding. `None` when `frame` has no frame number.
pub fn sequence_of_frame(frame: &Path, first: i64, last: i64) -> Option<ImageSequence> {
	let numbered = split_number(frame.file_name()?.to_str()?)?;
	Some(ImageSequence {
		directory: frame.parent().map(Path::to_path_buf).unwrap_or_default(),
		prefix: numbered.prefix.to_string(),
		suffix: numbered.suffix.to_string(),
		padding: numbered.digits.len(),
		first,
		last,
		missing: Vec::new(),
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	fn paths(names: &[&str]) -> Vec<PathBuf> {
		names.iter().map(|name| PathBuf::from("/renders").join(name)).collect()
	}

	fn sequence(source: &ImportSource) -> &ImageSequence {
		match source {
			ImportSource::Sequence(sequence) => sequence,
			ImportSource::File(path) => panic!("expected a sequence, got {}", path.display()),
		}
	}

	#[test]
	fn splits_the_last_number_before_the_extension() {
		let numbered = split_number("shot_v002_0001.png").unwrap();
		assert_eq!(
			(numbered.prefix, numbered.digits, numbered.suffix),
			("shot_v002_", "0001", ".png")
		);
		let numbered = split_number("beauty.0042.EXR").unwrap();
		assert_eq!(
			(numbered.prefix, numbered.digits, numbered.suffix),
			("beauty.", "0042", ".EXR")
		);
		let numbered = split_number("0007_final.png").unwrap();
		assert_eq!(
			(numbered.prefix, numbered.digits, numbered.suffix),
			("", "0007", "_final.png")
		);
		let numbered = split_number("背景0001.png").unwrap();
		assert_eq!(
			(numbered.prefix, numbered.digits, numbered.suffix),
			("背景", "0001", ".png")
		);
		assert!(split_number("title.png").is_none());
		assert!(split_number("clip_0001.mov").is_none());
		assert!(split_number("frame_0001234567890123456789.png").is_none());
	}

	#[test]
	fn one_picked_frame_imports_one_file() {
		let sources = group_imports(paths(&["shot_0001.png"]));
		assert_eq!(
			sources,
			vec![ImportSource::File(PathBuf::from("/renders/shot_0001.png"))]
		);
	}

	#[test]
	fn picked_frames_become_one_sequence() {
		let sources = group_imports(paths(&["shot_0003.png", "shot_0001.png", "shot_0002.png"]));
		assert_eq!(sources.len(), 1);
		let sequence = sequence(&sources[0]);
		assert_eq!(sequence.directory, PathBuf::from("/renders"));
		assert_eq!((sequence.prefix.as_str(), sequence.suffix.as_str()), ("shot_", ".png"));
		assert_eq!((sequence.padding, sequence.first, sequence.last), (4, 1, 3));
		assert!(sequence.missing.is_empty());
		assert_eq!(sources[0].display_name(), "shot_[0001-0003].png");
		assert_eq!(sources[0].probe_path(), PathBuf::from("/renders/shot_0001.png"));
	}

	#[test]
	fn unpicked_numbers_are_missing() {
		let sources = group_imports(paths(&["a_01.exr", "a_02.exr", "a_05.exr", "a_09.exr"]));
		let sequence = sequence(&sources[0]);
		assert_eq!((sequence.first, sequence.last), (1, 9));
		assert_eq!(sequence.missing, vec![[3, 4], [6, 8]]);
	}

	#[test]
	fn padding_reproduces_unpadded_and_overflowing_numbers() {
		let unpadded = group_imports(paths(&["f9.png", "f10.png", "f11.png"]));
		assert_eq!(sequence(&unpadded[0]).padding, 1);
		assert_eq!(sequence(&unpadded[0]).file_name(10), "f10.png");

		let overflow = group_imports(paths(&["f9999.png", "f10000.png"]));
		assert_eq!(sequence(&overflow[0]).padding, 4);
		assert_eq!(sequence(&overflow[0]).file_name(9999), "f9999.png");
		assert_eq!(sequence(&overflow[0]).file_name(10000), "f10000.png");
	}

	#[test]
	fn inconsistent_padding_splits_by_digit_count() {
		let sources = group_imports(paths(&["f001.png", "f002.png", "f01.png", "f03.png", "f9.png"]));
		assert_eq!(sources.len(), 3);
		assert_eq!(sources[0], ImportSource::File(PathBuf::from("/renders/f9.png")));
		assert_eq!(sequence(&sources[1]).padding, 2);
		assert_eq!(sequence(&sources[1]).missing, vec![[2, 2]]);
		assert_eq!(sequence(&sources[2]).padding, 3);
	}

	#[test]
	fn different_names_folders_and_types_stay_apart() {
		let mut picked = paths(&["a_0001.png", "a_0002.png", "b_0001.png", "a_0001.exr", "clip.mov"]);
		picked.push(PathBuf::from("/other/a_0003.png"));
		picked.push(PathBuf::from("/renders/a_0003.png"));
		let sources = group_imports(picked);
		assert_eq!(sources.len(), 5);
		assert_eq!(sequence(&sources[0]).last, 3);
		assert_eq!(sources[1], ImportSource::File(PathBuf::from("/renders/b_0001.png")));
		assert_eq!(sources[2], ImportSource::File(PathBuf::from("/renders/a_0001.exr")));
		assert_eq!(sources[3], ImportSource::File(PathBuf::from("/renders/clip.mov")));
		assert_eq!(sources[4], ImportSource::File(PathBuf::from("/other/a_0003.png")));
	}

	#[test]
	fn duplicate_picks_do_not_make_a_sequence() {
		let sources = group_imports(paths(&["shot_0001.png", "shot_0001.png"]));
		assert_eq!(
			sources,
			vec![ImportSource::File(PathBuf::from("/renders/shot_0001.png"))]
		);
	}

	#[test]
	fn frames_on_disk_follow_the_folder() {
		let dir = std::env::temp_dir().join(format!("nade-media-rescan-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let sequence = ImageSequence::from_numbers(dir.clone(), "f_".into(), ".png".into(), 3, [1, 2, 6]).unwrap();
		for number in [1, 2, 6] {
			std::fs::write(sequence.path(number), b"").unwrap();
		}
		// 桁違い・別の名前は数えない
		for name in ["f_4.png", "g_004.png", "f_004.exr"] {
			std::fs::write(dir.join(name), b"").unwrap();
		}
		let missing = |sequence: &ImageSequence| frames_on_disk(sequence).unwrap().sequence.missing;
		assert_eq!(missing(&sequence), vec![[3, 5]]);

		// 描き上がったフレームは埋まり、消したフレームは欠ける
		std::fs::write(sequence.path(4), b"").unwrap();
		std::fs::remove_file(sequence.path(2)).unwrap();
		assert_eq!(missing(&sequence), vec![[2, 3], [5, 5]]);
		assert!(frames_on_disk(&sequence).unwrap().found);

		// 範囲の両端が消えても欠けとして数える
		std::fs::remove_file(sequence.path(1)).unwrap();
		std::fs::remove_file(sequence.path(6)).unwrap();
		assert_eq!(missing(&sequence), vec![[1, 3], [5, 6]]);
		let gone = ImageSequence {
			missing: missing(&sequence),
			..sequence.clone()
		};
		assert_eq!(
			ImportSource::Sequence(gone).probe_path(),
			sequence.path(4),
			"read from a frame that is there"
		);
		std::fs::write(sequence.path(1), b"").unwrap();
		std::fs::write(sequence.path(6), b"").unwrap();

		// 範囲の外に描かれたフレームまで広がる（欠けを挟んでも）
		std::fs::write(sequence.path(9), b"").unwrap();
		std::fs::write(sequence.path(0), b"").unwrap();
		let grown = frames_on_disk(&sequence).unwrap().sequence;
		assert_eq!((grown.first, grown.last), (0, 9));
		assert_eq!(grown.missing, vec![[2, 3], [5, 5], [7, 8]]);
		assert!(sequence.grows_into(&grown) && !grown.grows_into(&sequence));
		std::fs::remove_file(sequence.path(9)).unwrap();
		std::fs::remove_file(sequence.path(0)).unwrap();

		// 1 枚も無ければ素材が見つからない
		for number in [1, 4, 6] {
			std::fs::remove_file(sequence.path(number)).unwrap();
		}
		assert!(!frames_on_disk(&sequence).unwrap().found);
		let elsewhere = ImageSequence {
			directory: dir.join("moved"),
			..sequence
		};
		assert!(frames_on_disk(&elsewhere).is_err());
	}

	#[test]
	fn a_picked_frame_gives_its_sequence() {
		let sequence = sequence_of_frame(Path::new("/renders/v002/shot_v002_0007.exr"), 1, 240).unwrap();
		assert_eq!(sequence.directory, Path::new("/renders/v002"));
		assert_eq!(sequence.path(1), Path::new("/renders/v002/shot_v002_0001.exr"));
		assert_eq!(sequence.frame_count(), 240);
		assert!(sequence_of_frame(Path::new("/renders/plate.png"), 1, 2).is_none());
	}

	#[test]
	fn probes_the_first_frame_size() {
		let dir = std::env::temp_dir().join(format!("nade-media-sequence-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		for number in [1, 2] {
			image::RgbaImage::new(6, 4)
				.save(dir.join(format!("s_{number:03}.png")))
				.unwrap();
		}
		let sources = group_imports([dir.join("s_001.png"), dir.join("s_002.png")]);
		let probed = probe_source(&sources[0]).expect("first frame probes");
		assert_eq!((probed.info.width, probed.info.height), (6, 4));
		assert!(!probed.info.is_moving());
		assert!(probed.exr_passes.is_empty());
	}
}
