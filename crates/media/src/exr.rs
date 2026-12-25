//! OpenEXR stills, multi-layer files included.
//!
//! The `image` crate only reads channels named exactly `R`, `G`, `B`. Renders
//! from Blender's "OpenEXR MultiLayer" name them `Beauty.Combined.R` and so on,
//! one part per view layer, so the layer to show is picked here and only its
//! blocks are decoded. A layer is named by its channel prefix
//! (`Beauty.Combined`; empty for plain `R`/`G`/`B`).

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

/// Colour layers of the file in file order: each part's channel prefixes
/// that have `R`, `G` and `B` channels.
fn color_layers(meta: &MetaData) -> Vec<(String, ColorLayer)> {
	let mut layers = Vec::new();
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
			let layer = ColorLayer {
				part,
				rgb: [r, g, b],
				alpha: channel("A"),
			};
			layers.push((prefix.to_string(), layer));
		}
	}
	layers
}

/// Whether the layer prefix is a view layer's `Combined` pass.
fn is_combined(prefix: &str) -> bool {
	prefix
		.rsplit('.')
		.next()
		.is_some_and(|pass| pass.eq_ignore_ascii_case("Combined"))
}

/// The layer named `wanted`, or the one to show by default: plain
/// `R`/`G`/`B` first, then the first `Combined` render pass, then any other
/// colour layer (in file order).
fn color_layer(meta: &MetaData, wanted: Option<&str>) -> Option<ColorLayer> {
	let layers = color_layers(meta);
	if let Some(wanted) = wanted {
		return layers
			.into_iter()
			.find(|(prefix, _)| prefix == wanted)
			.map(|(_, layer)| layer);
	}
	let rank = |prefix: &str| match prefix {
		"" => 0,
		prefix if is_combined(prefix) => 1,
		_ => 2,
	};
	layers
		.into_iter()
		.min_by_key(|(prefix, _)| rank(prefix))
		.map(|(_, layer)| layer)
}

/// The pass to show for each view layer of a multi-layer render, in file
/// order: its `Combined` pass (`Beauty.Combined`, …). A view layer rendered
/// with a transparent film for its background only (an empty `Combined`)
/// shows its `Environment` pass instead. Empty when the file has plain
/// `R`/`G`/`B` channels or fewer than two view layers, since it then shows
/// one picture anyway.
pub fn view_layers(path: &Path) -> Result<Vec<String>> {
	let meta = read_meta(path)?;
	let layers = color_layers(&meta);
	if layers.iter().any(|(prefix, _)| prefix.is_empty()) {
		return Ok(Vec::new());
	}
	let prefixes: Vec<&str> = layers.iter().map(|(prefix, _)| prefix.as_str()).collect();
	let mut shown: Vec<String> = Vec::new();
	for &prefix in &prefixes {
		if !is_combined(prefix) || shown.iter().any(|layer| layer == prefix) {
			continue;
		}
		let environment = format!("{}.Environment", view_layer_name(prefix));
		// 透過フィルムで背景だけを描いたビューレイヤーは Combined が空になり、絵は Environment に入る
		let layer = if prefixes.contains(&environment.as_str()) && is_blank(path, prefix)? {
			environment
		} else {
			prefix.to_string()
		};
		shown.push(layer);
	}
	if shown.len() < 2 {
		shown.clear();
	}
	Ok(shown)
}

/// Whether the layer draws nothing at all.
fn is_blank(path: &Path, layer: &str) -> Result<bool> {
	Ok(decode(path, Some(layer))?.pixels().all(|pixel| pixel.0 == [0; 4]))
}

/// View layer a layer belongs to: `Beauty` for `Beauty.Combined`.
pub fn view_layer_name(layer: &str) -> &str {
	layer.rsplit_once('.').map_or(layer, |(view_layer, _)| view_layer)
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

/// Premultiplied sRGB picture of the colour layer `wanted` (the default one
/// when `None`), over the display window.
pub(crate) fn decode(path: &Path, wanted: Option<&str>) -> Result<Picture> {
	let meta = read_meta(path)?;
	let layer = match wanted {
		Some(wanted) => {
			color_layer(&meta, Some(wanted)).with_context(|| format!("no layer “{wanted}” in the OpenEXR file"))?
		}
		None => color_layer(&meta, None).context("no RGB layer in the OpenEXR file")?,
	};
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

	/// Parts like a Blender multi-layer render: a mist pass first, then two
	/// view layers with their combined passes.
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
		let sky = Layer::new(
			size,
			LayerAttributes::named("Sky"),
			Encoding::FAST_LOSSLESS,
			AnyChannels::sort(smallvec![
				channel("Sky.Combined.B", 1.0),
				channel("Sky.Combined.G", 0.0),
				channel("Sky.Combined.R", 0.0),
				channel("Sky.Environment.B", 1.0),
				channel("Sky.Environment.G", 1.0),
				channel("Sky.Environment.R", 1.0),
			]),
		);
		// 透過フィルムで背景だけを描いたビューレイヤー（Combined は空）
		let stars = Layer::new(
			size,
			LayerAttributes::named("Stars"),
			Encoding::FAST_LOSSLESS,
			AnyChannels::sort(smallvec![
				channel("Stars.Combined.A", 0.0),
				channel("Stars.Combined.B", 0.0),
				channel("Stars.Combined.G", 0.0),
				channel("Stars.Combined.R", 0.0),
				channel("Stars.Environment.B", 0.0),
				channel("Stars.Environment.G", 1.0),
				channel("Stars.Environment.R", 0.0),
			]),
		);
		Image::from_layers(
			ImageAttributes::new(IntegerBounds::from_dimensions(size)),
			vec![mist, beauty, sky, stars],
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

		let layer = color_layer(&read_meta(&path).unwrap(), None).unwrap();
		assert_eq!(layer.part, 1);
		assert_eq!(layer.rgb[0], "Beauty.Combined.R");
		assert_eq!(layer.alpha.as_deref(), Some("Beauty.Combined.A"));

		assert_eq!(dimensions(&path).unwrap(), (4, 2));
		let picture = decode(&path, None).unwrap();
		assert_eq!(picture.dimensions(), (4, 2));
		// 乗算済み (0.5, 0.1079, 0, 0.5) → 赤 1.0 / 緑 ≒ sRGB 0.5 を半透明で
		assert_eq!(picture.get_pixel(3, 1).0, [128, 64, 0, 128]);

		// ビューレイヤーごとに Combined だけを挙げる（Environment などのパスは含めない）
		let layers = view_layers(&path).unwrap();
		assert_eq!(layers, ["Beauty.Combined", "Sky.Combined", "Stars.Environment"]);
		assert_eq!(view_layer_name(&layers[1]), "Sky");
		assert_eq!(view_layer_name(&layers[2]), "Stars");
		assert_eq!(
			decode(&path, Some("Stars.Environment")).unwrap().get_pixel(0, 0).0,
			[0, 255, 0, 255]
		);
		assert_eq!(
			decode(&path, Some("Sky.Combined")).unwrap().get_pixel(0, 0).0,
			[0, 0, 255, 255]
		);
		assert!(decode(&path, Some("Birds.Combined")).is_err());
	}

	#[test]
	fn plain_rgb_wins_over_passes() {
		let dir = std::env::temp_dir().join(format!("nade-media-exr-plain-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("plain.exr");
		image::Rgba32FImage::from_pixel(2, 2, image::Rgba([1.0, 0.0, 0.0, 1.0]))
			.save(&path)
			.unwrap();
		let layer = color_layer(&read_meta(&path).unwrap(), None).unwrap();
		assert_eq!(layer.rgb, ["R", "G", "B"].map(String::from));
		assert_eq!(decode(&path, None).unwrap().get_pixel(0, 0).0, [255, 0, 0, 255]);
		assert!(view_layers(&path).unwrap().is_empty());
	}
}
