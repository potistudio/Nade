//! Telling numbered image sequences apart from single files in an import.
//!
//! Only the files the user picked are looked at: the directory is never
//! scanned, so picking one frame imports one still.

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
			Self::Sequence(sequence) => sequence.path(sequence.first),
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
	/// View layers of a multi-layer OpenEXR render, each imported as its own
	/// asset (see [`crate::exr_view_layers`]). Empty for everything else.
	pub view_layers: Vec<String>,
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
	let view_layers = if crate::decode::is_exr(&path) {
		crate::exr::view_layers(&path)?
	} else {
		Vec::new()
	};
	Ok(ProbedSource { info, view_layers })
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
	let start = stem[..end]
		.rfind(|c: char| !c.is_ascii_digit())
		.map_or(0, |index| index + 1);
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
		assert!(probed.view_layers.is_empty());
	}
}
