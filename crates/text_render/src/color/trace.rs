//! Traces the edge of a picture's alpha into polygons (marching squares).

use zeno::{Command, Point};

use super::ColorPicture;

/// Largest distance, in traced px, a dropped point may lie off the simplified outline.
const TOLERANCE: f32 = 0.1;

/// Closed polygons around everything at least half as opaque as the most opaque pixel, in the
/// picture's canvas px times `scale`.
pub(super) fn outline(picture: &ColorPicture, scale: f32) -> Vec<Command> {
	let peak = picture.data.iter().map(|pixel| pixel[3]).max().unwrap_or(0);
	if peak == 0 {
		return Vec::new();
	}
	let threshold = f32::from(peak) * 0.5;
	let (width, height) = (picture.width as i32, picture.height as i32);
	let alpha = |x: i32, y: i32| {
		if x < 0 || y < 0 || x >= width || y >= height {
			0.0
		} else {
			f32::from(picture.data[(y * width + x) as usize][3])
		}
	};

	// Cells span four pixel centers. Every crossing is named by the grid edge it lies on:
	// `2 · index` for the edge to the right of a sample, `2 · index + 1` for the one below it.
	// Segments run with the inside on their left, so each crossing starts exactly one segment.
	let stride = width + 2;
	let node = |x: i32, y: i32| ((y + 1) * stride + (x + 1)) as usize;
	let nodes = (stride * (height + 2)) as usize;
	let mut next = vec![u32::MAX; nodes * 2];
	for y in -1..height {
		for x in -1..width {
			let corners = [alpha(x, y), alpha(x + 1, y), alpha(x + 1, y + 1), alpha(x, y + 1)];
			let inside = corners.map(|value| value >= threshold);
			let case = inside
				.iter()
				.enumerate()
				.map(|(bit, inside)| usize::from(*inside) << bit)
				.sum();
			if case == 0 || case == 15 {
				continue;
			}
			let (top, right) = (node(x, y) * 2, node(x + 1, y) * 2 + 1);
			let (bottom, left) = (node(x, y + 1) * 2, node(x, y) * 2 + 1);
			let mut link = |from: usize, to: usize| next[from] = to as u32;
			match case {
				1 => link(top, left),
				2 => link(right, top),
				3 => link(right, left),
				4 => link(bottom, right),
				6 => link(bottom, top),
				7 => link(bottom, left),
				8 => link(left, bottom),
				9 => link(top, bottom),
				11 => link(right, bottom),
				12 => link(left, right),
				13 => link(top, right),
				14 => link(left, top),
				// Two opposite corners: joined when the middle of the cell is inside.
				5 | 10 => {
					let joined = corners.iter().sum::<f32>() * 0.25 >= threshold;
					match (case == 5, joined) {
						(true, true) => {
							link(top, right);
							link(bottom, left);
						}
						(true, false) => {
							link(top, left);
							link(bottom, right);
						}
						(false, true) => {
							link(left, top);
							link(right, bottom);
						}
						(false, false) => {
							link(right, top);
							link(left, bottom);
						}
					}
				}
				_ => {}
			}
		}
	}

	let position = |crossing: usize| {
		let index = (crossing / 2) as i32;
		let (x, y) = (index % stride - 1, index / stride - 1);
		let below = crossing % 2 == 1;
		let from = alpha(x, y);
		let to = if below { alpha(x, y + 1) } else { alpha(x + 1, y) };
		let along = (threshold - from) / (to - from);
		let (dx, dy) = if below { (0.0, along) } else { (along, 0.0) };
		[
			picture.left as f32 + x as f32 + 0.5 + dx,
			picture.top as f32 + y as f32 + 0.5 + dy,
		]
	};
	let mut commands = Vec::new();
	for start in 0..next.len() {
		let mut points = Vec::new();
		let mut current = start;
		while next[current] != u32::MAX {
			points.push(position(current));
			current = std::mem::replace(&mut next[current], u32::MAX) as usize;
		}
		let points = simplify(&points);
		if points.len() < 3 {
			continue;
		}
		for (index, [x, y]) in points.into_iter().enumerate() {
			let point = Point::new(x * scale, y * scale);
			commands.push(if index == 0 {
				Command::MoveTo(point)
			} else {
				Command::LineTo(point)
			});
		}
		commands.push(Command::Close);
	}
	commands
}

/// Ramer–Douglas–Peucker over a closed polygon.
fn simplify(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
	if points.len() < 4 {
		return points.to_vec();
	}
	// Split the loop at its first point and the one farthest from it.
	let distance = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
	let far = (0..points.len())
		.max_by(|a, b| distance(points[*a], points[0]).total_cmp(&distance(points[*b], points[0])))
		.unwrap_or(0);
	let mut keep = vec![false; points.len() + 1];
	keep[0] = true;
	keep[far] = true;
	let at = |index: usize| points[index % points.len()];
	let mut ranges = vec![(0, far), (far, points.len())];
	while let Some((start, end)) = ranges.pop() {
		let (a, b) = (at(start), at(end));
		let length = distance(a, b);
		let off = |point: [f32; 2]| {
			if length <= f32::EPSILON {
				distance(point, a)
			} else {
				((b[0] - a[0]) * (point[1] - a[1]) - (b[1] - a[1]) * (point[0] - a[0])).abs() / length
			}
		};
		let farthest = (start + 1..end)
			.map(|index| (index, off(at(index))))
			.max_by(|a, b| a.1.total_cmp(&b.1));
		if let Some((index, distance)) = farthest
			&& distance > TOLERANCE
		{
			keep[index] = true;
			ranges.push((start, index));
			ranges.push((index, end));
		}
	}
	points
		.iter()
		.zip(keep)
		.filter_map(|(point, keep)| keep.then_some(*point))
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn picture(rows: &[&str]) -> ColorPicture {
		ColorPicture {
			left: 10,
			top: 20,
			width: rows[0].len() as u32,
			height: rows.len() as u32,
			data: rows
				.iter()
				.flat_map(|row| row.bytes())
				.map(|cell| [0, 0, 0, if cell == b'#' { 255 } else { 0 }])
				.collect(),
		}
	}

	fn polygons(commands: &[Command]) -> usize {
		commands
			.iter()
			.filter(|command| matches!(command, Command::Close))
			.count()
	}

	/// Signed areas of the polygons (shoelace).
	fn areas(commands: &[Command]) -> Vec<f32> {
		let mut areas = Vec::new();
		let mut points: Vec<Point> = Vec::new();
		for command in commands {
			match command {
				Command::MoveTo(point) | Command::LineTo(point) => points.push(*point),
				_ => {
					let area: f32 = (0..points.len())
						.map(|index| {
							let (a, b) = (points[index], points[(index + 1) % points.len()]);
							a.x * b.y - b.x * a.y
						})
						.sum();
					areas.push(area * 0.5);
					points.clear();
				}
			}
		}
		areas
	}

	#[test]
	fn a_block_is_one_polygon_in_canvas_px() {
		let commands = outline(&picture(&["######"; 6]), 2.0);
		assert_eq!(polygons(&commands), 1);
		// Half a px of alpha ramp is cut off each corner; everything is doubled.
		let area = areas(&commands)[0].abs();
		assert!((area - 144.0).abs() < 8.0, "{area}");
		for command in &commands {
			if let Command::MoveTo(point) | Command::LineTo(point) = command {
				assert!(
					(19.9..=32.1).contains(&point.x) && (39.9..=52.1).contains(&point.y),
					"{point:?}"
				);
			}
		}
	}

	#[test]
	fn holes_and_islands_wind_opposite_ways() {
		let commands = outline(&picture(&["#####", "#...#", "#.#.#", "#...#", "#####"]), 1.0);
		let areas = areas(&commands);
		assert_eq!(areas.len(), 3);
		// Top to bottom: the ring, its hole, the island inside.
		assert!(areas[0] * areas[1] < 0.0 && areas[0] * areas[2] > 0.0, "{areas:?}");
	}

	#[test]
	fn diagonal_pixels_close_their_loops() {
		let commands = outline(&picture(&["#.#", ".#.", "#.#"]), 1.0);
		assert!(polygons(&commands) >= 1);
		assert!(outline(&picture(&["...", "..."]), 1.0).is_empty());
	}
}
