//! View transforms that are plain formulas.

/// ACES 1.0 RRT + sRGB ODT as Stephen Hill fitted it (BakingLab, MIT):
/// scene-linear Rec.709 in, display-linear Rec.709 out (`0..=1`).
pub(crate) fn aces_fitted(linear: [f32; 3]) -> [f32; 3] {
	const INPUT: [[f32; 3]; 3] = [
		[0.59719, 0.35458, 0.04823],
		[0.07600, 0.90834, 0.01566],
		[0.02840, 0.13383, 0.83777],
	];
	const OUTPUT: [[f32; 3]; 3] = [
		[1.60475, -0.53108, -0.07367],
		[-0.10208, 1.10813, -0.00605],
		[-0.00327, -0.07276, 1.07602],
	];
	let apply = |m: &[[f32; 3]; 3], v: [f32; 3]| m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2]);
	let rrt_and_odt = |v: f32| (v * (v + 0.024_578_6) - 0.000_090_537) / (v * (0.983_729 * v + 0.432_951) + 0.238_081);
	apply(&OUTPUT, apply(&INPUT, linear).map(rrt_and_odt)).map(|value| value.clamp(0.0, 1.0))
}

/// Khronos PBR Neutral: scene-linear Rec.709 in, display-linear out.
pub(crate) fn pbr_neutral(linear: [f32; 3]) -> [f32; 3] {
	const START_COMPRESSION: f32 = 0.8 - 0.04;
	const DESATURATION: f32 = 0.15;
	let darkest = linear[0].min(linear[1]).min(linear[2]);
	let offset = if darkest < 0.08 {
		darkest - 6.25 * darkest * darkest
	} else {
		0.04
	};
	let color = linear.map(|value| value - offset);
	let peak = color[0].max(color[1]).max(color[2]);
	if peak < START_COMPRESSION {
		return color;
	}
	let d = 1.0 - START_COMPRESSION;
	let new_peak = 1.0 - d * d / (peak + d - START_COMPRESSION);
	let scaled = color.map(|value| value * new_peak / peak);
	let g = 1.0 - 1.0 / (DESATURATION * (peak - new_peak) + 1.0);
	scaled.map(|value| value + (new_peak - value) * g)
}
