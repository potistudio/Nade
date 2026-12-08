//! Editable properties, their colors and grid / formatting math.

use iced::{Color, Point};
use nade_constants::style::{AXIS_X_COLOR, AXIS_Y_COLOR, AXIS_Z_COLOR, LABEL_COLORS, TEXT_SECONDARY_COLOR};
use nade_domain::TransformProperty;

/// Channels editable on 2D layers, in panel order.
pub(crate) const EDITABLE_PROPERTIES: [TransformProperty; 6] = [
	TransformProperty::PositionX,
	TransformProperty::PositionY,
	TransformProperty::RotationZ,
	TransformProperty::ScaleX,
	TransformProperty::ScaleY,
	TransformProperty::Opacity,
];

pub(crate) fn format_value(value: f32, step: f32) -> String {
	if step >= 1.0 {
		format!("{value:.0}")
	} else if step >= 0.1 {
		format!("{value:.1}")
	} else {
		format!("{value:.2}")
	}
}

pub(crate) fn property_color(property: TransformProperty) -> Color {
	match property {
		TransformProperty::PositionX => AXIS_X_COLOR,
		TransformProperty::PositionY => AXIS_Y_COLOR,
		TransformProperty::PositionZ => AXIS_Z_COLOR,
		TransformProperty::RotationX | TransformProperty::RotationY => TEXT_SECONDARY_COLOR,
		TransformProperty::RotationZ => LABEL_COLORS[1],
		TransformProperty::ScaleX => LABEL_COLORS[3],
		TransformProperty::ScaleY => LABEL_COLORS[5],
		TransformProperty::ScaleZ => TEXT_SECONDARY_COLOR,
		TransformProperty::Opacity => Color::from_rgb8(220, 220, 228),
		TransformProperty::AnchorX => Color::from_rgb8(232, 150, 96),
		TransformProperty::AnchorY => Color::from_rgb8(150, 200, 120),
	}
}

pub(crate) fn grid_step(scale: f32, target_pixels: f32) -> f32 {
	let raw = target_pixels / scale.max(0.0001);
	let power = 10.0_f32.powf(raw.log10().floor());
	let normalized = raw / power;
	let factor = if normalized <= 1.0 {
		1.0
	} else if normalized <= 2.0 {
		2.0
	} else if normalized <= 5.0 {
		5.0
	} else {
		10.0
	};
	factor * power
}

pub(crate) fn distance(a: Point, b: Point) -> f32 {
	((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn assert_close(actual: f32, expected: f32) {
		assert!(
			(actual - expected).abs() <= expected.abs() * 1e-4,
			"expected {expected}, got {actual}"
		);
	}

	/// Grid steps round the spacing up to a 1-2-5 sequence.
	#[test]
	fn grid_step_rounds_up_to_one_two_five() {
		assert_close(grid_step(100.0, 30.0), 0.5);
		assert_close(grid_step(100.0, 150.0), 2.0);
		assert_close(grid_step(1.0, 12.0), 20.0);
		assert_close(grid_step(1000.0, 70.0), 0.1);
	}

	/// Grid lines are never closer than the requested pixel spacing.
	#[test]
	fn grid_step_is_never_denser_than_requested() {
		for scale in [0.003, 0.5, 1.0, 7.0, 64.0, 100.0, 333.0, 4999.0] {
			let pixels = grid_step(scale, 48.0) * scale;
			assert!(pixels >= 48.0 * 0.999, "scale {scale}: {pixels} px");
			assert!(pixels <= 48.0 * 10.0 * 1.001, "scale {scale}: {pixels} px");
		}
	}

	/// Labels show as many decimals as the grid step needs.
	#[test]
	fn format_value_follows_the_step() {
		assert_eq!(format_value(12.346, 1.0), "12");
		assert_eq!(format_value(12.346, 0.5), "12.3");
		assert_eq!(format_value(12.346, 0.05), "12.35");
	}

	/// The editable channels are listed once each.
	#[test]
	fn editable_properties_are_unique() {
		for (index, property) in EDITABLE_PROPERTIES.iter().enumerate() {
			assert!(!EDITABLE_PROPERTIES[index + 1..].contains(property));
		}
	}

	#[test]
	fn distance_is_euclidean() {
		assert_eq!(distance(Point::new(1.0, 2.0), Point::new(4.0, 6.0)), 5.0);
	}
}
