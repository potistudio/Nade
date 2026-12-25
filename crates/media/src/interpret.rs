//! Footage interpretation: decoded pixel values → the working space's
//! premultiplied scene-linear Rec.709 light (see
//! [`nade_core::color::InputColor`]).

use nade_color::DisplayTransform;
use nade_core::color::{InputColor, InputColorSpace, srgb_to_linear};
use rayon::prelude::*;

use crate::{LinearImage, Picture};

/// `picture` read as `color` says. `exr_layer` is the OpenEXR pass it was
/// decoded from (data passes stay as they are). Pictures already in the
/// working space come back untouched; 8-bit sRGB footage stays 8-bit.
pub(crate) fn interpret(picture: Picture, color: &InputColor, exr_layer: Option<&str>) -> Picture {
	let float = matches!(picture, Picture::Linear(_));
	let data = exr_layer.is_some_and(nade_core::is_data_pass);
	let (space, view) = color.resolve(float, data);
	let unchanged = view.is_none()
		&& match &picture {
			Picture::Srgb8(_) => space == InputColorSpace::Srgb,
			Picture::Linear(_) => space.is_identity(),
		};
	if unchanged {
		return picture;
	}
	let display = view.map(|view| DisplayTransform::new(&view));
	let (width, height) = picture.dimensions();
	let pixels = (0..width as usize * height as usize)
		.into_par_iter()
		.map(|index| {
			let (x, y) = ((index % width as usize) as u32, (index / width as usize) as u32);
			let value = match &picture {
				Picture::Srgb8(image) => image.get_pixel(x, y).0.map(|byte| f32::from(byte) / 255.0),
				Picture::Linear(image) => image.texel(x, y),
			};
			convert(value, space, display.as_ref())
		})
		.collect();
	Picture::Linear(LinearImage::from_pixels(width, height, pixels))
}

/// One premultiplied pixel value in `space` → premultiplied working light,
/// through the input view when there is one.
#[inline]
fn convert([r, g, b, a]: [f32; 4], space: InputColorSpace, display: Option<&DisplayTransform>) -> [f32; 4] {
	// 非線形な変換は乗算を外した色に掛ける（Blender と同じく、α が 0 か 1 のときは外さない）
	let divide = a > 0.0 && a < 1.0;
	let straight = if divide { [r / a, g / a, b / a] } else { [r, g, b] };
	let mut linear = space.to_linear_rec709(straight);
	if let Some(display) = display {
		linear = display.display(linear).map(srgb_to_linear);
	}
	let [r, g, b] = if divide { linear.map(|value| value * a) } else { linear };
	[r, g, b, a]
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_core::color::{ColorView, ViewTransform};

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

	#[test]
	fn spaces_convert_into_rec709() {
		let as_linear = InputColor {
			space: InputColorSpace::LinearRec709,
			view: None,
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
		};
		let red = interpret(linear([1.0, 0.0, 0.0, 1.0]), &acescg, None).linear_pixel(0, 0);
		assert!((red[0] - 1.705).abs() < 1e-2 && red[1] < 0.0, "{red:?}");
		// データのパスは色として扱わない
		assert_eq!(
			interpret(linear([1.0, 0.0, 0.0, 1.0]), &acescg, Some("Beauty.Depth")),
			linear([1.0, 0.0, 0.0, 1.0])
		);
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
		};
		let bright = interpret(linear([8.0, 8.0, 8.0, 1.0]), &toned, None).linear_pixel(0, 0);
		assert!(bright[0] > 0.9 && bright[0] <= 1.0, "{bright:?}");
		let half = interpret(linear([4.0, 4.0, 4.0, 0.5]), &toned, None).linear_pixel(0, 0);
		assert!((half[0] - bright[0] * 0.5).abs() < 1e-2 && half[3] == 0.5, "{half:?}");
	}
}
