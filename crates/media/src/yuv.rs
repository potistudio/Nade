//! Video frames as FFmpeg decodes them: YUV planes, turned into light where
//! they are drawn.
//!
//! The GPU renderer reads the planes itself. Everything else sees
//! [`YuvPicture::rgb`], worked out with the same numbers.

use nade_color::DisplayTransform;
use nade_core::color::{AlphaMode, ColorView, InputColorSpace};
use nade_core::{Chroma, YuvFormat};
use rayon::prelude::*;
use std::sync::{Arc, OnceLock};

use crate::interpret::convert;
use crate::{LinearImage, Picture};

/// Where the samples of a frame are. Those deeper than 8 bits are 16-bit
/// little endian.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
	/// The Y plane, then U, then V.
	Planar,
	/// The Y plane, then one of U and V in turn, each value in the high 10
	/// bits (as hardware decoders give them).
	P010,
}

/// The planes of one frame, without gaps.
#[derive(Debug, PartialEq)]
struct Planes {
	width: u32,
	height: u32,
	format: YuvFormat,
	layout: Layout,
	/// The planes, filled up to whole rows of `width` samples.
	bytes: Vec<u8>,
}

impl Planes {
	fn sample_to_rgb(&self) -> [[f32; 4]; 3] {
		let to_rgb = self.format.to_rgb();
		match self.layout {
			Layout::Planar => to_rgb,
			// 10 ビットの値が 6 ビット上にずれている
			Layout::P010 => to_rgb.map(|[y, u, v, offset]| [y / 64.0, u / 64.0, v / 64.0, offset]),
		}
	}
}

/// An opaque video frame, and how its values are read.
#[derive(Debug, Clone)]
pub struct YuvPicture {
	planes: Arc<Planes>,
	/// Resolved (never Auto).
	space: InputColorSpace,
	view: Option<ColorView>,
	rgb: OnceLock<Arc<Picture>>,
}

impl PartialEq for YuvPicture {
	fn eq(&self, other: &Self) -> bool {
		self.planes == other.planes && self.space == other.space && self.view == other.view
	}
}

/// Size of the U and V planes.
fn chroma_size(width: u32, height: u32, format: YuvFormat) -> [u32; 2] {
	let [x, y] = format.chroma.step();
	[width.div_ceil(x), height.div_ceil(y)]
}

/// Bytes of one frame, as FFmpeg writes it.
pub(crate) fn frame_bytes(width: u32, height: u32, format: YuvFormat) -> usize {
	let [chroma_width, chroma_height] = chroma_size(width, height, format).map(|side| side as usize);
	(width as usize * height as usize + 2 * chroma_width * chroma_height) * format.sample_bytes()
}

/// Rows of `width` samples that hold one frame.
fn packed_rows(width: u32, height: u32, format: YuvFormat) -> u32 {
	let row = width as usize * format.sample_bytes();
	frame_bytes(width, height, format).div_ceil(row) as u32
}

/// Buffer a frame is read into: [`frame_bytes`], filled up to whole rows.
pub(crate) fn frame_buffer(width: u32, height: u32, format: YuvFormat) -> Vec<u8> {
	vec![0; packed_rows(width, height, format) as usize * width as usize * format.sample_bytes()]
}

impl YuvPicture {
	/// Frame whose samples are `bytes`, read as sRGB.
	pub fn new(width: u32, height: u32, format: YuvFormat, layout: Layout, mut bytes: Vec<u8>) -> Self {
		assert!(
			bytes.len() >= frame_bytes(width, height, format),
			"the frame is cut short"
		);
		// デコーダーは行の端数まで確保した領域に読むので、伸びることはまず無い
		bytes.resize(
			packed_rows(width, height, format) as usize * width as usize * format.sample_bytes(),
			0,
		);
		Self {
			planes: Arc::new(Planes {
				width,
				height,
				format,
				layout,
				bytes,
			}),
			space: InputColorSpace::Srgb,
			view: None,
			rgb: OnceLock::new(),
		}
	}

	/// The same frame with its RGB values in `space`, seen through `view`.
	pub(crate) fn read_as(&self, space: InputColorSpace, view: Option<ColorView>) -> Self {
		Self {
			planes: Arc::clone(&self.planes),
			space,
			view,
			rgb: OnceLock::new(),
		}
	}

	pub fn width(&self) -> u32 {
		self.planes.width
	}

	pub fn height(&self) -> u32 {
		self.planes.height
	}

	pub fn format(&self) -> YuvFormat {
		self.planes.format
	}

	pub fn layout(&self) -> Layout {
		self.planes.layout
	}

	/// Sample values → encoded RGB, as [`YuvFormat::to_rgb`].
	pub fn sample_to_rgb(&self) -> [[f32; 4]; 3] {
		self.planes.sample_to_rgb()
	}

	/// Columns and rows of U and V samples.
	pub fn chroma_size(&self) -> [u32; 2] {
		chroma_size(self.width(), self.height(), self.format())
	}

	/// The planes one after another, filled up to
	/// [`Self::packed_rows`] rows as wide as the picture.
	pub fn bytes(&self) -> &[u8] {
		&self.planes.bytes
	}

	pub fn packed_rows(&self) -> u32 {
		packed_rows(self.width(), self.height(), self.format())
	}

	/// Color space of the RGB values.
	pub fn space(&self) -> InputColorSpace {
		self.space
	}

	/// The view transform the footage comes in through.
	pub fn view(&self) -> Option<ColorView> {
		self.view
	}

	/// The frame in RGB, in the working space. Worked out once.
	pub fn rgb(&self) -> &Arc<Picture> {
		self.rgb.get_or_init(|| Arc::new(self.to_rgb()))
	}

	fn to_rgb(&self) -> Picture {
		let (width, height) = (self.width(), self.height());
		let reader = Reader::new(&self.planes);
		if self.space == InputColorSpace::Srgb && self.view.is_none() {
			let mut bytes = vec![0; width as usize * height as usize * 4];
			bytes
				.par_chunks_exact_mut(width as usize * 4)
				.enumerate()
				.for_each(|(y, row)| {
					for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
						let [r, g, b] = reader.rgb(x, y).map(|value| (value * 255.0 + 0.5) as u8);
						*pixel = [r, g, b, u8::MAX];
					}
				});
			return Picture::Srgb8(image::RgbaImage::from_raw(width, height, bytes).expect("four bytes per pixel"));
		}
		let display = self.view.map(|view| DisplayTransform::new(&view));
		let pixels = (0..width as usize * height as usize).into_par_iter().map(|index| {
			let [r, g, b] = reader.rgb(index % width as usize, index / width as usize);
			convert([r, g, b, 1.0], AlphaMode::Ignore, self.space, display.as_ref())
		});
		Picture::Linear(LinearImage::from_pixels(width, height, pixels))
	}
}

/// Reads RGB values from planes.
struct Reader<'a> {
	planes: &'a Planes,
	chroma: [usize; 2],
	step: [f32; 2],
	to_rgb: [[f32; 4]; 3],
}

impl<'a> Reader<'a> {
	fn new(planes: &'a Planes) -> Self {
		let format = planes.format;
		Self {
			planes,
			chroma: chroma_size(planes.width, planes.height, format).map(|side| side as usize),
			step: format.chroma.step().map(|step| step as f32),
			to_rgb: planes.sample_to_rgb(),
		}
	}

	#[inline]
	fn code(&self, index: usize) -> f32 {
		if self.planes.format.sample_bytes() == 1 {
			f32::from(self.planes.bytes[index])
		} else {
			f32::from(u16::from_le_bytes([
				self.planes.bytes[index * 2],
				self.planes.bytes[index * 2 + 1],
			]))
		}
	}

	/// Sample of U (0) or V (1).
	#[inline]
	fn color(&self, plane: usize, x: usize, y: usize) -> f32 {
		let luma_samples = self.planes.width as usize * self.planes.height as usize;
		let [columns, rows] = self.chroma;
		self.code(match self.planes.layout {
			Layout::Planar => luma_samples + (plane * rows + y) * columns + x,
			Layout::P010 => luma_samples + (y * columns + x) * 2 + plane,
		})
	}

	/// Encoded RGB of a pixel, clipped to `0..=1`.
	#[inline]
	fn rgb(&self, x: usize, y: usize) -> [f32; 3] {
		let luma = self.code(y * self.planes.width as usize + x);
		let [columns, rows] = self.chroma;
		let [u, v] = if self.planes.format.chroma == Chroma::C444 {
			[0, 1].map(|plane| self.color(plane, x, y))
		} else {
			// 色差は 1 列おきの画素の上、2 行の間にある（MPEG-2 以来の既定の配置）
			let (at_x, at_y) = (x as f32 / self.step[0], (y as f32 + 0.5) / self.step[1] - 0.5);
			let (left, top) = (at_x.floor(), at_y.floor());
			let (fx, fy) = (at_x - left, at_y - top);
			let column = |x: f32| (x.max(0.0) as usize).min(columns - 1);
			let row = |y: f32| (y.max(0.0) as usize).min(rows - 1);
			let (x0, x1, y0, y1) = (column(left), column(left + 1.0), row(top), row(top + 1.0));
			[0, 1].map(|plane| {
				let at = |x: usize, y: usize| self.color(plane, x, y);
				let upper = at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx;
				let lower = at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx;
				upper * (1.0 - fy) + lower * fy
			})
		};
		self.to_rgb
			.map(|[from_y, from_u, from_v, offset]| (luma * from_y + u * from_u + v * from_v + offset).clamp(0.0, 1.0))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::VideoDecoder;
	use crate::tools::ffmpeg_path;
	use nade_core::color::srgb_to_linear;
	use nade_core::{MediaInfo, YuvMatrix};
	use std::path::PathBuf;
	use std::process::Command;
	use std::sync::atomic::{AtomicU32, Ordering};

	/// 0.4s of four color patches, stored as `format`.
	fn patches(format: &str, matrix: &str, range: &str, size: &str) -> Option<PathBuf> {
		let dir = std::env::temp_dir().join(format!("nade-media-test-{}", std::process::id()));
		std::fs::create_dir_all(&dir).ok()?;
		// 同時に走るテストが同じファイルを書かないように、1 本ごとに名前を変える
		static CLIPS: AtomicU32 = AtomicU32::new(0);
		let path = dir.join(format!("patches-{}.mkv", CLIPS.fetch_add(1, Ordering::Relaxed)));
		let codec: &[&str] = match range {
			"pc" => &["-c:v", "mjpeg", "-q:v", "1"],
			_ => &["-c:v", "ffv1"],
		};
		let status = Command::new(ffmpeg_path())
			.args(["-v", "error", "-y", "-f", "lavfi", "-i"])
			.arg(format!(
				"color=c=black:s={size}:r=10:d=0.4,format=rgb24,\
				 geq=r='if(lt(X,W/2),{},{})':g='if(lt(Y,H/2),{},{})':b='{BLUE}',\
				 scale=out_color_matrix={matrix}:out_range={range}:flags=accurate_rnd,format={format}",
				RED[0], RED[1], GREEN[0], GREEN[1],
			))
			.args(codec)
			.arg(&path)
			.status()
			.ok()?;
		status.success().then_some(path)
	}

	const RED: [u8; 2] = [220, 20];
	const GREEN: [u8; 2] = [40, 190];
	const BLUE: u8 = 90;

	fn decode(path: &std::path::Path, info: &MediaInfo, yuv: YuvFormat) -> Arc<Picture> {
		VideoDecoder::new(path, 10.0, info.duration, (info.width, info.height))
			.with_yuv(Some(yuv))
			.frame_at(0.1)
			.expect("frame decodes")
	}

	fn bytes(picture: &Picture) -> &[u8] {
		match picture {
			Picture::Srgb8(image) => image.as_raw(),
			Picture::Yuv(frame) => bytes(frame.rgb()),
			Picture::Linear(_) => panic!("video read as sRGB stays 8-bit"),
		}
	}

	/// Largest difference from the patches, in the middle of each.
	fn error(picture: &Picture) -> u8 {
		let (width, height) = picture.dimensions();
		let corners = [(0, 0), (1, 0), (0, 1), (1, 1)];
		let differences = corners.into_iter().flat_map(|(column, row)| {
			let (x, y) = (width / 4 + column * width / 2, height / 4 + row * height / 2);
			let at = (y * width + x) as usize * 4;
			let expected = [RED[column as usize], GREEN[row as usize], BLUE];
			let found = &bytes(picture)[at..at + 3];
			std::array::from_fn::<u8, 3, _>(|channel| found[channel].abs_diff(expected[channel]))
		});
		differences.max().unwrap()
	}

	#[test]
	fn planes_show_the_colors_that_were_stored() {
		for (format, matrix, range, size) in [
			("yuv420p", "bt709", "tv", "96x54"),
			("yuv420p", "bt601", "tv", "63x35"),
			("yuv422p", "bt601", "tv", "65x36"),
			("yuv444p", "bt709", "tv", "64x35"),
			("yuv420p10le", "bt2020", "tv", "63x35"),
			("yuv422p10le", "bt709", "tv", "64x36"),
			("yuv444p12le", "bt709", "tv", "64x36"),
			("yuv420p16le", "bt2020", "tv", "64x36"),
			("yuv420p", "bt601", "pc", "64x48"),
			("yuv422p", "bt601", "pc", "64x48"),
		] {
			let Some(path) = patches(format, matrix, range, size) else {
				eprintln!("ffmpeg unavailable; skipping");
				return;
			};
			let info = crate::probe(&path).unwrap();
			let yuv = info.yuv.unwrap_or_else(|| panic!("{format} is taken as it is"));
			assert_eq!(yuv.full_range, range == "pc", "{format} {range}");
			let error = error(&decode(&path, &info, yuv));
			assert!(error <= 3, "{format} {matrix} {range} {size} is off by {error}");
		}
	}

	/// The planes asked for are what comes, even if the file holds others.
	#[test]
	fn other_formats_are_converted_to_the_planes_asked_for() {
		let (Some(full), Some(limited)) = (
			patches("yuv420p", "bt601", "pc", "64x48"),
			patches("yuv422p10le", "bt2020", "tv", "64x36"),
		) else {
			return;
		};
		for path in [full, limited] {
			let info = crate::probe(&path).unwrap();
			for (chroma, depth, matrix, full_range) in [
				(Chroma::C444, 10, YuvMatrix::Bt709, false),
				(Chroma::C420, 8, YuvMatrix::Bt709, true),
				(Chroma::C422, 12, YuvMatrix::Bt601, true),
			] {
				let asked = YuvFormat {
					chroma,
					depth,
					matrix,
					full_range,
				};
				let error = error(&decode(&path, &info, asked));
				assert!(error <= 4, "{} as {asked:?} is off by {error}", path.display());
			}
		}
	}

	/// Color samples sit on even columns, between two rows.
	#[test]
	fn color_is_interpolated_between_its_samples() {
		let format = YuvFormat {
			chroma: Chroma::C420,
			depth: 8,
			matrix: YuvMatrix::Bt709,
			full_range: true,
		};
		let mut planes = vec![128; 4 * 4];
		planes.extend([128; 4]);
		// V: 列は 128 → 178、行も下で同じだけ増える
		planes.extend([128, 178, 178, 228]);
		let frame = Picture::Yuv(YuvPicture::new(4, 4, format, Layout::Planar, planes));
		let red = |x: usize, y: usize| f32::from(bytes(&frame)[(y * 4 + x) * 4]);
		let expected = |v: f32| (128.0 + 2.0 * (1.0 - 0.2126) * (v - 128.0)).min(255.0);
		for (x, y, v) in [
			(0, 0, 128.0),
			(1, 0, 153.0),
			(2, 0, 178.0),
			(3, 0, 178.0),
			(0, 1, 140.5),
			(0, 2, 165.5),
			(0, 3, 178.0),
		] {
			assert!((red(x, y) - expected(v)).abs() <= 1.0, "at {x}, {y}: {}", red(x, y));
		}
	}

	/// Hardware decoders' P010 is the same picture in another order.
	#[test]
	fn interleaved_planes_show_the_same_picture() {
		for full_range in [false, true] {
			let format = YuvFormat {
				chroma: Chroma::C420,
				depth: 10,
				matrix: YuvMatrix::Bt2020,
				full_range,
			};
			let (width, height) = (7u32, 5u32);
			let luma: Vec<u16> = (0..35).map(|index| 80 + index * 24).collect();
			let u: Vec<u16> = (0..12).map(|index| 300 + index * 37).collect();
			let v: Vec<u16> = (0..12).map(|index| 700 - index * 29).collect();
			let planar = [luma.clone(), u.clone(), v.clone()].concat();
			let pairs = u.iter().zip(&v).flat_map(|(u, v)| [*u, *v]);
			let p010 = luma.into_iter().chain(pairs).map(|value| value << 6);
			let bytes_of = |samples: Vec<u16>| samples.into_iter().flat_map(u16::to_le_bytes).collect();
			let planar = YuvPicture::new(width, height, format, Layout::Planar, bytes_of(planar));
			let p010 = YuvPicture::new(width, height, format, Layout::P010, bytes_of(p010.collect()));
			assert_eq!(bytes(planar.rgb()), bytes(p010.rgb()));
		}
	}

	#[test]
	fn frames_are_read_in_the_input_color() {
		let format = YuvFormat {
			chroma: Chroma::C444,
			depth: 8,
			matrix: YuvMatrix::Bt709,
			full_range: true,
		};
		// 灰色は行列によらず、どのチャンネルも輝度の値になる
		let grey = YuvPicture::new(2, 1, format, Layout::Planar, vec![51, 204, 128, 128, 128, 128]);
		assert_eq!(bytes(&Picture::Yuv(grey.clone()))[..4], [51, 51, 51, 255]);
		let linear = grey.read_as(InputColorSpace::LinearRec709, None);
		let [r, _, b, a] = linear.rgb().linear_pixel(1, 0);
		assert!((r - 0.8).abs() < 2e-3 && (b - 0.8).abs() < 2e-3 && a == 1.0);
		let p3 = grey.read_as(InputColorSpace::DisplayP3, None);
		let [r, ..] = p3.rgb().linear_pixel(1, 0);
		assert!((r - srgb_to_linear(0.8)).abs() < 2e-3, "grey stays grey: {r}");
	}
}
