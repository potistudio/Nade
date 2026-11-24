//! Per-pixel evaluation of [`FillStyle`]s (solid, linear and radial gradients).

use nade_typography::layout::Rect;
use nade_typography::model::appearance::{FillStyle, GradientScope, GradientStop, WHITE};

/// Entries of a gradient lookup table.
const LUT_SIZE: usize = 1024;

/// Straight RGBA → premultiplied, clamped to `0..=1`.
#[inline]
pub(crate) fn premultiply(color: [f32; 4]) -> [f32; 4] {
	let alpha = if color[3].is_finite() {
		color[3].clamp(0.0, 1.0)
	} else {
		0.0
	};
	let channel = |value: f32| if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 };
	[
		channel(color[0]) * alpha,
		channel(color[1]) * alpha,
		channel(color[2]) * alpha,
		alpha,
	]
}

#[derive(Debug, Clone)]
enum Geometry {
	Solid,
	/// Unit direction of the gradient axis.
	Linear {
		direction: [f32; 2],
	},
	/// Center relative to the scope bounds, radius relative to their larger side.
	Radial {
		center: [f32; 2],
		radius: f32,
	},
}

/// A [`FillStyle`] prepared for per-pixel sampling: premultiplied colors, gradients baked into a
/// lookup table interpolated in premultiplied space (transparent stops never darken).
#[derive(Debug, Clone)]
pub(crate) struct Shader {
	geometry: Geometry,
	/// `[solid color]` for solid fills.
	lut: Vec<[f32; 4]>,
	pub scope: GradientScope,
}

impl Shader {
	pub fn new(fill: &FillStyle) -> Self {
		match fill {
			FillStyle::Solid(color) => Self {
				geometry: Geometry::Solid,
				lut: vec![premultiply(*color)],
				scope: GradientScope::Block,
			},
			FillStyle::LinearGradient {
				angle_deg,
				stops,
				scope,
			} => {
				let (sin, cos) = if angle_deg.is_finite() {
					angle_deg.to_radians().sin_cos()
				} else {
					(0.0, 1.0)
				};
				Self {
					geometry: Geometry::Linear { direction: [cos, sin] },
					lut: bake(stops),
					scope: *scope,
				}
			}
			FillStyle::RadialGradient {
				center,
				radius,
				stops,
				scope,
			} => Self {
				geometry: Geometry::Radial {
					center: *center,
					radius: *radius,
				},
				lut: bake(stops),
				scope: *scope,
			},
		}
	}

	pub fn is_solid(&self) -> bool {
		matches!(self.geometry, Geometry::Solid)
	}

	/// Premultiplied color at layer px `point`, the gradient stretched across `bounds`.
	pub fn sample(&self, bounds: &Rect, point: [f32; 2]) -> [f32; 4] {
		let t = match self.geometry {
			Geometry::Solid => return self.lut[0],
			Geometry::Linear { direction: [cos, sin] } => {
				let [cx, cy] = bounds.center();
				let half_extent = (bounds.width() * cos.abs() + bounds.height() * sin.abs()) * 0.5;
				if half_extent <= f32::EPSILON {
					0.5
				} else {
					((point[0] - cx) * cos + (point[1] - cy) * sin) / (2.0 * half_extent) + 0.5
				}
			}
			Geometry::Radial { center, radius } => {
				let origin = [
					bounds.min_x + center[0] * bounds.width(),
					bounds.min_y + center[1] * bounds.height(),
				];
				let radius = radius * bounds.width().max(bounds.height());
				if radius <= f32::EPSILON {
					1.0
				} else {
					(point[0] - origin[0]).hypot(point[1] - origin[1]) / radius
				}
			}
		};
		let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
		self.lut[(t * (LUT_SIZE - 1) as f32).round() as usize]
	}
}

/// Premultiplied lookup table of `stops` (any order); white when there are none.
fn bake(stops: &[GradientStop]) -> Vec<[f32; 4]> {
	let mut sorted: Vec<(f32, [f32; 4])> = stops
		.iter()
		.filter(|stop| stop.offset.is_finite())
		.map(|stop| (stop.offset, premultiply(stop.color)))
		.collect();
	sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
	if sorted.is_empty() {
		return vec![premultiply(WHITE); LUT_SIZE];
	}
	(0..LUT_SIZE)
		.map(|index| {
			let t = index as f32 / (LUT_SIZE - 1) as f32;
			let next = sorted.partition_point(|stop| stop.0 <= t);
			if next == 0 {
				return sorted[0].1;
			}
			if next == sorted.len() {
				return sorted[sorted.len() - 1].1;
			}
			let (left, right) = (sorted[next - 1], sorted[next]);
			let span = right.0 - left.0;
			let amount = if span <= f32::EPSILON { 1.0 } else { (t - left.0) / span };
			std::array::from_fn(|channel| left.1[channel] + (right.1[channel] - left.1[channel]) * amount)
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_typography::model::appearance::BLACK;

	#[test]
	fn linear_gradient_runs_across_the_bounds() {
		let shader = Shader::new(&FillStyle::LinearGradient {
			angle_deg: 0.0,
			stops: vec![GradientStop::new(0.0, BLACK), GradientStop::new(1.0, WHITE)],
			scope: GradientScope::Block,
		});
		let bounds = Rect::new(0.0, 0.0, 100.0, 10.0);
		assert_eq!(shader.sample(&bounds, [0.0, 5.0])[0], 0.0);
		assert_eq!(shader.sample(&bounds, [100.0, 5.0])[0], 1.0);
		assert!((shader.sample(&bounds, [50.0, 0.0])[0] - 0.5).abs() < 0.01);
		// Vertical gradient (90°): constant along x.
		let vertical = Shader::new(&FillStyle::LinearGradient {
			angle_deg: 90.0,
			stops: vec![GradientStop::new(0.0, BLACK), GradientStop::new(1.0, WHITE)],
			scope: GradientScope::Block,
		});
		assert_eq!(
			vertical.sample(&bounds, [0.0, 0.0]),
			vertical.sample(&bounds, [100.0, 0.0])
		);
	}

	#[test]
	fn transparent_stops_interpolate_premultiplied() {
		let shader = Shader::new(&FillStyle::LinearGradient {
			angle_deg: 0.0,
			stops: vec![
				GradientStop::new(0.0, WHITE),
				GradientStop::new(1.0, [0.0, 0.0, 0.0, 0.0]),
			],
			scope: GradientScope::Block,
		});
		let middle = shader.sample(&Rect::new(0.0, 0.0, 2.0, 2.0), [1.0, 1.0]);
		// Premultiplied white at half alpha: no dark fringe.
		assert!((middle[0] - middle[3]).abs() < 1e-3);
	}

	#[test]
	fn radial_gradient_grows_from_the_center() {
		let shader = Shader::new(&FillStyle::RadialGradient {
			center: [0.5, 0.5],
			radius: 0.5,
			stops: vec![GradientStop::new(0.0, WHITE), GradientStop::new(1.0, BLACK)],
			scope: GradientScope::Block,
		});
		let bounds = Rect::new(0.0, 0.0, 100.0, 100.0);
		assert_eq!(shader.sample(&bounds, [50.0, 50.0])[0], 1.0);
		assert_eq!(shader.sample(&bounds, [100.0, 50.0])[0], 0.0);
		assert!(shader.sample(&bounds, [75.0, 50.0])[0] > 0.4);
	}
}
