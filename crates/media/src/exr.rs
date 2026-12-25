//! OpenEXR stills, multi-layer files included.
//!
//! The `image` crate only reads channels named exactly `R`, `G`, `B`. Renders
//! from Blender's "OpenEXR MultiLayer" name them `Beauty.Combined.R` and so on,
//! one part per view layer, so the layer to show is picked here and only its
//! blocks are decoded.

use anyhow::{Context, Result};
use exr::meta::MetaData;
use exr::prelude::*;
use std::path::Path;

use crate::Picture;
use crate::decode::linear_premultiplied_to_srgb;

/// Channels of the colour layer chosen in one part of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ColorLayer {
	/// Index of the part (header) holding the channels.
	part: usize,
	rgb: [String; 3],
	alpha: Option<String>,
}

/// Picks the layer to show: plain `R`/`G`/`B` first, then a `Combined`
/// render pass, then any other layer with colour channels (in file order).
fn color_layer(meta: &MetaData) -> Option<ColorLayer> {
	let mut best: Option<(u8, ColorLayer)> = None;
	for (part, header) in meta.headers.iter().enumerate() {
		if header.deep {
			continue;
		}
		let names: Vec<String> = header
			.channels
			.list
			.iter()
			.map(|channel| channel.name.to_string())
			.collect();
		let mut prefixes: Vec<&str> = names
			.iter()
			.map(|name| name.rsplit_once('.').map_or("", |(prefix, _)| prefix))
			.collect();
		prefixes.dedup();
		for prefix in prefixes {
			let channel = |suffix: &str| {
				let name = if prefix.is_empty() {
					suffix.to_string()
				} else {
					format!("{prefix}.{suffix}")
				};
				names.contains(&name).then_some(name)
			};
			let (Some(r), Some(g), Some(b)) = (channel("R"), channel("G"), channel("B")) else {
				continue;
			};
			let pass = prefix.rsplit('.').next().unwrap_or(prefix);
			let rank = if prefix.is_empty() {
				0
			} else if pass.eq_ignore_ascii_case("Combined") {
				1
			} else {
				2
			};
			if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
				let layer = ColorLayer {
					part,
					rgb: [r, g, b],
					alpha: channel("A"),
				};
				best = Some((rank, layer));
			}
		}
	}
	best.map(|(_, layer)| layer)
}

fn read_meta(path: &Path) -> Result<MetaData> {
	MetaData::read_from_file(path, false).with_context(|| format!("reading OpenEXR header of {}", path.display()))
}

/// Size of the display window of the file.
pub(crate) fn dimensions(path: &Path) -> Result<(u32, u32)> {
	let meta = read_meta(path)?;
	let header = meta.headers.first().context("OpenEXR file has no parts")?;
	let size = header.shared_attributes.display_window.size;
	Ok((size.width() as u32, size.height() as u32))
}

/// Premultiplied sRGB picture of the colour layer, over the display window.
pub(crate) fn decode(path: &Path) -> Result<Picture> {
	let meta = read_meta(path)?;
	let layer = color_layer(&meta).context("no RGB layer in the OpenEXR file")?;
	let header = &meta.headers[layer.part];
	let display = header.shared_attributes.display_window;
	let (width, height) = (display.size.width(), display.size.height());
	// データウィンドウはディスプレイウィンドウからずれていることがある（オーバースキャン・切り抜き）
	let offset = header.own_attributes.layer_position - display.position;

	let [r, g, b] = layer.rgb;
	let image = read()
		.no_deep_data()
		.largest_resolution_level()
		.specific_channels()
		.required(r.as_str())
		.required(g.as_str())
		.required(b.as_str())
		.optional(layer.alpha.as_deref().unwrap_or("A"), 1.0_f32)
		.collect_pixels(
			move |_size, _channels| Picture::new(width as u32, height as u32),
			move |picture: &mut Picture, position: Vec2<usize>, (r, g, b, a): (f32, f32, f32, f32)| {
				let x = position.x() as i32 + offset.x();
				let y = position.y() as i32 + offset.y();
				if x >= 0 && y >= 0 && (x as usize) < width && (y as usize) < height {
					picture.put_pixel(
						x as u32,
						y as u32,
						image::Rgba(linear_premultiplied_to_srgb([r, g, b, a])),
					);
				}
			},
		)
		.first_valid_layer()
		.all_attributes()
		.from_file(path)
		.with_context(|| format!("decoding {}", path.display()))?;
	Ok(image.layer_data.channel_data.pixels)
}

#[cfg(test)]
mod tests {
	use super::*;
	use exr::image::{AnyChannel, AnyChannels, FlatSamples};
	use smallvec::smallvec;

	fn channel(name: &str, value: f32) -> AnyChannel<FlatSamples> {
		AnyChannel::new(name, FlatSamples::F32(vec![value; 4 * 2]))
	}

	/// Two parts like a Blender multi-layer render: a mist pass first, then
	/// the view layer with its combined pass.
	fn write_multilayer(path: &Path) {
		let size = (4, 2);
		let mist = Layer::new(
			size,
			LayerAttributes::named("Mist"),
			Encoding::FAST_LOSSLESS,
			AnyChannels::sort(smallvec![channel("Mist.Mist.Z", 0.5)]),
		);
		let beauty = Layer::new(
			size,
			LayerAttributes::named("Beauty"),
			Encoding::FAST_LOSSLESS,
			AnyChannels::sort(smallvec![
				channel("Beauty.Combined.A", 0.5),
				channel("Beauty.Combined.B", 0.0),
				channel("Beauty.Combined.G", 0.1079),
				channel("Beauty.Combined.R", 0.5),
				channel("Beauty.Normal.X", 9.0),
				channel("Beauty.Normal.Y", 9.0),
			]),
		);
		Image::from_layers(
			ImageAttributes::new(IntegerBounds::from_dimensions(size)),
			vec![mist, beauty],
		)
		.write()
		.to_file(path)
		.unwrap();
	}

	#[test]
	fn reads_the_combined_pass_of_multilayer_files() {
		let dir = std::env::temp_dir().join(format!("nade-media-exr-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("multilayer.exr");
		write_multilayer(&path);

		let layer = color_layer(&read_meta(&path).unwrap()).unwrap();
		assert_eq!(layer.part, 1);
		assert_eq!(layer.rgb[0], "Beauty.Combined.R");
		assert_eq!(layer.alpha.as_deref(), Some("Beauty.Combined.A"));

		assert_eq!(dimensions(&path).unwrap(), (4, 2));
		let picture = decode(&path).unwrap();
		assert_eq!(picture.dimensions(), (4, 2));
		// 乗算済み (0.5, 0.1079, 0, 0.5) → 赤 1.0 / 緑 ≒ sRGB 0.5 を半透明で
		assert_eq!(picture.get_pixel(3, 1).0, [128, 64, 0, 128]);
	}

	#[test]
	fn plain_rgb_wins_over_passes() {
		let dir = std::env::temp_dir().join(format!("nade-media-exr-plain-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("plain.exr");
		image::Rgba32FImage::from_pixel(2, 2, image::Rgba([1.0, 0.0, 0.0, 1.0]))
			.save(&path)
			.unwrap();
		let layer = color_layer(&read_meta(&path).unwrap()).unwrap();
		assert_eq!(layer.rgb, ["R", "G", "B"].map(String::from));
		assert_eq!(decode(&path).unwrap().get_pixel(0, 0).0, [255, 0, 0, 255]);
	}
}
