//! OpenEXR stills, multi-layer files included.
//!
//! The `image` crate only reads channels named exactly `R`, `G`, `B`. Renders
//! from Blender's "OpenEXR MultiLayer" name them after the view layer and the
//! render pass (`Beauty.Combined.R`, `Beauty.Depth.Z`, …), one part per pass.
//! Each pass is named by its channel prefix (`Beauty.Combined`; empty for
//! plain `R`/`G`/`B`); one of them is shown and only its blocks are decoded.

use anyhow::{Context, Result};
use exr::block::chunk::TileCoordinates;
use exr::block::{BlockIndex, UncompressedBlock};
use exr::image::read::image::{LayersReader, ReadLayers};
use exr::image::read::layers::{ChannelsReader, ReadChannels};
use exr::meta::MetaData;
use exr::meta::header::Header;
use exr::prelude::*;
use std::path::Path;

use crate::{LinearImage, Picture};

/// Channels a pass is drawn from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Channels {
	/// Colour (`R`/`G`/`B`, also lower case as in Cryptomatte) or a vector
	/// (`X`/`Y`/`Z`, drawn as colour), with an optional alpha.
	Color { rgb: [String; 3], alpha: Option<String> },
	/// A single channel such as depth (`Z`), drawn as grey.
	Gray(String),
}

/// One drawable pass of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pass {
	/// Index of the part (header) holding the channels.
	part: usize,
	prefix: String,
	channels: Channels,
}

/// Drawable passes of the file in file order.
fn passes_of(meta: &MetaData) -> Vec<Pass> {
	let mut passes = Vec::new();
	for (part, header) in meta.headers.iter().enumerate() {
		if header.deep {
			continue;
		}
		// 同じ接頭辞のチャンネルを、ファイル内の順のまま 1 つのパスにまとめる
		let mut groups: Vec<(String, Vec<String>)> = Vec::new();
		for channel in &header.channels.list {
			let name = channel.name.to_string();
			let prefix = name.rsplit_once('.').map_or("", |(prefix, _)| prefix).to_string();
			match groups.iter_mut().find(|(known, _)| *known == prefix) {
				Some((_, names)) => names.push(name),
				None => groups.push((prefix, vec![name])),
			}
		}
		for (prefix, names) in groups {
			let channel = |suffix: &str| {
				names
					.iter()
					.find(|name| {
						let own = name.rsplit_once('.').map_or(name.as_str(), |(_, own)| own);
						own.eq_ignore_ascii_case(suffix)
					})
					.cloned()
			};
			let color = match (channel("R"), channel("G"), channel("B")) {
				(Some(r), Some(g), Some(b)) => Some([r, g, b]),
				_ => match (channel("X"), channel("Y"), channel("Z")) {
					(Some(x), Some(y), Some(z)) => Some([x, y, z]),
					_ => None,
				},
			};
			let channels = match color {
				Some(rgb) => Channels::Color {
					rgb,
					alpha: channel("A"),
				},
				None if names.len() == 1 => Channels::Gray(names[0].clone()),
				None => continue,
			};
			passes.push(Pass { part, prefix, channels });
		}
	}
	// 別々のパートに同じ名前のチャンネル（どれも素の RGBA など）があれば、パートの名前で分ける
	let names: Vec<String> = passes.iter().map(|pass| pass.prefix.clone()).collect();
	for pass in &mut passes {
		if names.iter().filter(|name| **name == pass.prefix).count() < 2 {
			continue;
		}
		let part = meta.headers[pass.part]
			.own_attributes
			.layer_name
			.as_ref()
			.map(ToString::to_string)
			.unwrap_or_else(|| format!("Part {}", pass.part + 1));
		pass.prefix = if pass.prefix.is_empty() {
			part
		} else {
			format!("{part}.{}", pass.prefix)
		};
	}
	passes
}

/// Whether the pass is a view layer's `Combined` pass.
fn is_combined(prefix: &str) -> bool {
	prefix
		.rsplit('.')
		.next()
		.is_some_and(|pass| pass.eq_ignore_ascii_case("Combined"))
}

/// The pass named `wanted`, or the one shown by default: plain `R`/`G`/`B`
/// first, then the first `Combined` pass, then any other colour pass, then
/// anything (in file order).
fn pass(meta: &MetaData, wanted: Option<&str>) -> Option<Pass> {
	let passes = passes_of(meta);
	if let Some(wanted) = wanted {
		return passes.into_iter().find(|pass| pass.prefix == wanted);
	}
	let rank = |pass: &Pass| match (&pass.channels, pass.prefix.as_str()) {
		(Channels::Color { .. }, "") => 0,
		(Channels::Color { .. }, prefix) if is_combined(prefix) => 1,
		(Channels::Color { .. }, _) => 2,
		(Channels::Gray(_), _) => 3,
	};
	passes.into_iter().min_by_key(rank)
}

/// Passes a multi-layer render can show (`Beauty.Combined`, `Beauty.Depth`,
/// …), in file order. Empty when the file holds a single plain picture; a
/// single named pass is listed, so that a data pass (a depth-only render)
/// is read as one.
pub fn passes(path: &Path) -> Result<Vec<String>> {
	let passes = passes_of(&read_meta(path)?);
	Ok(match passes.as_slice() {
		[] => Vec::new(),
		[only] if only.prefix.is_empty() => Vec::new(),
		_ => passes.into_iter().map(|pass| pass.prefix).collect(),
	})
}

fn read_meta(path: &Path) -> Result<MetaData> {
	MetaData::read_from_file(path, false).with_context(|| format!("reading OpenEXR header of {}", path.display()))
}

/// Size of the display window of the part shown by default.
pub(crate) fn dimensions(path: &Path) -> Result<(u32, u32)> {
	let meta = read_meta(path)?;
	let part = pass(&meta, None).map_or(0, |pass| pass.part);
	let header = meta.headers.get(part).context("OpenEXR file has no parts")?;
	let size = header.shared_attributes.display_window.size;
	Ok((size.width() as u32, size.height() as u32))
}

/// Reads the channels of one part (header) of the file, whichever others
/// hold the same channel names.
struct ReadPart<C> {
	channels: C,
	part: usize,
}

struct PartReader<R> {
	reader: R,
	part: usize,
}

impl<'s, C: ReadChannels<'s>> ReadLayers<'s> for ReadPart<C> {
	type Layers = <C::Reader as ChannelsReader>::Channels;
	type Reader = PartReader<C::Reader>;

	fn create_layers_reader(&'s self, headers: &[Header]) -> exr::error::Result<Self::Reader> {
		let header = headers
			.get(self.part)
			.ok_or_else(|| exr::error::Error::NotSupported("missing part".into()))?;
		Ok(PartReader {
			reader: self.channels.create_channels_reader(header)?,
			part: self.part,
		})
	}
}

impl<R: ChannelsReader> LayersReader for PartReader<R> {
	type Layers = R::Channels;

	fn filter_block(&self, _: &MetaData, tile: TileCoordinates, block: BlockIndex) -> bool {
		block.layer == self.part && self.reader.filter_block(tile)
	}

	fn read_block(&mut self, headers: &[Header], block: UncompressedBlock) -> exr::error::UnitResult {
		self.reader.read_block(&headers[self.part], block)
	}

	fn into_layers(self) -> Self::Layers {
		self.reader.into_channels()
	}
}

/// Premultiplied scene-linear picture of the pass `wanted` (the default one when
/// `None`), over the display window.
pub(crate) fn decode(path: &Path, wanted: Option<&str>) -> Result<Picture> {
	let meta = read_meta(path)?;
	let pass = match wanted {
		Some(wanted) => pass(&meta, Some(wanted)).with_context(|| format!("no pass “{wanted}” in the OpenEXR file"))?,
		None => pass(&meta, None).context("no drawable channels in the OpenEXR file")?,
	};
	let header = &meta.headers[pass.part];
	let display = header.shared_attributes.display_window;
	let (width, height) = (display.size.width(), display.size.height());
	// データウィンドウはディスプレイウィンドウからずれていることがある（オーバースキャン・切り抜き）
	let offset = header.own_attributes.layer_position - display.position;
	let place = move |picture: &mut LinearImage, position: Vec2<usize>, pixel: [f32; 4]| {
		let x = position.x() as i32 + offset.x();
		let y = position.y() as i32 + offset.y();
		if x >= 0 && y >= 0 && (x as usize) < width && (y as usize) < height {
			picture.put(x as u32, y as u32, pixel);
		}
	};
	// 読み込み先はディスプレイウィンドウの大きさで用意する（チャンネルの型はパスごとに異なる）
	let (canvas_width, canvas_height) = (width as u32, height as u32);
	// パスのパートだけを読む（同じチャンネル名のパートが他にあっても）
	let part = pass.part;
	macro_rules! read_part {
		($reader:expr) => {
			ReadPart {
				channels: $reader,
				part,
			}
			.all_attributes()
			.from_file(path)
			.map(|image| image.layer_data.pixels)
		};
	}

	let picture = match &pass.channels {
		Channels::Color { rgb: [r, g, b], alpha } => {
			let reader = read()
				.no_deep_data()
				.largest_resolution_level()
				.specific_channels()
				.required(r.as_str())
				.required(g.as_str())
				.required(b.as_str());
			// アルファの無いパスは不透明
			match alpha {
				Some(alpha) => read_part!(reader.required(alpha.as_str()).collect_pixels(
					move |_, _| LinearImage::new(canvas_width, canvas_height),
					move |picture: &mut LinearImage, position, (r, g, b, a)| place(picture, position, [r, g, b, a]),
				)),
				None => read_part!(reader.collect_pixels(
					move |_, _| LinearImage::new(canvas_width, canvas_height),
					move |picture: &mut LinearImage, position, (r, g, b): (f32, f32, f32)| {
						place(picture, position, [r, g, b, 1.0])
					},
				)),
			}
		}
		Channels::Gray(name) => read_part!(
			read()
				.no_deep_data()
				.largest_resolution_level()
				.specific_channels()
				.required(name.as_str())
				.collect_pixels(
					move |_, _| LinearImage::new(canvas_width, canvas_height),
					move |picture: &mut LinearImage, position, (value,): (f32,)| {
						place(picture, position, [value, value, value, 1.0])
					},
				)
		),
	};
	picture
		.map(Picture::Linear)
		.with_context(|| format!("decoding {}", path.display()))
}

#[cfg(test)]
mod tests {
	use super::*;
	use exr::image::{AnyChannel, AnyChannels, FlatSamples};

	fn channel(name: &str, value: f32) -> AnyChannel<FlatSamples> {
		AnyChannel::new(name, FlatSamples::F32(vec![value; 4 * 2]))
	}

	fn part(name: &str, channels: &[(&str, f32)]) -> Layer<AnyChannels<FlatSamples>> {
		Layer::new(
			(4, 2),
			LayerAttributes::named(name),
			Encoding::FAST_LOSSLESS,
			AnyChannels::sort(channels.iter().map(|(name, value)| channel(name, *value)).collect()),
		)
	}

	/// Parts like a Blender multi-layer render, one per pass.
	fn write_multilayer(path: &Path) {
		let parts = vec![
			part("Beauty.Depth", &[("Beauty.Depth.Z", 2.5)]),
			part(
				"Beauty.Combined",
				&[
					("Beauty.Combined.A", 0.5),
					("Beauty.Combined.B", 0.0),
					("Beauty.Combined.G", 0.125),
					("Beauty.Combined.R", 0.5),
				],
			),
			part(
				"Beauty.Normal",
				&[
					("Beauty.Normal.X", 1.0),
					("Beauty.Normal.Y", 0.0),
					("Beauty.Normal.Z", 0.0),
				],
			),
			part(
				"Beauty.CryptoObject00",
				&[
					("Beauty.CryptoObject00.a", 0.0),
					("Beauty.CryptoObject00.b", 0.0),
					("Beauty.CryptoObject00.g", 1.0),
					("Beauty.CryptoObject00.r", 0.0),
				],
			),
			part(
				"Sky.Environment",
				&[
					("Sky.Environment.B", 1.0),
					("Sky.Environment.G", 0.0),
					("Sky.Environment.R", 0.0),
				],
			),
		];
		Image::from_layers(ImageAttributes::new(IntegerBounds::from_dimensions((4, 2))), parts)
			.write()
			.to_file(path)
			.unwrap();
	}

	fn temp(name: &str) -> std::path::PathBuf {
		let dir = std::env::temp_dir().join(format!("nade-media-exr-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		dir.join(name)
	}

	#[test]
	fn lists_every_pass_and_shows_combined_by_default() {
		let path = temp("multilayer.exr");
		write_multilayer(&path);
		assert_eq!(
			passes(&path).unwrap(),
			[
				"Beauty.Depth",
				"Beauty.Combined",
				"Beauty.Normal",
				"Beauty.CryptoObject00",
				"Sky.Environment"
			]
		);
		assert_eq!(dimensions(&path).unwrap(), (4, 2));
		assert_eq!(decode(&path, None).unwrap().linear_pixel(3, 1), [0.5, 0.125, 0.0, 0.5]);
	}

	#[test]
	fn decodes_the_chosen_pass() {
		let path = temp("passes.exr");
		write_multilayer(&path);
		let pixel = |pass: &str| decode(&path, Some(pass)).unwrap().linear_pixel(0, 0);
		// 1 チャンネルはグレー、XYZ は色、アルファの無いパスは不透明
		assert_eq!(pixel("Beauty.Depth"), [2.5, 2.5, 2.5, 1.0], "depth past 1 is kept");
		assert_eq!(pixel("Beauty.Normal"), [1.0, 0.0, 0.0, 1.0]);
		// Cryptomatte は値をそのまま持つ（α 0 でも色を消さない）
		assert_eq!(pixel("Beauty.CryptoObject00"), [0.0, 1.0, 0.0, 0.0]);
		assert_eq!(pixel("Sky.Environment"), [0.0, 0.0, 1.0, 1.0]);
		assert!(decode(&path, Some("Birds.Combined")).is_err());
	}

	/// Parts holding plain channels each are told apart by their part
	/// name, and a lone named pass is still listed.
	#[test]
	fn parts_with_the_same_channels_are_named_by_part() {
		let path = temp("parts.exr");
		let parts = vec![
			part("left", &[("R", 1.0), ("G", 0.0), ("B", 0.0)]),
			part("right", &[("R", 0.0), ("G", 1.0), ("B", 0.0)]),
		];
		Image::from_layers(ImageAttributes::new(IntegerBounds::from_dimensions((4, 2))), parts)
			.write()
			.to_file(&path)
			.unwrap();
		assert_eq!(passes(&path).unwrap(), ["left", "right"]);
		assert_eq!(
			decode(&path, Some("right")).unwrap().linear_pixel(0, 0),
			[0.0, 1.0, 0.0, 1.0]
		);

		let depth = temp("depth.exr");
		Image::from_layers(
			ImageAttributes::new(IntegerBounds::from_dimensions((4, 2))),
			vec![part("Beauty.Depth", &[("Beauty.Depth.Z", 3.0)])],
		)
		.write()
		.to_file(&depth)
		.unwrap();
		assert_eq!(passes(&depth).unwrap(), ["Beauty.Depth"]);
	}

	#[test]
	fn plain_rgb_files_hold_one_picture() {
		let path = temp("plain.exr");
		image::Rgba32FImage::from_pixel(2, 2, image::Rgba([1.0, 0.0, 0.0, 1.0]))
			.save(&path)
			.unwrap();
		assert!(passes(&path).unwrap().is_empty());
		assert_eq!(decode(&path, None).unwrap().linear_pixel(0, 0), [1.0, 0.0, 0.0, 1.0]);
	}
}
