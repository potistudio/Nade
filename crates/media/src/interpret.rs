//! Footage interpretation: decoded pixel values, as the file stores them →
//! the working space's premultiplied scene-linear Rec.709 light (see
//! [`nade_core::color::InputColor`]).

use half::f16;
use nade_color::DisplayTransform;
use nade_core::color::{AlphaMode, ColorView, InputColor, InputColorSpace, srgb_to_linear};
use rayon::prelude::*;

use crate::{LinearImage, Picture};

/// `picture`, decoded as stored, read as `color` says. `exr_layer` is the
/// OpenEXR pass it was decoded from (data passes stay as they are).
/// Pictures already in the working space keep their storage; 8-bit sRGB
/// footage stays 8-bit.
pub(crate) fn interpret(mut picture: Picture, color: &InputColor, exr_layer: Option<&str>) -> Picture {
	let (alpha, space, view) = resolve(&picture, color, exr_layer);
	if let Picture::Yuv(frame) = &picture {
		return Picture::Yuv(frame.read_as(space, view));
	}
	if keeps_color(&picture, space, view) {
		apply_alpha(&mut picture, alpha);
		return picture;
	}
	let display = view.map(|view| DisplayTransform::new(&view));
	let (width, height) = picture.dimensions();
	let pixels = (0..width as usize * height as usize).into_par_iter().map(|index| {
		let (x, y) = ((index % width as usize) as u32, (index / width as usize) as u32);
		let value = match &picture {
			Picture::Srgb8(image) => image.get_pixel(x, y).0.map(|byte| f32::from(byte) / 255.0),
			Picture::Linear(image) => image.texel(x, y),
			Picture::Yuv(_) => unreachable!("read as it is above"),
		};
		convert(value, alpha, space, display.as_ref())
	});
	Picture::Linear(LinearImage::from_pixels(width, height, pixels))
}

/// Whether [`interpret`] would give `picture` back as it is: it is in the
/// working space already, its alpha premultiplied or every pixel opaque.
/// `opaque` tells that the footage has no alpha channel; without it every
/// pixel is looked at.
pub(crate) fn leaves_alone(picture: &Picture, color: &InputColor, exr_layer: Option<&str>, opaque: bool) -> bool {
	let (alpha, space, view) = resolve(picture, color, exr_layer);
	keeps_color(picture, space, view) && (alpha == AlphaMode::Premultiplied || opaque || is_opaque(picture))
}

fn resolve(
	picture: &Picture,
	color: &InputColor,
	exr_layer: Option<&str>,
) -> (AlphaMode, InputColorSpace, Option<ColorView>) {
	let float = matches!(picture, Picture::Linear(_));
	let data = exr_layer.is_some_and(nade_core::is_data_pass);
	let (space, view) = color.resolve(float, data);
	// Blender の表が見つからないビューは掛けない（インスペクターが「無しで読む」と知らせる）
	let view = view.filter(|view| !DisplayTransform::new(view).falls_back());
	(color.resolve_alpha(float, data), space, view)
}

/// Whether the picture's values are the working space's already.
fn keeps_color(picture: &Picture, space: InputColorSpace, view: Option<ColorView>) -> bool {
	view.is_none()
		&& match picture {
			Picture::Srgb8(_) | Picture::Yuv(_) => space == InputColorSpace::Srgb,
			Picture::Linear(_) => space.is_identity(),
		}
}

fn is_opaque(picture: &Picture) -> bool {
	match picture {
		Picture::Srgb8(image) => image.pixels().all(|pixel| pixel[3] == u8::MAX),
		Picture::Linear(image) => image.pixels().iter().all(|pixel| pixel[3] == f16::ONE),
		Picture::Yuv(_) => true,
	}
}

/// Alpha stored as `alpha` → premultiplied, in place.
fn apply_alpha(picture: &mut Picture, alpha: AlphaMode) {
	match (picture, alpha) {
		(_, AlphaMode::Premultiplied | AlphaMode::Auto) | (Picture::Yuv(_), _) => {}
		(Picture::Srgb8(image), AlphaMode::Straight) => crate::decode::premultiply(image),
		(Picture::Srgb8(image), AlphaMode::Ignore) => {
			for pixel in image.pixels_mut() {
				pixel[3] = u8::MAX;
			}
		}
		(Picture::Linear(image), AlphaMode::Straight) => image.pixels_mut().par_iter_mut().for_each(|pixel| {
			if pixel[3] != f16::ONE {
				let alpha = pixel[3].to_f32();
				for channel in &mut pixel[..3] {
					*channel = f16::from_f32(channel.to_f32() * alpha);
				}
			}
		}),
		(Picture::Linear(image), AlphaMode::Ignore) => {
			for pixel in image.pixels_mut() {
				pixel[3] = f16::ONE;
			}
		}
	}
}

/// One pixel value in `space`, its alpha stored as `alpha` → premultiplied
/// working light, through the input view when there is one.
#[inline]
pub(crate) fn convert(
	[r, g, b, a]: [f32; 4],
	alpha: AlphaMode,
	space: InputColorSpace,
	display: Option<&DisplayTransform>,
) -> [f32; 4] {
	// 非線形な変換は乗算を外した色に掛ける（Blender と同じく、α が 0 か 1 のときは外さない）
	let (straight, a) = match alpha {
		AlphaMode::Ignore => ([r, g, b], 1.0),
		AlphaMode::Straight => ([r, g, b], a),
		AlphaMode::Premultiplied | AlphaMode::Auto if a > 0.0 && a < 1.0 => ([r / a, g / a, b / a], a),
		AlphaMode::Premultiplied | AlphaMode::Auto => ([r, g, b], a),
	};
	let mut linear = space.to_linear_rec709(straight);
	if let Some(display) = display {
		linear = display.display(linear).map(srgb_to_linear);
	}
	let keep = a >= 1.0 || (a <= 0.0 && alpha != AlphaMode::Straight);
	let [r, g, b] = if keep { linear } else { linear.map(|value| value * a) };
	[r, g, b, a]
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_core::color::ViewTransform;

	fn linear(pixel: [f32; 4]) -> Picture {
		Picture::Linear(LinearImage::from_pixel(1, 1, pixel))
	}

	#[test]
	fn working_space_pictures_are_left_alone() {
		let auto = InputColor::default();
		let srgb = Picture::Srgb8(image::RgbaImage::from_pixel(1, 1, image::Rgba([10, 20, 30, 255])));
		assert_eq!(interpret(srgb.clone(), &auto, None), srgb);
		assert_eq!(
			interpret(linear([4.0, 0.5, 0.0, 1.0]), &auto, None),
			linear([4.0, 0.5, 0.0, 1.0])
		);
	}

	/// Straight alpha is multiplied in, premultiplied kept, ignored alpha
	/// dropped; data passes are values, never color over alpha.
	#[test]
	fn alpha_is_read_as_the_footage_stores_it() {
		let alpha = |alpha| InputColor {
			alpha,
			..InputColor::default()
		};
		let srgb = || Picture::Srgb8(image::RgbaImage::from_pixel(1, 1, image::Rgba([200, 100, 0, 128])));
		let bytes = |picture: Picture| {
			let Picture::Srgb8(image) = picture else {
				panic!("8-bit sRGB footage stays 8-bit");
			};
			image.get_pixel(0, 0).0
		};
		// 8 ビットは自動でストレート
		assert_eq!(
			bytes(interpret(srgb(), &InputColor::default(), None)),
			[100, 50, 0, 128]
		);
		assert_eq!(
			bytes(interpret(srgb(), &alpha(AlphaMode::Straight), None)),
			[100, 50, 0, 128]
		);
		assert_eq!(
			bytes(interpret(srgb(), &alpha(AlphaMode::Premultiplied), None)),
			[200, 100, 0, 128]
		);
		assert_eq!(
			bytes(interpret(srgb(), &alpha(AlphaMode::Ignore), None)),
			[200, 100, 0, 255]
		);

		// float は自動で乗算済み
		let half = || linear([0.5, 0.25, 0.0, 0.5]);
		assert_eq!(interpret(half(), &InputColor::default(), None), half());
		assert_eq!(
			interpret(half(), &alpha(AlphaMode::Straight), None),
			linear([0.25, 0.125, 0.0, 0.5])
		);
		assert_eq!(
			interpret(half(), &alpha(AlphaMode::Ignore), None),
			linear([0.5, 0.25, 0.0, 1.0])
		);
		assert_eq!(
			interpret(half(), &alpha(AlphaMode::Straight), Some("Beauty.Depth")),
			half()
		);

		// 色を変換するときも同じ: ストレートの色を変換してから掛ける
		let as_linear = InputColor {
			space: InputColorSpace::LinearRec709,
			alpha: AlphaMode::Straight,
			..InputColor::default()
		};
		let read = interpret(srgb(), &as_linear, None).linear_pixel(0, 0);
		assert!((read[0] - 200.0 / 255.0 * 128.0 / 255.0).abs() < 1e-3, "{read:?}");
		let clear = interpret(linear([1.0, 1.0, 1.0, 0.0]), &as_linear, None).linear_pixel(0, 0);
		assert_eq!(clear, [0.0, 0.0, 0.0, 0.0]);
	}

	#[test]
	fn opaque_or_premultiplied_pictures_are_left_alone() {
		let straight = InputColor::default();
		let opaque = Picture::Srgb8(image::RgbaImage::from_pixel(2, 1, image::Rgba([10, 20, 30, 255])));
		assert!(leaves_alone(&opaque, &straight, None, false));
		let half = Picture::Srgb8(image::RgbaImage::from_pixel(2, 1, image::Rgba([10, 20, 30, 128])));
		assert!(!leaves_alone(&half, &straight, None, false));
		assert!(
			leaves_alone(&half, &straight, None, true),
			"known opaque footage is not looked at"
		);
		let premultiplied = InputColor {
			alpha: AlphaMode::Premultiplied,
			..InputColor::default()
		};
		assert!(leaves_alone(&half, &premultiplied, None, false));
		let as_linear = InputColor {
			space: InputColorSpace::LinearRec709,
			..premultiplied
		};
		assert!(!leaves_alone(&opaque, &as_linear, None, true));
	}

	#[test]
	fn spaces_convert_into_rec709() {
		let as_linear = InputColor {
			space: InputColorSpace::LinearRec709,
			view: None,
			..InputColor::default()
		};
		let srgb = Picture::Srgb8(image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 128, 0, 255])));
		let read = interpret(srgb, &as_linear, None);
		assert!(
			(read.linear_pixel(0, 0)[1] - 128.0 / 255.0).abs() < 1e-3,
			"8-bit values read as linear"
		);

		let acescg = InputColor {
			space: InputColorSpace::AcesCg,
			view: None,
			..InputColor::default()
		};
		let red = interpret(linear([1.0, 0.0, 0.0, 1.0]), &acescg, None).linear_pixel(0, 0);
		assert!((red[0] - 1.705).abs() < 1e-2 && red[1] < 0.0, "{red:?}");
		// データのパスは色として扱わない
		assert_eq!(
			interpret(linear([1.0, 0.0, 0.0, 1.0]), &acescg, Some("Beauty.Depth")),
			linear([1.0, 0.0, 0.0, 1.0])
		);
	}

	#[test]
	fn converted_pixels_keep_their_places() {
		let picture = image::RgbaImage::from_fn(257, 131, |x, y| {
			image::Rgba([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255])
		});
		let as_linear = InputColor {
			space: InputColorSpace::LinearRec709,
			..InputColor::default()
		};
		let read = interpret(Picture::Srgb8(picture.clone()), &as_linear, None);
		assert_eq!(read.dimensions(), (257, 131));
		for (x, y, pixel) in picture.enumerate_pixels() {
			let expected = pixel.0.map(|byte| f16::from_f32(f32::from(byte) / 255.0).to_f32());
			assert_eq!(read.linear_pixel(x, y), expected, "at {x}, {y}");
		}
	}

	/// The input view brings footage in as it is shown: bright light rolls
	/// off below 1, and half-covered pixels keep their alpha.
	#[test]
	fn input_views_tone_map_the_footage() {
		let toned = InputColor {
			space: InputColorSpace::Auto,
			view: Some(ColorView {
				transform: ViewTransform::PbrNeutral,
				..ColorView::default()
			}),
			..InputColor::default()
		};
		let bright = interpret(linear([8.0, 8.0, 8.0, 1.0]), &toned, None).linear_pixel(0, 0);
		assert!(bright[0] > 0.9 && bright[0] <= 1.0, "{bright:?}");
		let half = interpret(linear([4.0, 4.0, 4.0, 0.5]), &toned, None).linear_pixel(0, 0);
		assert!((half[0] - bright[0] * 0.5).abs() < 1e-2 && half[3] == 0.5, "{half:?}");
	}
}
