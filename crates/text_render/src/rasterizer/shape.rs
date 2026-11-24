//! Analytic anti-aliased coverage of layer-local boxes drawn through an affine transform.
//!
//! Every pixel center is mapped back to layer px; distances to the box edges are converted to
//! canvas px with the inverse transform's gradient, so rotated, skewed and scaled boxes keep a
//! one-pixel anti-aliased edge.

use nade_core::Affine;

use nade_typography::layout::Rect;

/// Superellipse exponent of rounded corners: `|x|ⁿ + |y|ⁿ = rⁿ`. `n = 2` is a circular arc;
/// `n = 4` meets the straight edges with zero curvature (continuous curvature, squircle-like),
/// matching the squircle corners of the Nade UI.
pub(crate) const SQUIRCLE_EXPONENT: f32 = 4.0;

/// Canvas px → layer px mapping with the per-axis distance scales.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScreenMap {
	pub inverse: Affine,
	/// `|∇ local_x|` and `|∇ local_y|` with respect to canvas px: layer px per canvas px along
	/// the local axes' normals.
	axis_gradient: [f32; 2],
}

impl ScreenMap {
	pub fn new(inverse: Affine) -> Self {
		Self {
			inverse,
			axis_gradient: [
				inverse.a.hypot(inverse.c).max(1e-9),
				inverse.b.hypot(inverse.d).max(1e-9),
			],
		}
	}

	/// Layer px of the center of canvas pixel `(x, y)`.
	#[inline]
	pub fn local(&self, x: i32, y: i32) -> [f32; 2] {
		self.inverse.apply([x as f32 + 0.5, y as f32 + 0.5])
	}

	/// Canvas px length of the gradient `(gx, gy)` of a layer-px field.
	#[inline]
	fn gradient_length(&self, gx: f32, gy: f32) -> f32 {
		let inverse = &self.inverse;
		(gx * inverse.a + gy * inverse.b)
			.hypot(gx * inverse.c + gy * inverse.d)
			.max(1e-9)
	}
}

/// Coverage (`0..=1`) of a canvas pixel whose center maps to `point` by a box with superellipse
/// corners of `radius` (clamped to half the shorter side).
pub(crate) fn box_coverage(map: &ScreenMap, rect: &Rect, radius: f32, point: [f32; 2]) -> f32 {
	let half = [rect.width() * 0.5, rect.height() * 0.5];
	if !(half[0] > 0.0 && half[1] > 0.0) {
		return 0.0;
	}
	let center = rect.center();
	let radius = if radius.is_finite() {
		radius.clamp(0.0, half[0].min(half[1]))
	} else {
		0.0
	};
	let delta = [point[0] - center[0], point[1] - center[1]];
	let corner = [delta[0].abs() - (half[0] - radius), delta[1].abs() - (half[1] - radius)];
	if radius > 0.0 && corner[0] > 0.0 && corner[1] > 0.0 {
		// Superellipse corner: f = (‖q / r‖ₙ − 1) · r, a first-order distance after dividing by
		// the canvas-space gradient length.
		let [ux, uy] = [corner[0] / radius, corner[1] / radius];
		let n = SQUIRCLE_EXPONENT;
		let norm = (ux.powf(n) + uy.powf(n)).powf(1.0 / n).max(1e-9);
		let field = (norm - 1.0) * radius;
		let gx = (ux / norm).powf(n - 1.0) * delta[0].signum();
		let gy = (uy / norm).powf(n - 1.0) * delta[1].signum();
		let distance = field / map.gradient_length(gx, gy);
		return (0.5 - distance).clamp(0.0, 1.0);
	}
	slab(point[0], rect.min_x, rect.max_x, map.axis_gradient[0])
		* slab(point[1], rect.min_y, rect.max_y, map.axis_gradient[1])
}

/// Box-filter coverage of the slab `low..high` (layer px) for a pixel centered at `value`, with
/// `gradient` layer px per canvas px. Exact for axis-aligned slabs, thinner than a pixel
/// included.
#[inline]
fn slab(value: f32, low: f32, high: f32, gradient: f32) -> f32 {
	let start = (0.5 + (value - low) / gradient).min(1.0);
	let end = (0.5 + (high - value) / gradient).min(1.0);
	(start + end - 1.0).clamp(0.0, 1.0)
}

/// Canvas px bounds of a layer px `rect` through `matrix`.
pub(crate) fn canvas_bounds(matrix: &Affine, rect: &Rect) -> Option<Rect> {
	Rect::from_points(
		[
			[rect.min_x, rect.min_y],
			[rect.max_x, rect.min_y],
			[rect.max_x, rect.max_y],
			[rect.min_x, rect.max_y],
		]
		.map(|corner| matrix.apply(corner)),
	)
	.filter(|bounds| {
		[bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y]
			.iter()
			.all(|v| v.is_finite())
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn axis_aligned_box_has_exact_edges() {
		let map = ScreenMap::new(Affine::IDENTITY);
		let rect = Rect::new(10.0, 10.0, 20.5, 20.0);
		assert_eq!(box_coverage(&map, &rect, 0.0, map.local(15, 15)), 1.0);
		assert_eq!(box_coverage(&map, &rect, 0.0, map.local(9, 15)), 0.0);
		// Half covered column on the right edge.
		assert!((box_coverage(&map, &rect, 0.0, map.local(20, 15)) - 0.5).abs() < 1e-5);
		// A box thinner than a pixel covers its fraction.
		let thin = Rect::new(0.0, 10.25, 30.0, 10.75);
		assert!((box_coverage(&map, &thin, 0.0, map.local(5, 10)) - 0.5).abs() < 1e-5);
	}

	#[test]
	fn rounded_corner_is_transparent_at_the_tip() {
		let map = ScreenMap::new(Affine::IDENTITY);
		let rect = Rect::new(0.0, 0.0, 40.0, 40.0);
		assert_eq!(box_coverage(&map, &rect, 12.0, map.local(0, 0)), 0.0);
		assert_eq!(box_coverage(&map, &rect, 0.0, map.local(0, 0)), 1.0);
		// Edge middles are unaffected by the radius.
		assert_eq!(box_coverage(&map, &rect, 12.0, map.local(0, 20)), 1.0);
		assert_eq!(box_coverage(&map, &rect, 12.0, map.local(20, 20)), 1.0);
	}

	#[test]
	fn scaled_box_edges_stay_one_pixel_wide() {
		// Layer → canvas scale 4: the inverse halves distances; edges still ramp over ~1 px.
		let matrix = Affine::scale(4.0, 4.0);
		let map = ScreenMap::new(matrix.inverse().unwrap());
		let rect = Rect::new(0.0, 0.0, 10.0, 10.0);
		let row: Vec<f32> = (36..44)
			.map(|x| box_coverage(&map, &rect, 0.0, map.local(x, 20)))
			.collect();
		let partial = row.iter().filter(|value| **value > 0.0 && **value < 1.0).count();
		assert!(partial <= 1, "{row:?}");
		assert_eq!(row[0], 1.0);
		assert_eq!(row[7], 0.0);
	}
}
