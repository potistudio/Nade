//! Color lookup tables in the formats Blender's color management ships:
//! `.cube` 3D tables (tetrahedral interpolation, as OpenColorIO is set up
//! to use) and `.spi1d` 1D tables (linear interpolation).

/// A 3D table over `0..=1` on each axis.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Lut3d {
	size: usize,
	/// Red varies fastest, then green, then blue.
	data: Vec<[f32; 3]>,
}

impl Lut3d {
	/// Entries per axis, and the entries (red fastest, then green, blue).
	pub(crate) fn entries(&self) -> (usize, &[[f32; 3]]) {
		(self.size, &self.data)
	}

	/// Reads a `.cube` file (domain 0 to 1).
	pub(crate) fn parse_cube(text: &str) -> Result<Self, String> {
		let mut size = None;
		let mut data = Vec::new();
		for line in text.lines() {
			let line = line.trim();
			if line.is_empty() || line.starts_with('#') || line.starts_with("TITLE") {
				continue;
			}
			if let Some(value) = line.strip_prefix("LUT_3D_SIZE") {
				size = Some(
					value
						.trim()
						.parse::<usize>()
						.map_err(|error| format!("bad size: {error}"))?,
				);
				continue;
			}
			if let Some(domain) = line
				.strip_prefix("DOMAIN_MIN")
				.map(|value| (value, 0.0))
				.or_else(|| line.strip_prefix("DOMAIN_MAX").map(|value| (value, 1.0)))
			{
				let (values, expected) = domain;
				if values
					.split_whitespace()
					.any(|value| value.parse::<f32>() != Ok(expected))
				{
					return Err("only a 0 to 1 domain is supported".into());
				}
				continue;
			}
			if line.starts_with(|c: char| c.is_ascii_alphabetic()) {
				// LUT_1D_SIZE などは扱わない
				return Err(format!("unsupported line “{line}”"));
			}
			let mut values = line.split_whitespace().map(str::parse::<f32>);
			match (values.next(), values.next(), values.next(), values.next()) {
				(Some(Ok(r)), Some(Ok(g)), Some(Ok(b)), None) => data.push([r, g, b]),
				_ => return Err(format!("bad entry “{line}”")),
			}
		}
		let size = size.ok_or("no LUT_3D_SIZE")?;
		if size < 2 || data.len() != size * size * size {
			return Err(format!("{} entries for size {size}", data.len()));
		}
		Ok(Self { size, data })
	}

	#[inline]
	fn at(&self, r: usize, g: usize, b: usize) -> [f32; 3] {
		self.data[r + self.size * (g + self.size * b)]
	}

	/// Tetrahedral interpolation; input outside `0..=1` (and NaN) is held at
	/// the edge.
	pub(crate) fn sample(&self, rgb: [f32; 3]) -> [f32; 3] {
		let last = (self.size - 1) as f32;
		let scaled = rgb.map(|value| if value > 0.0 { value.min(1.0) * last } else { 0.0 });
		let base = scaled.map(|value| (value as usize).min(self.size - 2));
		let [fr, fg, fb] = [0, 1, 2].map(|axis| scaled[axis] - base[axis] as f32);
		let [r, g, b] = base;
		let corner = |dr: usize, dg: usize, db: usize| self.at(r + dr, g + dg, b + db);
		let c000 = corner(0, 0, 0);
		let c111 = corner(1, 1, 1);
		// 立方体を 6 つの四面体に分け、点を含む四面体の 4 頂点で補間する
		let (weights, a, b) = if fr > fg {
			if fg > fb {
				([1.0 - fr, fr - fg, fg - fb, fb], corner(1, 0, 0), corner(1, 1, 0))
			} else if fr > fb {
				([1.0 - fr, fr - fb, fb - fg, fg], corner(1, 0, 0), corner(1, 0, 1))
			} else {
				([1.0 - fb, fb - fr, fr - fg, fg], corner(0, 0, 1), corner(1, 0, 1))
			}
		} else if fb > fg {
			([1.0 - fb, fb - fg, fg - fr, fr], corner(0, 0, 1), corner(0, 1, 1))
		} else if fb > fr {
			([1.0 - fg, fg - fb, fb - fr, fr], corner(0, 1, 0), corner(0, 1, 1))
		} else {
			([1.0 - fg, fg - fr, fr - fb, fb], corner(0, 1, 0), corner(1, 1, 0))
		};
		[0, 1, 2].map(|channel| {
			weights[0] * c000[channel] + weights[1] * a[channel] + weights[2] * b[channel] + weights[3] * c111[channel]
		})
	}

	/// Table of `size`³ entries filled by `entry(r, g, b)` (each in `0..=1`).
	pub(crate) fn build(size: usize, entry: impl Fn([f32; 3]) -> [f32; 3] + Sync) -> Self {
		use rayon::prelude::*;
		let last = (size - 1) as f32;
		let data = (0..size * size * size)
			.into_par_iter()
			.map(|index| {
				let (r, g, b) = (index % size, index / size % size, index / (size * size));
				entry([r as f32 / last, g as f32 / last, b as f32 / last])
			})
			.collect();
		Self { size, data }
	}
}

/// A 1D table over `[lo, hi]`, one curve per channel.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Lut1d {
	lo: f32,
	hi: f32,
	/// One curve, or three (red, green, blue).
	curves: Vec<Vec<f32>>,
}

impl Lut1d {
	/// Reads a `.spi1d` file (one or three components).
	pub(crate) fn parse_spi1d(text: &str) -> Result<Self, String> {
		let (mut lo, mut hi, mut length, mut components) = (0.0, 1.0, None, 1);
		let mut values = Vec::new();
		let mut in_data = false;
		for line in text.lines() {
			let line = line.trim();
			if line.is_empty() || line.starts_with('#') {
				continue;
			}
			if in_data {
				if line == "}" {
					in_data = false;
					continue;
				}
				for value in line.split_whitespace() {
					values.push(value.parse::<f32>().map_err(|error| format!("bad entry: {error}"))?);
				}
				continue;
			}
			let mut words = line.split_whitespace();
			match words.next() {
				Some("Version") => {}
				Some("From") => {
					let mut range = words.map(str::parse::<f32>);
					match (range.next(), range.next()) {
						(Some(Ok(from)), Some(Ok(to))) if to > from => (lo, hi) = (from, to),
						_ => return Err("bad From".into()),
					}
				}
				Some("Length") => length = words.next().and_then(|value| value.parse::<usize>().ok()),
				Some("Components") => components = words.next().and_then(|value| value.parse().ok()).unwrap_or(0),
				Some("{") => in_data = true,
				_ => return Err(format!("unsupported line “{line}”")),
			}
		}
		let length = length.ok_or("no Length")?;
		if !matches!(components, 1 | 3) || length < 2 || values.len() != length * components {
			return Err(format!("{} values for {length} × {components}", values.len()));
		}
		let curves = (0..components)
			.map(|component| values.iter().skip(component).step_by(components).copied().collect())
			.collect();
		Ok(Self { lo, hi, curves })
	}

	#[inline]
	fn curve(&self, channel: usize) -> &[f32] {
		&self.curves[channel.min(self.curves.len() - 1)]
	}

	/// Linear interpolation; input outside the domain is held at its edge.
	#[inline]
	pub(crate) fn sample(&self, channel: usize, value: f32) -> f32 {
		let curve = self.curve(channel);
		let last = (curve.len() - 1) as f32;
		let position = (value - self.lo) / (self.hi - self.lo) * last;
		let position = if position > 0.0 { position.min(last) } else { 0.0 };
		let index = (position as usize).min(curve.len() - 2);
		let fraction = position - index as f32;
		curve[index] + (curve[index + 1] - curve[index]) * fraction
	}

	/// The input the (rising) curve maps to `value`; values past the ends
	/// give the domain's ends.
	pub(crate) fn inverse(&self, channel: usize, value: f32) -> f32 {
		let curve = self.curve(channel);
		let (first, last) = (curve[0], curve[curve.len() - 1]);
		let step = (self.hi - self.lo) / (curve.len() - 1) as f32;
		// NaN も下端に寄せる
		if value.is_nan() || value <= first {
			return self.lo;
		}
		if value >= last {
			return self.hi;
		}
		// 値が初めて value 以上になる区間を二分探索で探す
		let upper = curve.partition_point(|&entry| entry < value).max(1);
		let (a, b) = (curve[upper - 1], curve[upper]);
		let fraction = if b > a { (value - a) / (b - a) } else { 0.0 };
		self.lo + ((upper - 1) as f32 + fraction) * step
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A 2³ table holding its own coordinates.
	const IDENTITY_CUBE: &str = "TITLE \"identity\"\n# comment\nLUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n\
		0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";

	#[test]
	fn cubes_interpolate_inside_and_hold_outside() {
		let lut = Lut3d::parse_cube(IDENTITY_CUBE).unwrap();
		for rgb in [[0.25, 0.5, 0.75], [0.9, 0.1, 0.4], [0.3, 0.3, 0.8]] {
			let out = lut.sample(rgb);
			for channel in 0..3 {
				assert!((out[channel] - rgb[channel]).abs() < 1e-6, "{rgb:?} → {out:?}");
			}
		}
		assert_eq!(lut.sample([-1.0, 2.0, f32::NAN]), [0.0, 1.0, 0.0]);
		assert!(Lut3d::parse_cube("LUT_3D_SIZE 2\n0 0 0\n").is_err());
		assert_eq!(Lut3d::build(2, |rgb| rgb), lut);
	}

	#[test]
	fn spi1d_curves_sample_and_invert() {
		let lut =
			Lut1d::parse_spi1d("Version 1\nFrom 0.0 2.0\nLength 3\nComponents 1\n{\n 0.0\n 0.5\n 2.0\n}\n").unwrap();
		assert_eq!(lut.sample(0, 0.5), 0.25);
		assert_eq!(lut.sample(2, 1.5), 1.25);
		assert_eq!(lut.sample(0, -1.0), 0.0);
		assert_eq!(lut.sample(0, 9.0), 2.0);
		for value in [0.1, 0.25, 0.5, 1.25, 1.9] {
			let input = lut.inverse(0, value);
			assert!((lut.sample(0, input) - value).abs() < 1e-6, "{value} → {input}");
		}
		assert_eq!(lut.inverse(0, -1.0), 0.0);
		assert_eq!(lut.inverse(0, 5.0), 2.0);
	}
}
