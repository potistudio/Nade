//! Draws [`Scene`]s: solids, footage and text over the composition background.
//!
//! Layers are composited in premultiplied scene-linear light on a float
//! canvas, so light past 1 survives blending, effects and nesting. The
//! finished frame goes through the composition's view transform (tone
//! mapping, see [`nade_color`]) to 8-bit sRGB only at the very end.

use image::{ImageBuffer, Rgba, RgbaImage};
use nade_color::DisplayTransform;
use nade_core::color;
use nade_core::{Affine, BlendMode, FrameData, FrameImage};
use nade_gpu::GpuContext;
use nade_media::{MediaCache, Picture};
use nade_text_render::GlyphMaskCache;
use nade_typography::{CacheStats, TextLayoutCache};
use rayon::prelude::*;

use crate::backend::{Backend, CpuBackend};
use crate::gpu::{GpuBackend, GpuSurface};
use crate::scene::{LayerKind, Scene, SceneLayer};
use nade_effects::{EffectContext, Surface};

/// Stateful frame renderer. Keeps decoded footage, text layouts and glyph masks between
/// frames, so use one per thread and feed it consecutive frames where possible.
///
/// Draws on the GPU where there is one. Frames the GPU cannot take (larger
/// than its textures, or after it failed) are drawn on the CPU.
///
/// The text caches are owned (not the process wide ones), so a render thread never contends
/// with the UI for them during playback.
#[derive(Default)]
pub struct Compositor {
	sources: Sources,
	gpu: Option<GpuBackend>,
}

impl Compositor {
	/// On a GPU device of its own, or on the CPU without one. Opening the
	/// device takes a moment. `NADE_CPU` in the environment keeps to the CPU.
	pub fn new() -> Self {
		if std::env::var_os("NADE_CPU").is_some() {
			return Self::on_cpu();
		}
		GpuContext::open().map(Self::on_gpu).unwrap_or_default()
	}

	/// Draws on the CPU only.
	pub fn on_cpu() -> Self {
		Self::default()
	}

	/// Draws on the device of `context`.
	pub fn on_gpu(context: GpuContext) -> Self {
		Self {
			gpu: Some(GpuBackend::new(context)),
			..Self::default()
		}
	}

	/// Moves to the device of `context`, keeping what is decoded.
	pub fn use_gpu(&mut self, context: GpuContext) {
		self.gpu = Some(GpuBackend::new(context));
	}

	/// Whether frames are drawn on the GPU.
	pub fn uses_gpu(&self) -> bool {
		self.gpu.is_some()
	}

	/// `(layout, glyph mask)` cache statistics of the text this compositor has drawn.
	pub fn text_cache_stats(&self) -> (CacheStats, CacheStats) {
		(self.sources.text_layouts.stats(), self.sources.glyph_masks.stats())
	}

	/// Render `scene` to an opaque 8-bit sRGB image (flattened over black,
	/// through the scene's view transform).
	pub fn render(&mut self, scene: &Scene) -> RgbaImage {
		let image = self
			.draw_on_gpu(scene, GpuBackend::finish_image)
			.unwrap_or_else(|| self.draw_on_cpu(scene));
		self.sources.media.finish_render();
		image
	}

	/// Like [`Self::render`], leaving the frame on the GPU it was drawn on.
	pub fn render_frame(&mut self, scene: &Scene) -> FrameData {
		let image = match self.draw_on_gpu(scene, GpuBackend::finish_texture) {
			Some(texture) => FrameImage::Texture(texture),
			None => FrameImage::Pixels(self.draw_on_cpu(scene).into_raw().into()),
		};
		self.sources.media.finish_render();
		FrameData {
			width: scene.width,
			height: scene.height,
			image,
		}
	}

	fn draw_on_cpu(&mut self, scene: &Scene) -> RgbaImage {
		let canvas = self.sources.render(&mut CpuBackend, scene);
		encode_display(&canvas, &DisplayTransform::new(&scene.view))
	}

	/// `None` when the CPU has to draw the frame.
	fn draw_on_gpu<T>(
		&mut self,
		scene: &Scene,
		finish: impl FnOnce(&mut GpuBackend, GpuSurface, &DisplayTransform) -> Option<T>,
	) -> Option<T> {
		let gpu = self.gpu.as_mut()?;
		if !gpu.fits(scene.width, scene.height) {
			return None;
		}
		let canvas = self.sources.render(gpu, scene);
		let frame = finish(gpu, canvas, &DisplayTransform::new(&scene.view));
		if gpu.has_failed() {
			tracing::error!("renderer: the GPU failed, drawing on the CPU from now on");
			self.gpu = None;
			return None;
		}
		frame
	}
}

/// What layers show: decoded footage and laid out text.
#[derive(Default)]
struct Sources {
	media: MediaCache,
	text_layouts: TextLayoutCache,
	glyph_masks: GlyphMaskCache,
}

impl Sources {
	/// Render `scene` keeping its alpha (premultiplied scene-linear light).
	fn render<B: Backend>(&mut self, backend: &mut B, scene: &Scene) -> B::Surface {
		let fill = color::premultiplied_linear(scene.background);
		let mut canvas = backend.surface(scene.width as usize, scene.height as usize, fill);
		for layer in &scene.layers {
			self.draw_layer(backend, &mut canvas, layer);
		}
		canvas
	}

	fn draw_layer<B: Backend>(&mut self, backend: &mut B, canvas: &mut B::Surface, layer: &SceneLayer) {
		let paint = Paint {
			matrix: layer.matrix,
			opacity: layer.opacity,
			blend: layer.blend,
		};
		if layer.effects.is_empty() {
			self.draw_content(backend, canvas, layer, &paint);
			return;
		}

		// エフェクトはレイヤー単体の絵に掛け、結果を不透明度・描画モードで合成する
		let [width, height] = B::size(canvas);
		let mut offscreen = backend.surface(width, height, [0.0; 4]);
		let flat = Paint {
			opacity: 1.0,
			blend: BlendMode::Normal,
			..paint
		};
		self.draw_content(backend, &mut offscreen, layer, &flat);
		let ctx = EffectContext {
			scale: layer.effect_scale,
			time: layer.time,
			width,
			height,
		};
		backend.apply_effects(&mut offscreen, &layer.effects, &ctx);
		backend.composite(canvas, &offscreen, paint.opacity, paint.blend);
		backend.recycle(offscreen);
	}

	/// Draw what the layer shows (before effects) with `paint`.
	fn draw_content<B: Backend>(
		&mut self,
		backend: &mut B,
		canvas: &mut B::Surface,
		layer: &SceneLayer,
		paint: &Paint,
	) {
		let scale = layer.matrix.max_scale();
		let (picture, size) = match &layer.kind {
			LayerKind::Text(text) => {
				crate::draw_text(
					backend,
					canvas,
					text,
					paint,
					&self.text_layouts,
					&self.glyph_masks,
					layer.effect_scale,
					layer.time,
				);
				return;
			}
			LayerKind::Solid { size, color } => {
				backend.draw_solid(canvas, *size, *color, paint);
				return;
			}
			LayerKind::Nested { scene, size } => {
				let nested = self.render(backend, scene);
				backend.draw_surface(canvas, &nested, *size, paint);
				backend.recycle(nested);
				return;
			}
			LayerKind::Still {
				path,
				exr_layer,
				color,
				size,
			} => (self.media.still(path, exr_layer.as_deref(), color, scale), *size),
			LayerKind::Sequence {
				sequence,
				exr_layer,
				color,
				key,
				index,
				size,
			} => (
				self.media
					.sequence_frame(sequence, exr_layer.as_deref(), color, *key, *index, scale),
				*size,
			),
			LayerKind::Video {
				path,
				key,
				info,
				color,
				source_time,
			} => (
				self.media.video_frame(path, *key, info, color, *source_time, scale),
				[info.width as f32, info.height as f32],
			),
		};
		if let Some(picture) = picture {
			backend.draw_picture(canvas, &picture, size, paint);
		}
	}
}

/// Surface of one color. Doubling copies keep this cheap in debug builds,
/// where a per-pixel fill of 1920x1080 is slow.
pub(crate) fn filled_surface(width: usize, height: usize, pixel: [f32; 4]) -> Surface {
	let len = width * height;
	let mut pixels = vec![[0.0; 4]; len];
	if len > 0 && pixel != [0.0; 4] {
		pixels[0] = pixel;
		let mut filled = 1;
		while filled < len {
			let take = filled.min(len - filled);
			pixels.copy_within(..take, filled);
			filled += take;
		}
	}
	Surface { width, height, pixels }
}

/// Linear canvas of a premultiplied 8-bit sRGB image.
pub(crate) fn decode_srgb8(image: &RgbaImage) -> Surface {
	let table = color::srgb8_to_linear_table();
	let pixels = image
		.as_raw()
		.par_chunks_exact(4)
		.map(|bytes| color::srgb8_premultiplied_to_linear(table, [bytes[0], bytes[1], bytes[2], bytes[3]]))
		.collect();
	Surface {
		width: image.width() as usize,
		height: image.height() as usize,
		pixels,
	}
}

/// The finished frame flattened over black, shown through `view`, as 8-bit
/// sRGB.
pub(crate) fn encode_display(canvas: &Surface, view: &DisplayTransform) -> RgbaImage {
	if view.is_plain() {
		return encode_srgb8(canvas);
	}
	let mut bytes = vec![0u8; canvas.pixels.len() * 4];
	bytes
		.par_chunks_exact_mut(4)
		.zip(canvas.pixels.par_iter())
		.for_each(|(out, pixel)| {
			// 乗算済みなので、黒の上に置いた光は色の値そのもの
			let [r, g, b] = view
				.display([pixel[0], pixel[1], pixel[2]])
				.map(|value| (value * 255.0 + 0.5) as u8);
			out.copy_from_slice(&[r, g, b, 255]);
		});
	ImageBuffer::from_raw(canvas.width as u32, canvas.height as u32, bytes).expect("buffer matches the canvas")
}

/// The finished frame flattened over black, as 8-bit sRGB (the Standard
/// view). Light past 1 is clipped here and only here.
pub(crate) fn encode_srgb8(canvas: &Surface) -> RgbaImage {
	let mut bytes = vec![0u8; canvas.pixels.len() * 4];
	bytes
		.par_chunks_exact_mut(4)
		.zip(canvas.pixels.par_iter())
		.for_each(|(out, pixel)| {
			// 乗算済みなので、黒の上に置いた色は色の値そのもの
			let [r, g, b, _] = color::linear_premultiplied_to_srgb8([pixel[0], pixel[1], pixel[2], 1.0]);
			out.copy_from_slice(&[r, g, b, 255]);
		});
	ImageBuffer::from_raw(canvas.width as u32, canvas.height as u32, bytes).expect("buffer matches the canvas")
}

/// How a layer lands on the canvas.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Paint {
	/// Layer space (origin at the layer center) → canvas pixels.
	pub matrix: Affine,
	pub opacity: f32,
	pub blend: BlendMode,
}

/// Blend a premultiplied linear source onto a premultiplied linear canvas
/// pixel. Light past 1 is kept, negative light dropped. A source with no
/// alpha but some color (a render's emission) adds its light.
#[inline]
pub(crate) fn composite(pixel: &mut [f32; 4], source: [f32; 4], blend: BlendMode) {
	if is_empty(source) {
		return;
	}
	let sa = source[3].clamp(0.0, 1.0);
	let ba = pixel[3];
	let keep = 1.0 - sa;
	for channel in 0..3 {
		let (cs, cb) = (source[channel].max(0.0), pixel[channel]);
		pixel[channel] = match blend {
			BlendMode::Normal => cs + cb * keep,
			mode => {
				// W3C compositing: 乗算済みのまま非 Normal を混ぜる。α が 0 の光は
				// α を 0 に近づけた極限で混ぜる（Screen や Add なら足される）
				let straight_b = if ba > 0.0 { cb / ba } else { 0.0 };
				let sa_mix = sa.max(1e-12);
				cs * (1.0 - ba) + cb * keep + sa_mix * ba * mode.channel(straight_b, cs / sa_mix)
			}
		};
	}
	pixel[3] = sa + ba * keep;
}

/// Whether a premultiplied pixel adds nothing: no alpha and no light.
#[inline]
fn is_empty(pixel: [f32; 4]) -> bool {
	!pixel.iter().any(|value| *value > 0.0)
}

/// Blend a canvas-sized effect result onto the canvas.
pub(crate) fn composite_surface(canvas: &mut Surface, surface: &Surface, opacity: f32, blend: BlendMode) {
	let opacity = opacity.clamp(0.0, 1.0);
	if opacity <= 0.0 {
		return;
	}
	canvas
		.pixels
		.par_iter_mut()
		.zip(surface.pixels.par_iter())
		.for_each(|(pixel, color)| {
			composite(pixel, color.map(|c| c * opacity), blend);
		});
}

/// Canvas → layer mapping of a `size`d layer centered on its origin.
#[derive(Clone, Copy)]
pub(crate) struct LayerMapping {
	forward: Affine,
	pub inverse: Affine,
	pub half: [f32; 2],
}

impl LayerMapping {
	pub fn new(matrix: Affine, size: [f32; 2]) -> Option<Self> {
		if size[0] <= 0.0 || size[1] <= 0.0 {
			return None;
		}
		Some(Self {
			forward: matrix,
			inverse: matrix.inverse()?,
			half: [size[0] / 2.0, size[1] / 2.0],
		})
	}

	/// Layer-local point (origin at the top-left corner) under a canvas point.
	#[inline]
	fn to_local(self, x: f32, y: f32) -> (f32, f32) {
		let [lx, ly] = self.inverse.apply([x, y]);
		(lx + self.half[0], ly + self.half[1])
	}

	/// Canvas rows / columns the layer can touch, clipped to the canvas.
	pub fn screen_bounds(&self, canvas: (u32, u32)) -> Option<(u32, u32, u32, u32)> {
		let [hx, hy] = self.half;
		let corners = [[-hx, -hy], [hx, -hy], [hx, hy], [-hx, hy]].map(|corner| self.forward.apply(corner));
		let min_x = corners.iter().map(|c| c[0]).fold(f32::INFINITY, f32::min) - 1.0;
		let max_x = corners.iter().map(|c| c[0]).fold(f32::NEG_INFINITY, f32::max) + 1.0;
		let min_y = corners.iter().map(|c| c[1]).fold(f32::INFINITY, f32::min) - 1.0;
		let max_y = corners.iter().map(|c| c[1]).fold(f32::NEG_INFINITY, f32::max) + 1.0;
		if !(min_x.is_finite() && max_x.is_finite() && min_y.is_finite() && max_y.is_finite()) {
			return None;
		}
		let x0 = min_x.floor().max(0.0) as u32;
		let y0 = min_y.floor().max(0.0) as u32;
		let x1 = (max_x.ceil().max(0.0) as u32).min(canvas.0);
		let y1 = (max_y.ceil().max(0.0) as u32).min(canvas.1);
		(x0 < x1 && y0 < y1).then_some((x0, y0, x1, y1))
	}
}

/// Rasterize a layer: `shade(local_x, local_y)` returns the premultiplied
/// linear color of the layer at a point, which is blended onto the canvas.
fn raster(canvas: &mut Surface, mapping: &LayerMapping, paint: &Paint, shade: impl Fn(f32, f32) -> [f32; 4] + Sync) {
	let size = (canvas.width as u32, canvas.height as u32);
	let Some((x0, y0, x1, y1)) = mapping.screen_bounds(size) else {
		return;
	};
	let opacity = paint.opacity.clamp(0.0, 1.0);
	if opacity <= 0.0 {
		return;
	}
	let blend = paint.blend;
	canvas
		.pixels
		.par_chunks_mut(canvas.width.max(1))
		.enumerate()
		.skip(y0 as usize)
		.take((y1 - y0) as usize)
		.for_each(|(y, row)| {
			let py = y as f32 + 0.5;
			for x in x0..x1 {
				let (lx, ly) = mapping.to_local(x as f32 + 0.5, py);
				composite(&mut row[x as usize], shade(lx, ly).map(|c| c * opacity), blend);
			}
		});
}

/// Anti-aliased (possibly rotated / skewed) solid rectangle. `color` is a
/// straight sRGB color, as picked in the UI.
pub(crate) fn draw_solid(canvas: &mut Surface, paint: &Paint, size: [f32; 2], color: [f32; 4]) {
	let Some(mapping) = LayerMapping::new(paint.matrix, size) else {
		return;
	};
	let premultiplied = color::premultiplied_linear(color);
	// 端の被覆率をスクリーン画素単位で求めるため、ローカル距離にスケールを掛ける
	let scale = paint.matrix.axis_scales();
	raster(canvas, &mapping, paint, |lx, ly| {
		let edge_x = (lx.min(size[0] - lx) * scale[0] + 0.5).clamp(0.0, 1.0);
		let edge_y = (ly.min(size[1] - ly) * scale[1] + 0.5).clamp(0.0, 1.0);
		let coverage = edge_x * edge_y;
		premultiplied.map(|channel| channel * coverage)
	});
}

/// Draw a premultiplied picture stretched over `size` layer pixels with
/// bilinear filtering in linear light (transparent outside, which also
/// softens the edges).
pub(crate) fn draw_picture(canvas: &mut Surface, picture: &Picture, size: [f32; 2], paint: &Paint) {
	match picture {
		Picture::Srgb8(image) => {
			// 8bit の素材は読むときにリニアへ直す
			let table = color::srgb8_to_linear_table();
			let (width, data) = (image.width() as usize, image.as_raw());
			draw_texels(canvas, image.dimensions(), size, paint, |x, y| {
				let offset = (y as usize * width + x as usize) * 4;
				let bytes = [data[offset], data[offset + 1], data[offset + 2], data[offset + 3]];
				color::srgb8_premultiplied_to_linear(table, bytes)
			});
		}
		Picture::Linear(image) => {
			draw_texels(canvas, (image.width(), image.height()), size, paint, |x, y| {
				image.texel(x, y)
			});
		}
		Picture::Yuv(frame) => draw_picture(canvas, frame.rgb(), size, paint),
	}
}

/// Draw `texels` (premultiplied linear light of a `width` x `height` grid)
/// stretched over `size` layer pixels, bilinear filtered.
pub(crate) fn draw_texels(
	canvas: &mut Surface,
	(width, height): (u32, u32),
	size: [f32; 2],
	paint: &Paint,
	texel: impl Fn(u32, u32) -> [f32; 4] + Sync,
) {
	let Some(mapping) = LayerMapping::new(paint.matrix, size) else {
		return;
	};
	if width == 0 || height == 0 {
		return;
	}
	let to_texel = [width as f32 / size[0], height as f32 / size[1]];
	let fetch = |x: i64, y: i64| -> [f32; 4] {
		if x < 0 || y < 0 || x >= i64::from(width) || y >= i64::from(height) {
			return [0.0; 4];
		}
		texel(x as u32, y as u32)
	};
	raster(canvas, &mapping, paint, |lx, ly| {
		let u = lx * to_texel[0] - 0.5;
		let v = ly * to_texel[1] - 0.5;
		if u < -1.0 || v < -1.0 || u > width as f32 || v > height as f32 {
			return [0.0; 4];
		}
		let (x, y) = (u.floor(), v.floor());
		let (fx, fy) = (u - x, v - y);
		let (x, y) = (x as i64, y as i64);
		let [a, b, c, d] = [fetch(x, y), fetch(x + 1, y), fetch(x, y + 1), fetch(x + 1, y + 1)];
		let mut out = [0.0; 4];
		for channel in 0..4 {
			let top = a[channel] + (b[channel] - a[channel]) * fx;
			let bottom = c[channel] + (d[channel] - c[channel]) * fx;
			out[channel] = top + (bottom - top) * fy;
		}
		out
	});
}

/// Convenience for tests and tools: render one scene without keeping caches,
/// on the CPU. Tests also hold the GPU to the same picture.
pub fn render_scene(scene: &Scene) -> ImageBuffer<Rgba<u8>, Vec<u8>> {
	let image = Compositor::on_cpu().render(scene);
	#[cfg(test)]
	crate::gpu::tests::assert_same(scene, &image, 2);
	image
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::scene::SceneLayer;
	use nade_core::{NodeId, Transform};
	use nade_domain::{Composition, InstanceContent};

	fn scene(layers: Vec<SceneLayer>) -> Scene {
		Scene {
			width: 100,
			height: 100,
			background: [0.0, 0.0, 0.0, 1.0],
			view: Default::default(),
			layers,
		}
	}

	fn centered(transform: Transform) -> Affine {
		Affine::translate(50.0, 50.0).then_apply(transform.local_matrix())
	}

	fn paint(transform: Transform) -> Paint {
		Paint {
			matrix: centered(transform),
			opacity: transform.opacity,
			blend: BlendMode::Normal,
		}
	}

	fn solid(transform: Transform, color: [f32; 4]) -> SceneLayer {
		SceneLayer::new(
			centered(transform),
			transform.opacity,
			BlendMode::Normal,
			LayerKind::Solid {
				size: [40.0, 20.0],
				color,
			},
		)
	}

	/// Emission with no alpha adds its light; negative light is dropped.
	#[test]
	fn light_without_alpha_adds_and_negative_light_is_dropped() {
		let mut pixel = [0.25, 0.25, 0.25, 1.0];
		composite(&mut pixel, [2.0, 0.0, 0.0, 0.0], BlendMode::Normal);
		assert_eq!(pixel, [2.25, 0.25, 0.25, 1.0]);
		composite(&mut pixel, [0.5, 0.0, 0.0, 0.0], BlendMode::Screen);
		assert_eq!(pixel, [2.75, 0.25, 0.25, 1.0]);
		let mut pixel = [0.25, 0.25, 0.25, 1.0];
		composite(&mut pixel, [-0.5, 0.25, 0.0, 0.5], BlendMode::Normal);
		assert_eq!(pixel, [0.125, 0.375, 0.125, 1.0]);
		let mut pixel = [0.25, 0.25, 0.25, 1.0];
		composite(&mut pixel, [0.0; 4], BlendMode::Multiply);
		assert_eq!(pixel, [0.25, 0.25, 0.25, 1.0]);
	}

	#[test]
	fn background_fills_the_frame() {
		let mut empty = scene(Vec::new());
		empty.background = [1.0, 0.5, 0.0, 1.0];
		let image = render_scene(&empty);
		assert_eq!(image.get_pixel(0, 0).0, [255, 128, 0, 255]);
		assert_eq!(image.get_pixel(99, 99).0, [255, 128, 0, 255]);
	}

	#[test]
	fn solid_covers_its_rectangle_only() {
		let image = render_scene(&scene(vec![solid(Transform::default(), [1.0, 0.0, 0.0, 1.0])]));
		// 中心 (50,50) を中心に 40x20
		assert_eq!(image.get_pixel(50, 50).0, [255, 0, 0, 255]);
		assert_eq!(image.get_pixel(31, 41).0, [255, 0, 0, 255]);
		assert_eq!(image.get_pixel(29, 50).0, [0, 0, 0, 255]);
		assert_eq!(image.get_pixel(50, 39).0, [0, 0, 0, 255]);
	}

	#[test]
	fn opacity_and_rotation_apply_to_solids() {
		let transform = Transform {
			rotation: [0.0, 0.0, 90.0],
			opacity: 0.5,
			..Transform::default()
		};
		let image = render_scene(&scene(vec![solid(transform, [1.0, 1.0, 1.0, 1.0])]));
		let center = image.get_pixel(50, 50)[0];
		// 半分の不透明度はリニアで半分の光（sRGB 188）
		assert!((186..=190).contains(&center), "half opacity, got {center}");
		// 90° 回転で縦長になる
		assert!(image.get_pixel(50, 35)[0] > 100);
		assert_eq!(image.get_pixel(35, 50)[0], 0);
	}

	#[test]
	fn anchor_point_offsets_the_layer() {
		let transform = Transform {
			anchor: [-20.0, -10.0, 0.0],
			..Transform::default()
		};
		// 左上の角がコンポ中心に来る
		let image = render_scene(&scene(vec![solid(transform, [1.0, 1.0, 1.0, 1.0])]));
		assert_eq!(image.get_pixel(51, 51)[0], 255);
		assert_eq!(image.get_pixel(88, 58)[0], 255);
		assert_eq!(image.get_pixel(48, 51)[0], 0);
		assert_eq!(image.get_pixel(51, 48)[0], 0);
	}

	#[test]
	fn blend_modes_mix_with_the_backdrop() {
		let mut grey = scene(Vec::new());
		grey.background = [0.5, 0.5, 0.5, 1.0];
		let mut layer = solid(Transform::default(), [0.5, 1.0, 0.0, 1.0]);
		layer.blend = BlendMode::Multiply;
		grey.layers.push(layer);
		let pixel = render_scene(&grey).get_pixel(50, 50).0;
		// リニアで掛け合わせる: 0.2158 × 0.2158 ≒ 0.0466 → sRGB 60
		assert_eq!(pixel, [60, 128, 0, 255]);

		grey.layers[0].blend = BlendMode::Screen;
		let pixel = render_scene(&grey).get_pixel(50, 50).0;
		// 0.2158 + 0.2158 - 0.0466 ≒ 0.385 → sRGB 166
		assert_eq!(pixel, [166, 255, 128, 255]);
	}

	#[test]
	fn effects_run_on_the_layer_before_opacity() {
		let mut layer = solid(Transform::default(), [1.0, 0.0, 0.0, 1.0]);
		layer.effects = vec![nade_domain::LayerEffect::new(0, nade_domain::EffectKind::Invert).evaluate(0.0)];
		layer.opacity = 0.5;
		let image = render_scene(&scene(vec![layer]));
		// 赤 → シアン、半透明で黒背景に乗る
		assert_eq!(image.get_pixel(50, 50).0, [0, 188, 188, 255]);
		assert_eq!(
			image.get_pixel(5, 5).0,
			[0, 0, 0, 255],
			"outside the layer stays untouched"
		);
	}

	#[test]
	fn blurred_layers_spread_past_their_bounds() {
		let mut layer = solid(Transform::default(), [1.0, 1.0, 1.0, 1.0]);
		let mut blur = nade_domain::LayerEffect::new(0, nade_domain::EffectKind::GaussianBlur);
		blur.set_value_at(0, 0.0, 8.0);
		layer.effects = vec![blur.evaluate(0.0)];
		let image = render_scene(&scene(vec![layer]));
		// 40x20 の矩形の縁 (x=30) の外側にも滲む
		assert!(image.get_pixel(27, 50)[0] > 0);
		assert!(image.get_pixel(50, 50)[0] > 200);
	}

	#[test]
	fn composite_keeps_alpha_on_transparent_canvas() {
		let mut pixel = [0.0; 4];
		composite(&mut pixel, [0.5, 0.0, 0.0, 0.5], BlendMode::Screen);
		assert_eq!(pixel, [0.5, 0.0, 0.0, 0.5]);
		composite(&mut pixel, [0.0, 0.0, 0.5, 0.5], BlendMode::Normal);
		assert_eq!(pixel, [0.25, 0.0, 0.5, 0.75]);
	}

	/// Light past 1 adds up and blends without clipping; only the final
	/// encode clips it.
	#[test]
	fn light_past_one_survives_compositing() {
		let mut pixel = [2.0, 0.5, 0.0, 1.0];
		composite(&mut pixel, [3.0, 0.25, 0.0, 1.0], BlendMode::Add);
		assert_eq!(pixel, [5.0, 0.75, 0.0, 1.0]);
		composite(&mut pixel, [0.5, 0.5, 0.5, 0.5], BlendMode::Normal);
		assert_eq!(pixel, [3.0, 0.875, 0.5, 1.0]);
		let canvas = Surface {
			width: 1,
			height: 1,
			pixels: vec![pixel],
		};
		assert_eq!(encode_srgb8(&canvas).get_pixel(0, 0).0[0], 255);
	}

	fn black(width: usize, height: usize) -> Surface {
		filled_surface(width, height, [0.0, 0.0, 0.0, 1.0])
	}

	#[test]
	fn pictures_draw_pixel_exact_at_identity() {
		let mut image = RgbaImage::new(4, 2);
		for (x, y, pixel) in image.enumerate_pixels_mut() {
			*pixel = Rgba([(x * 60) as u8, (y * 200) as u8, 7, 255]);
		}
		let mut canvas = black(4, 2);
		let paint = Paint {
			matrix: Affine::translate(2.0, 1.0),
			opacity: 1.0,
			blend: BlendMode::Normal,
		};
		draw_picture(&mut canvas, &Picture::Srgb8(image.clone()), [4.0, 2.0], &paint);
		assert_eq!(encode_srgb8(&canvas), image);
	}

	#[test]
	fn scaled_pictures_cover_the_scaled_area() {
		let picture = Picture::Srgb8(RgbaImage::from_pixel(10, 10, Rgba([0, 255, 0, 255])));
		let transform = Transform {
			scale: [2.0, 2.0, 1.0],
			..Transform::default()
		};
		let mut canvas = black(100, 100);
		draw_picture(&mut canvas, &picture, [10.0, 10.0], &paint(transform));
		let image = encode_srgb8(&canvas);
		assert_eq!(image.get_pixel(41, 41).0, [0, 255, 0, 255]);
		assert_eq!(image.get_pixel(58, 58).0, [0, 255, 0, 255]);
		assert_eq!(image.get_pixel(38, 50).0, [0, 0, 0, 255]);
	}

	/// Float footage keeps its light past 1 on the canvas.
	#[test]
	fn linear_pictures_draw_their_light() {
		let picture = Picture::Linear(nade_media::LinearImage::from_pixel(2, 2, [6.0, 0.2158, 0.0, 1.0]));
		let mut canvas = black(2, 2);
		let paint = Paint {
			matrix: Affine::translate(1.0, 1.0),
			opacity: 1.0,
			blend: BlendMode::Normal,
		};
		draw_picture(&mut canvas, &picture, [2.0, 2.0], &paint);
		assert!((canvas.get(0, 0)[0] - 6.0).abs() < 1e-2, "{:?}", canvas.get(0, 0));
		assert_eq!(encode_srgb8(&canvas).get_pixel(0, 0).0, [255, 128, 0, 255]);
	}

	/// The scene's view transform shapes the finished frame: exposure scales
	/// the light, and a tone mapping rolls bright light off below white.
	#[test]
	fn scenes_show_through_their_view() {
		use nade_core::color::{ColorView, ViewTransform};
		let mut white = scene(Vec::new());
		white.background = [1.0; 4];
		white.view.exposure = -1.0;
		assert_eq!(render_scene(&white).get_pixel(0, 0).0, [188, 188, 188, 255]);
		white.view = ColorView {
			transform: ViewTransform::PbrNeutral,
			..ColorView::default()
		};
		let [r, g, b, _] = render_scene(&white).get_pixel(0, 0).0;
		assert!(r == g && g == b && (200..255).contains(&r), "{r}");
	}

	#[test]
	fn scene_follows_draw_order_visibility_and_resolution() {
		let mut composition = Composition::new(nade_core::CompositionId::new(0), "Test", 200, 100, 30.0);
		let top = composition.add_instance_named(NodeId::new(0), "Top");
		top.set_content(InstanceContent::solid(10.0, 10.0, [1.0, 0.0, 0.0, 1.0]));
		top.transform.position = [20.0, 0.0, 0.0];
		let bottom = composition.add_instance_named(NodeId::new(1), "Bottom");
		bottom.set_content(InstanceContent::solid(10.0, 10.0, [0.0, 0.0, 1.0, 1.0]));
		bottom.set_start_time(6.0);
		composition.add_instance_named(NodeId::new(2), "Null");

		let at_one = Scene::from_composition(&composition, 1.0, 0.5, |_| true, &());
		assert_eq!((at_one.width, at_one.height), (100, 50));
		assert_eq!(at_one.layers.len(), 1, "inactive and empty layers are skipped");
		// 半分の解像度: 中心 (50,25) + 20*0.5
		assert_eq!(at_one.layers[0].matrix.apply([0.0, 0.0]), [60.0, 25.0]);
		assert_eq!(at_one.layers[0].matrix.axis_scales(), [0.5, 0.5]);

		let at_seven = Scene::from_composition(&composition, 7.0, 1.0, |_| true, &());
		assert_eq!(at_seven.layers.len(), 1);
		let hidden = Scene::from_composition(&composition, 1.0, 1.0, |track| track != 0, &());
		assert!(hidden.layers.is_empty());
	}

	#[test]
	fn children_follow_their_parent() {
		let mut composition = Composition::new(nade_core::CompositionId::new(0), "Test", 100, 100, 30.0);
		let parent = composition.add_instance_named(NodeId::new(0), "Null").id();
		let child = composition.add_instance_named(NodeId::new(1), "Child");
		child.set_content(InstanceContent::solid(10.0, 10.0, [1.0, 1.0, 1.0, 1.0]));
		child.transform.position = [10.0, 0.0, 0.0];
		let child = child.id();
		composition.set_parent(child, Some(parent), 0.0);
		composition.get_mut(parent).unwrap().transform.rotation[2] = 90.0;

		let scene = Scene::from_composition(&composition, 0.0, 1.0, |_| true, &());
		let [x, y] = scene.layers[0].matrix.apply([0.0, 0.0]);
		assert!((x - 50.0).abs() < 1e-3 && (y - 60.0).abs() < 1e-3, "({x}, {y})");
	}

	/// A solid that matches its composition takes the size of the composition it is drawn in,
	/// also after the composition is resized and inside a nested composition.
	#[test]
	fn composition_solids_take_their_composition_size() {
		let mut project = nade_domain::Project::default();
		let main = project.create_composition("Main", 100, 100, 30.0);
		let inner = project.create_composition("Inner", 40, 20, 30.0);
		for id in [main, inner] {
			let comp = project.composition_mut(&id).unwrap();
			let solid = comp.add_instance_named(NodeId::new(0), "Solid");
			solid.set_content(InstanceContent::composition_solid([1.0, 1.0], [1.0; 4]));
		}
		let layer = project
			.composition_mut(&main)
			.unwrap()
			.add_instance_named(NodeId::new(1), "Inner");
		layer.set_content(InstanceContent::Composition(inner));
		project.composition_mut(&main).unwrap().set_size(64, 32);

		let comp = project.composition(&main).unwrap();
		let scene = Scene::from_composition(comp, 0.0, 1.0, |_| true, &project);
		let sizes: Vec<[f32; 2]> = scene
			.layers
			.iter()
			.flat_map(|layer| match &layer.kind {
				LayerKind::Solid { size, .. } => vec![*size],
				LayerKind::Nested { scene, .. } => scene
					.layers
					.iter()
					.filter_map(|layer| match layer.kind {
						LayerKind::Solid { size, .. } => Some(size),
						_ => None,
					})
					.collect(),
				_ => Vec::new(),
			})
			.collect();
		assert_eq!(sizes.len(), 2);
		assert!(sizes.contains(&[64.0, 32.0]), "{sizes:?}");
		assert!(sizes.contains(&[40.0, 20.0]), "{sizes:?}");
	}

	#[test]
	fn image_sequences_play_one_frame_per_composition_frame() {
		let dir = std::env::temp_dir().join(format!("nade-renderer-sequence-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let sequence =
			nade_core::ImageSequence::from_numbers(dir, "s.".into(), ".png".into(), 4, [10, 11, 13]).unwrap();
		for (number, color) in [(10, [255, 0, 0, 255]), (11, [0, 255, 0, 255]), (13, [0, 0, 255, 255])] {
			image::RgbaImage::from_pixel(100, 100, Rgba(color))
				.save(sequence.path(number))
				.unwrap();
		}
		let mut composition = Composition::new(nade_core::CompositionId::new(0), "Test", 100, 100, 10.0);
		let layer = composition.add_instance_at(NodeId::new(0), "Seq", 1.0, sequence.duration(10.0));
		layer.set_content(InstanceContent::Media(nade_domain::MediaSource::image_sequence(
			nade_core::AssetId::new(0),
			sequence.path(10),
			nade_core::MediaInfo::still(100, 100),
			sequence,
			10.0,
		)));

		let mut compositor = Compositor::new();
		let mut pixel_at = |time: f32| {
			let scene = Scene::from_composition(&composition, time, 1.0, |_| true, &());
			compositor.render(&scene).get_pixel(50, 50).0
		};
		assert_eq!(pixel_at(1.0), [255, 0, 0, 255]);
		assert_eq!(pixel_at(1.1), [0, 255, 0, 255]);
		// 12 は欠けているので 11 のまま
		assert_eq!(pixel_at(1.2), [0, 255, 0, 255]);
		assert_eq!(pixel_at(1.39), [0, 0, 255, 255]);
	}

	/// Footage is read as its asset says: here 8-bit values taken as linear
	/// light, so mid grey comes out brighter.
	#[test]
	fn footage_follows_its_asset_input_color() {
		let dir = std::env::temp_dir().join(format!("nade-renderer-input-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("grey.png");
		image::RgbaImage::from_pixel(10, 10, Rgba([128, 128, 128, 255]))
			.save(&path)
			.unwrap();
		let mut project = nade_domain::Project::default();
		let asset = project.import_media(&path, None).unwrap();
		let main = project.create_composition("Main", 10, 10, 30.0);
		let layer = project
			.composition_mut(&main)
			.unwrap()
			.add_instance_named(NodeId::new(0), "Grey");
		layer.set_content(InstanceContent::Media(nade_domain::MediaSource {
			asset,
			kind: nade_domain::MediaKind::Image,
			path,
			info: nade_core::MediaInfo::still(10, 10),
			sequence: None,
			exr_layer: None,
		}));
		let render = |project: &nade_domain::Project| {
			let composition = project.composition(&main).unwrap();
			let scene = Scene::from_composition(composition, 0.0, 1.0, |_| true, project);
			Compositor::new().render(&scene).get_pixel(5, 5).0
		};
		assert_eq!(render(&project), [128, 128, 128, 255]);
		project.asset_mut(asset).unwrap().color.space = nade_core::color::InputColorSpace::LinearRec709;
		assert_eq!(render(&project), [188, 188, 188, 255]);
	}

	#[test]
	fn nested_compositions_render_inside_their_layer() {
		let mut project = nade_domain::Project::default();
		let main = project.create_composition("Main", 100, 100, 30.0);
		let inner = project.create_composition("Inner", 100, 100, 30.0);
		{
			let inner = project.composition_mut(&inner).unwrap();
			inner.set_background([1.0, 1.0, 1.0, 1.0]);
			let solid = inner.add_instance_named(NodeId::new(0), "Red");
			solid.set_content(InstanceContent::solid(20.0, 20.0, [1.0, 0.0, 0.0, 1.0]));
			solid.set_start_time(1.0);
		}
		let layer = project
			.composition_mut(&main)
			.unwrap()
			.add_instance_named(NodeId::new(1), "Inner");
		layer.set_content(InstanceContent::Composition(inner));
		layer.transform.position = [25.0, 0.0, 0.0];
		layer.source_offset = 1.0;

		let comp = project.composition(&main).unwrap();
		let scene = Scene::from_composition(comp, 0.0, 1.0, |_| true, &project);
		let image = render_scene(&scene);
		// ネスト側の背景は透明、中身はレイヤー位置ぶんずれる
		assert_eq!(image.get_pixel(75, 50).0, [255, 0, 0, 255]);
		assert_eq!(image.get_pixel(50, 50).0, [0, 0, 0, 255]);

		// 自分自身を含むループは描かない
		let looped = project
			.composition_mut(&inner)
			.unwrap()
			.add_instance_named(NodeId::new(2), "Loop");
		looped.set_content(InstanceContent::Composition(main));
		let comp = project.composition(&main).unwrap();
		let scene = Scene::from_composition(comp, 0.0, 1.0, |_| true, &project);
		let LayerKind::Nested { scene: nested, .. } = &scene.layers[0].kind else {
			panic!("expected nested layer");
		};
		assert!(
			nested
				.layers
				.iter()
				.all(|layer| !matches!(layer.kind, LayerKind::Nested { .. }))
		);
	}
}
