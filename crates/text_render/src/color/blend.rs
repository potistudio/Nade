//! The composite modes of `COLR` v1 (W3C Compositing and Blending Level 1), on premultiplied
//! colors.

use skrifa::color::CompositeMode;

/// `source` composited onto `backdrop`.
pub(super) fn composite(mode: CompositeMode, source: [f32; 4], backdrop: [f32; 4]) -> [f32; 4] {
	let (s, b) = (source[3], backdrop[3]);
	// Porter-Duff: how much of the source and of the backdrop is kept.
	let (keep_source, keep_backdrop) = match mode {
		CompositeMode::Clear => (0.0, 0.0),
		CompositeMode::Src => (1.0, 0.0),
		CompositeMode::Dest => (0.0, 1.0),
		CompositeMode::SrcOver => (1.0, 1.0 - s),
		CompositeMode::DestOver => (1.0 - b, 1.0),
		CompositeMode::SrcIn => (b, 0.0),
		CompositeMode::DestIn => (0.0, s),
		CompositeMode::SrcOut => (1.0 - b, 0.0),
		CompositeMode::DestOut => (0.0, 1.0 - s),
		CompositeMode::SrcAtop => (b, 1.0 - s),
		CompositeMode::DestAtop => (1.0 - b, s),
		CompositeMode::Xor => (1.0 - b, 1.0 - s),
		CompositeMode::Plus => (1.0, 1.0),
		_ => return blend(mode, source, backdrop),
	};
	std::array::from_fn(|channel| (source[channel] * keep_source + backdrop[channel] * keep_backdrop).min(1.0))
}

/// Source-over with the overlap of both colors mixed by `mode`.
fn blend(mode: CompositeMode, source: [f32; 4], backdrop: [f32; 4]) -> [f32; 4] {
	let (s, b) = (source[3], backdrop[3]);
	let straight = |color: [f32; 4]| -> [f32; 3] {
		std::array::from_fn(|channel| {
			if color[3] > 0.0 {
				(color[channel] / color[3]).min(1.0)
			} else {
				0.0
			}
		})
	};
	let (cs, cb) = (straight(source), straight(backdrop));
	let mixed = match mode {
		CompositeMode::HslHue => set_luminosity(set_saturation(cs, saturation(cb)), luminosity(cb)),
		CompositeMode::HslSaturation => set_luminosity(set_saturation(cb, saturation(cs)), luminosity(cb)),
		CompositeMode::HslColor => set_luminosity(cs, luminosity(cb)),
		CompositeMode::HslLuminosity => set_luminosity(cb, luminosity(cs)),
		_ => std::array::from_fn(|channel| separable(mode, cs[channel], cb[channel])),
	};
	let channel = |index: usize| source[index] * (1.0 - b) + backdrop[index] * (1.0 - s) + s * b * mixed[index];
	[channel(0), channel(1), channel(2), s + b * (1.0 - s)]
}

/// One channel (straight) of `s` over `b`.
fn separable(mode: CompositeMode, s: f32, b: f32) -> f32 {
	let hard_light = |s: f32, b: f32| {
		if s <= 0.5 {
			2.0 * s * b
		} else {
			1.0 - (2.0 - 2.0 * s) * (1.0 - b)
		}
	};
	match mode {
		CompositeMode::Screen => s + b - s * b,
		CompositeMode::Overlay => hard_light(b, s),
		CompositeMode::Darken => s.min(b),
		CompositeMode::Lighten => s.max(b),
		CompositeMode::ColorDodge if b <= 0.0 => 0.0,
		CompositeMode::ColorDodge if s >= 1.0 => 1.0,
		CompositeMode::ColorDodge => (b / (1.0 - s)).min(1.0),
		CompositeMode::ColorBurn if b >= 1.0 => 1.0,
		CompositeMode::ColorBurn if s <= 0.0 => 0.0,
		CompositeMode::ColorBurn => 1.0 - ((1.0 - b) / s).min(1.0),
		CompositeMode::HardLight => hard_light(s, b),
		CompositeMode::SoftLight if s <= 0.5 => b - (1.0 - 2.0 * s) * b * (1.0 - b),
		CompositeMode::SoftLight => {
			let d = if b <= 0.25 {
				((16.0 * b - 12.0) * b + 4.0) * b
			} else {
				b.sqrt()
			};
			b + (2.0 * s - 1.0) * (d - b)
		}
		CompositeMode::Difference => (s - b).abs(),
		CompositeMode::Exclusion => s + b - 2.0 * s * b,
		CompositeMode::Multiply => s * b,
		// Unknown modes of a malformed font paint normally.
		_ => s,
	}
}

fn luminosity([r, g, b]: [f32; 3]) -> f32 {
	0.3 * r + 0.59 * g + 0.11 * b
}

fn saturation([r, g, b]: [f32; 3]) -> f32 {
	r.max(g).max(b) - r.min(g).min(b)
}

fn set_luminosity(color: [f32; 3], target: f32) -> [f32; 3] {
	let shift = target - luminosity(color);
	let color = color.map(|value| value + shift);
	let light = luminosity(color);
	let low = color.into_iter().fold(f32::INFINITY, f32::min);
	let high = color.into_iter().fold(f32::NEG_INFINITY, f32::max);
	let mut color = color;
	if low < 0.0 {
		color = color.map(|value| light + (value - light) * light / (light - low));
	}
	if high > 1.0 {
		color = color.map(|value| light + (value - light) * (1.0 - light) / (high - light));
	}
	color
}

fn set_saturation(color: [f32; 3], target: f32) -> [f32; 3] {
	let low = color.into_iter().fold(f32::INFINITY, f32::min);
	let range = saturation(color);
	if range <= 0.0 {
		return [0.0; 3];
	}
	color.map(|value| (value - low) * target / range)
}

#[cfg(test)]
mod tests {
	use super::*;

	const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
	const HALF_BLUE: [f32; 4] = [0.0, 0.0, 0.5, 0.5];
	const NONE: [f32; 4] = [0.0; 4];

	#[test]
	fn porter_duff_modes() {
		assert_eq!(composite(CompositeMode::SrcOver, HALF_BLUE, RED), [0.5, 0.0, 0.5, 1.0]);
		assert_eq!(composite(CompositeMode::DestOver, HALF_BLUE, RED), RED);
		assert_eq!(composite(CompositeMode::SrcIn, RED, HALF_BLUE), [0.5, 0.0, 0.0, 0.5]);
		assert_eq!(composite(CompositeMode::SrcOut, RED, NONE), RED);
		assert_eq!(composite(CompositeMode::SrcOut, RED, RED), NONE);
		assert_eq!(composite(CompositeMode::DestIn, NONE, RED), NONE);
		assert_eq!(composite(CompositeMode::Plus, RED, HALF_BLUE), [1.0, 0.0, 0.5, 1.0]);
		assert_eq!(composite(CompositeMode::Clear, RED, RED), NONE);
	}

	#[test]
	fn blend_modes_mix_only_where_both_have_ink() {
		let grey = [0.5, 0.5, 0.5, 1.0];
		assert_eq!(composite(CompositeMode::Multiply, RED, grey), [0.5, 0.0, 0.0, 1.0]);
		assert_eq!(composite(CompositeMode::Screen, RED, grey), [1.0, 0.5, 0.5, 1.0]);
		for mode in [
			CompositeMode::Multiply,
			CompositeMode::Overlay,
			CompositeMode::ColorBurn,
			CompositeMode::SoftLight,
			CompositeMode::HslHue,
			CompositeMode::HslLuminosity,
		] {
			assert_eq!(composite(mode, RED, NONE), RED, "{mode:?}");
			assert_eq!(composite(mode, NONE, RED), RED, "{mode:?}");
		}
		// Luminosity of grey over red keeps the luminosity of grey.
		let mixed = composite(CompositeMode::HslColor, RED, grey);
		assert!(
			(luminosity([mixed[0], mixed[1], mixed[2]]) - 0.5).abs() < 1e-5,
			"{mixed:?}"
		);
	}
}
