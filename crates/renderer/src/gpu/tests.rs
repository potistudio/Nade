//! The GPU draws what the CPU draws. (Without a GPU, as on CI, these pass
//! without looking.)

use image::{Rgba, RgbaImage};
use nade_color::DisplayTransform;
use nade_core::color::{ColorView, InputColor, InputColorSpace, Look, ViewTransform};
use nade_core::{Affine, BlendMode, Chroma, YuvFormat, YuvMatrix};
use nade_domain::{EffectKind, LayerEffect};
use nade_gpu::GpuContext;
use nade_media::{Layout, Picture, YuvPicture};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use super::GpuBackend;
use crate::backend::{Backend, CpuBackend};
use crate::compositor::Paint;
use crate::{Compositor, LayerKind, Scene, SceneLayer};

fn gpu() -> Option<GpuContext> {
	static CONTEXT: OnceLock<Option<GpuContext>> = OnceLock::new();
	CONTEXT.get_or_init(GpuContext::open).clone()
}

/// Largest and mean difference of the GPU's picture of `scene`, and the
/// share of pixels that are more than `tolerance` off.
fn difference(scene: &Scene, expected: &RgbaImage, tolerance: u8) -> Option<(u8, f64, f64)> {
	let mut compositor = Compositor::on_gpu(gpu()?);
	let image = compositor.render(scene);
	assert!(compositor.uses_gpu(), "the GPU reported an error");
	assert_eq!(image.dimensions(), expected.dimensions());
	let (mut largest, mut sum, mut off) = (0, 0.0, 0);
	for (a, b) in image.pixels().zip(expected.pixels()) {
		let worst = a.0.iter().zip(b.0).map(|(a, b)| a.abs_diff(b)).max().unwrap_or(0);
		largest = largest.max(worst);
		sum += f64::from(worst);
		off += u32::from(worst > tolerance);
	}
	let count = f64::from(image.width() * image.height());
	Some((largest, sum / count, f64::from(off) / count))
}

/// Every pixel within `tolerance` codes of the CPU's.
pub(crate) fn assert_same(scene: &Scene, expected: &RgbaImage, tolerance: u8) {
	if let Some((largest, mean, _)) = difference(scene, expected, tolerance) {
		assert!(largest <= tolerance, "GPU and CPU differ by {largest} (mean {mean:.3})");
	}
}

/// Colorful footage with soft alpha, on disk.
fn footage() -> PathBuf {
	static FOOTAGE: OnceLock<PathBuf> = OnceLock::new();
	FOOTAGE
		.get_or_init(|| {
			let path = std::env::temp_dir().join(format!("nade-gpu-footage-{}.png", std::process::id()));
			RgbaImage::from_fn(120, 80, |x, y| {
				let wave =
					|rate: f32, shift: f32| ((x as f32 * rate + y as f32 * 0.07 + shift).sin() * 110.0 + 128.0) as u8;
				let alpha = (255 - x.saturating_sub(80) * 6) as u8;
				Rgba([wave(0.11, 0.0), wave(0.05, 2.0), wave(0.17, 4.0), alpha])
			})
			.save(&path)
			.unwrap();
			path
		})
		.clone()
}

fn picture(matrix: Affine, opacity: f32, blend: BlendMode) -> SceneLayer {
	let kind = LayerKind::Still {
		path: footage(),
		exr_layer: None,
		color: Default::default(),
		size: [120.0, 80.0],
	};
	SceneLayer::new(matrix, opacity, blend, kind)
}

fn scene(layers: Vec<SceneLayer>) -> Scene {
	Scene {
		width: 200,
		height: 130,
		background: [0.2, 0.3, 0.4, 1.0],
		view: ColorView::default(),
		layers,
	}
}

fn turned() -> Affine {
	Affine::translate(96.5, 63.0)
		.then_apply(Affine::rotate(17.0))
		.then_apply(Affine::scale(1.3, 0.9))
}

#[test]
fn blend_modes_match() {
	for blend in BlendMode::ALL {
		let under = picture(Affine::translate(80.0, 60.0), 1.0, BlendMode::Normal);
		let scene = scene(vec![under, picture(turned(), 0.7, blend)]);
		let expected = Compositor::on_cpu().render(&scene);
		assert_same(&scene, &expected, 2);
	}
}

/// Modes mix with see-through canvases too (nested compositions).
#[test]
fn nested_blend_modes_match() {
	for blend in BlendMode::ALL {
		let mut inner = scene(vec![
			picture(Affine::translate(80.0, 60.0), 0.6, BlendMode::Normal),
			picture(turned(), 0.7, blend),
		]);
		inner.background = [0.0; 4];
		let size = [inner.width as f32, inner.height as f32];
		let kind = LayerKind::Nested {
			scene: Box::new(inner),
			size,
		};
		let scene = scene(vec![SceneLayer::new(turned(), 0.9, BlendMode::Normal, kind)]);
		let expected = Compositor::on_cpu().render(&scene);
		assert_same(&scene, &expected, 2);
	}
}

/// Every effect, over a range of settings. Hard thresholds may fall on the
/// other side for a pixel here and there.
#[test]
fn effects_match() {
	let mut failures = Vec::new();
	for kind in EffectKind::ALL {
		// 段の境目の画素は、半精度の丸めで隣の段に移ることがある
		let allowed = if kind == EffectKind::Posterize { 0.01 } else { 0.002 };
		for setting in 0..5 {
			let mut effect = LayerEffect::new(0, kind);
			for slot in 0..kind.slot_count() {
				let base = effect.value_at(slot, 0.0);
				// 0 番は既定値。あとは値を大きく動かす（範囲外は丸められる）
				let value = match setting {
					0 => base,
					1 => base * 1.7 + 0.37,
					2 => base * 0.5 + 0.6,
					3 => base + 1.0 + slot as f32 * 0.3,
					_ => base * 3.0 + 25.0,
				};
				effect.set_value_at(slot, 0.0, value);
			}
			let mut layer = picture(turned(), 0.9, BlendMode::Normal);
			layer.effects = vec![effect.evaluate(0.0)];
			layer.effect_scale = 0.8;
			layer.time = 1.25;
			let scene = scene(vec![layer]);
			let expected = Compositor::on_cpu().render(&scene);
			if let Some((largest, mean, off)) = difference(&scene, &expected, 2)
				&& off > allowed
			{
				failures.push(format!(
					"{kind} #{setting}: max {largest}, mean {mean:.3}, off {off:.4}"
				));
			}
		}
	}
	assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn view_transforms_match() {
	for transform in ViewTransform::ALL {
		for look in transform.looks().iter().copied().chain([Look::None]) {
			let mut scene = scene(vec![
				picture(turned(), 1.0, BlendMode::Normal),
				picture(Affine::translate(120.0, 60.0), 1.0, BlendMode::Add),
			]);
			scene.view = ColorView {
				transform,
				look,
				exposure: 1.5,
			};
			let expected = Compositor::on_cpu().render(&scene);
			assert_same(&scene, &expected, 2);
		}
	}
}

/// Frames follow one another on the same compositor: textures are used
/// again, sizes change.
#[test]
fn consecutive_frames_match() {
	let Some(context) = gpu() else { return };
	let mut compositor = Compositor::on_gpu(context);
	for step in 0..12 {
		let blur = |amount| {
			let mut blur = LayerEffect::new(0, EffectKind::GaussianBlur);
			blur.set_value_at(0, 0.0, amount);
			vec![blur.evaluate(0.0)]
		};
		let mut layer = picture(
			Affine::translate(60.0 + step as f32 * 7.0, 60.0),
			0.8,
			BlendMode::Screen,
		);
		layer.effects = blur(step as f32);
		let mut scene = scene(vec![picture(turned(), 1.0, BlendMode::Normal), layer]);
		scene.width += step / 4 * 31;
		let expected = Compositor::on_cpu().render(&scene);
		let image = compositor.render(&scene);
		let worst = image.iter().zip(expected.iter()).map(|(a, b)| a.abs_diff(*b)).max();
		assert!(worst <= Some(2), "frame {step} differs by {worst:?}");
	}
	assert!(compositor.uses_gpu());
}

/// Too large for the GPU's textures: drawn on the CPU instead.
#[test]
fn oversized_frames_fall_back_to_the_cpu() {
	let Some(context) = gpu() else { return };
	let mut compositor = Compositor::on_gpu(context);
	let mut wide = scene(vec![picture(turned(), 1.0, BlendMode::Normal)]);
	wide.width = 9000;
	wide.height = 4;
	assert_eq!(compositor.render(&wide), Compositor::on_cpu().render(&wide));
	let nested = LayerKind::Nested {
		scene: Box::new(wide),
		size: [200.0, 4.0],
	};
	let outer = scene(vec![SceneLayer::new(turned(), 1.0, BlendMode::Normal, nested)]);
	assert_eq!(compositor.render(&outer), Compositor::on_cpu().render(&outer));
	assert!(compositor.uses_gpu(), "it is no error");
}

/// A short clip with fine color detail, stored as `format`. `None` without
/// FFmpeg.
fn clip(format: &str, codec: &str, size: &str) -> Option<PathBuf> {
	// 同時に走るテストが同じファイルを書かないように、1 本ごとに名前を変える
	static CLIPS: AtomicU32 = AtomicU32::new(0);
	let (process, number) = (std::process::id(), CLIPS.fetch_add(1, Ordering::Relaxed));
	let path = std::env::temp_dir().join(format!("nade-gpu-clip-{process}-{number}.mkv"));
	let status = std::process::Command::new(nade_media::ffmpeg_path())
		.args(["-v", "error", "-y", "-f", "lavfi", "-i"])
		.arg(format!(
			"testsrc2=s={size}:r=10:d=1,scale=out_color_matrix=bt709,format={format}"
		))
		.args(["-c:v", codec])
		.arg(&path)
		.status()
		.ok()?;
	status.success().then_some(path)
}

fn video(path: &std::path::Path, color: InputColor) -> SceneLayer {
	let kind = LayerKind::Video {
		path: path.to_path_buf(),
		key: 0,
		info: nade_media::probe(path).unwrap(),
		color,
		source_time: 0.35,
	};
	SceneLayer::new(turned(), 1.0, BlendMode::Normal, kind)
}

#[test]
fn video_formats_match() {
	for (format, codec, size) in [
		("yuv420p", "ffv1", "128x72"),
		("yuv420p", "ffv1", "127x71"),
		("yuv422p", "ffv1", "127x72"),
		("yuvj420p", "mjpeg", "128x72"),
		("yuv420p10le", "ffv1", "127x71"),
		("yuv422p10le", "ffv1", "128x72"),
		("yuv444p12le", "ffv1", "128x72"),
	] {
		let Some(path) = clip(format, codec, size) else { return };
		assert!(nade_media::probe(&path).unwrap().yuv.is_some(), "{format}");
		let scene = scene(vec![video(&path, InputColor::default())]);
		let expected = Compositor::on_cpu().render(&scene);
		assert_same(&scene, &expected, 2);
	}
}

#[test]
fn video_input_colors_match() {
	let Some(path) = clip("yuv420p", "ffv1", "128x72") else {
		return;
	};
	let spaces = InputColorSpace::ALL.map(|space| (space, None));
	let views = ViewTransform::ALL.into_iter().flat_map(|transform| {
		transform.looks().iter().map(move |look| {
			let view = ColorView {
				transform,
				look: *look,
				exposure: 0.7,
			};
			(InputColorSpace::DisplayP3, Some(view))
		})
	});
	for (space, view) in spaces.into_iter().chain(views) {
		let color = InputColor {
			space,
			view,
			..InputColor::default()
		};
		let scene = scene(vec![video(&path, color)]);
		let expected = Compositor::on_cpu().render(&scene);
		if let Some((largest, mean, _)) = difference(&scene, &expected, 2) {
			assert!(largest <= 2, "{space:?} {view:?}: off by {largest} (mean {mean:.3})");
		}
	}
}

/// A paused video stays on the GPU, but not one from a frame that was given
/// up before it was drawn.
#[test]
fn paused_video_survives_abandoned_frames() {
	let Some(context) = gpu() else { return };
	let Some(path) = clip("yuv420p", "ffv1", "126x70") else {
		return;
	};
	let mut compositor = Compositor::on_gpu(context);
	let shown = scene(vec![video(&path, InputColor::default())]);
	let expected = Compositor::on_cpu().render(&shown);
	let mut wide = scene(Vec::new());
	wide.width = 9000;
	let nested = LayerKind::Nested {
		scene: Box::new(wide),
		size: [200.0, 4.0],
	};
	let mut given_up = shown.clone();
	given_up
		.layers
		.push(SceneLayer::new(turned(), 1.0, BlendMode::Normal, nested));
	for scene in [&given_up, &shown, &shown] {
		let image = compositor.render(scene);
		let worst = image.iter().zip(expected.iter()).map(|(a, b)| a.abs_diff(*b)).max();
		assert!(std::ptr::eq(scene, &given_up) || worst <= Some(2), "off by {worst:?}");
	}
	assert!(compositor.uses_gpu());
}

/// Frames as hardware decoders give them, U and V in turn.
#[test]
fn interleaved_video_matches() {
	let Some(context) = gpu() else { return };
	let mut backend = GpuBackend::new(context);
	let format = YuvFormat {
		chroma: Chroma::C420,
		depth: 10,
		matrix: YuvMatrix::Bt709,
		full_range: false,
	};
	for (width, height) in [(64u32, 36u32), (63, 35)] {
		let luma = (0..width * height).map(|index| 64 + (index * 37 % 876) as u16);
		let pairs = (0..width.div_ceil(2) * height.div_ceil(2))
			.flat_map(|index| [300 + (index * 13 % 400) as u16, 700 - (index * 7 % 400) as u16]);
		let bytes = luma.chain(pairs).flat_map(|value| (value << 6).to_le_bytes()).collect();
		let frame = YuvPicture::new(width, height, format, Layout::P010, bytes);
		let picture = Arc::new(Picture::Yuv(frame));
		let paint = Paint {
			matrix: turned(),
			opacity: 1.0,
			blend: BlendMode::Normal,
		};
		let size = [width as f32, height as f32];
		let view = DisplayTransform::new(&ColorView::default());

		let mut canvas = backend.surface(200, 130, [0.0, 0.0, 0.0, 1.0]);
		backend.draw_picture(&mut canvas, &picture, size, &paint);
		let image = backend.finish_image(canvas, &view).expect("the frame fits");
		let mut canvas = CpuBackend.surface(200, 130, [0.0, 0.0, 0.0, 1.0]);
		CpuBackend.draw_picture(&mut canvas, &picture, size, &paint);
		let expected = crate::compositor::encode_display(&canvas, &view);
		let worst = image.iter().zip(expected.iter()).map(|(a, b)| a.abs_diff(*b)).max();
		assert!(worst <= Some(2), "{width}x{height} differs by {worst:?}");
	}
}
