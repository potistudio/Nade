//! Draws scenes on the GPU.
//!
//! Surfaces are half float textures in premultiplied scene-linear light.
//! Every step is a pass over (a part of) a surface; a frame's passes are
//! recorded in one command buffer and submitted when the frame is finished.
//! Results match the CPU ([`crate::backend::CpuBackend`]) but for rounding.

mod display;
mod effects;
mod footage;
mod pipelines;
#[cfg(test)]
pub(crate) mod tests;
mod textures;

use bytemuck::cast_slice;
use half::slice::HalfFloatSliceExt;
use half::vec::HalfFloatVecExt;
use image::RgbaImage;
use nade_color::DisplayTransform;
use nade_core::BlendMode;
use nade_core::color::premultiplied_linear;
use nade_effect_model::EvaluatedEffect;
use nade_effects::EffectContext;
use nade_gpu::GpuContext;
use nade_media::Picture;
use nade_text_render::TextLayer;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crate::backend::Backend;
use crate::compositor::{LayerMapping, Paint};
use display::DisplayTables;
use pipelines::{Blend, Pipelines};
pub(crate) use textures::GpuSurface;
use textures::{Outputs, Pool, SURFACE_FORMAT, Uploads};

/// Longest a frame may take before the GPU counts as hung.
const TIMEOUT: Duration = Duration::from_secs(10);
/// Pause between looking whether the GPU has finished a frame.
const POLL_INTERVAL: Duration = Duration::from_micros(200);

/// Values of `encoding` in `composite.wgsl`.
const LINEAR: f32 = 0.0;
const SRGB8: f32 = 1.0;
const SRGB_FLOAT: f32 = 2.0;

/// Rectangle of canvas pixels: left, top, width, height.
type Area = [u32; 4];

pub(crate) struct GpuBackend {
	context: GpuContext,
	pipelines: Pipelines,
	pool: Pool,
	uploads: Uploads,
	outputs: Outputs,
	tables: DisplayTables,
	/// Commands of the frame being drawn.
	encoder: Option<wgpu::CommandEncoder>,
	/// Something of the frame being drawn does not fit the GPU.
	too_large: bool,
	timed_out: bool,
	readback: Option<wgpu::Buffer>,
}

impl GpuBackend {
	pub fn new(context: GpuContext) -> Self {
		Self {
			pipelines: Pipelines::new(&context.device),
			pool: Pool::default(),
			uploads: Uploads::default(),
			outputs: Outputs::default(),
			tables: DisplayTables::default(),
			encoder: None,
			too_large: false,
			timed_out: false,
			readback: None,
			context,
		}
	}

	/// Whether a picture of this size fits a texture.
	pub fn fits(&self, width: u32, height: u32) -> bool {
		let limit = self.context.device.limits().max_texture_dimension_2d;
		width.max(height) <= limit && width.min(height) > 0
	}

	pub fn has_failed(&self) -> bool {
		self.timed_out || self.context.has_failed()
	}

	fn encoder(&mut self) -> &mut wgpu::CommandEncoder {
		self.encoder.get_or_insert_with(|| {
			self.context
				.device
				.create_command_encoder(&wgpu::CommandEncoderDescriptor {
					label: Some("Nade frame"),
				})
		})
	}

	fn acquire(&mut self, width: u32, height: u32) -> GpuSurface {
		self.pool.surface(&self.context.device, width, height)
	}

	/// Runs `entry` over `area` of `target` (all of it for `None`).
	fn draw(
		&mut self,
		entry: &'static str,
		blend: Blend,
		target: &wgpu::TextureView,
		area: Option<Area>,
		inputs: Inputs<'_>,
		params: &[[f32; 4]],
	) {
		let group = self.pipelines.bind(&self.context.device, inputs, params);
		let pipeline = self.pipelines.render(&self.context.device, entry, blend);
		let load = match (blend, area) {
			// 全面を書き換えるパスは前の中身を読み込まない
			(Blend::Replace | Blend::Display, None) => wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
			_ => wgpu::LoadOp::Load,
		};
		let mut pass = begin_pass(self.encoder(), target, load);
		pass.set_pipeline(&pipeline);
		pass.set_bind_group(0, &group, &[]);
		if let Some([x, y, width, height]) = area {
			pass.set_scissor_rect(x, y, width, height);
		}
		pass.draw(0..3, 0..1);
	}

	/// Draws `ink` onto the canvas.
	fn paint(
		&mut self,
		ink: Ink<'_>,
		canvas: &GpuSurface,
		area: Area,
		opacity: f32,
		blend: BlendMode,
		placement: [[f32; 4]; 4],
	) {
		let opacity = opacity.clamp(0.0, 1.0);
		if opacity <= 0.0 || area[2] == 0 || area[3] == 0 {
			return;
		}
		let [a, b, c, d] = placement;
		let params = [[opacity, blend_index(blend), ink.encoding, 0.0], a, b, c, d];
		if blend == BlendMode::Normal {
			let inputs = Inputs {
				source: ink.source,
				..Inputs::default()
			};
			self.draw(ink.entry, Blend::Over, &canvas.view, Some(area), inputs, &params);
			return;
		}
		// 下の絵を読みながらは書けないので、触る範囲だけ写しを取る
		let backdrop = self.acquire(canvas.width, canvas.height);
		let origin = wgpu::Origin3d {
			x: area[0],
			y: area[1],
			z: 0,
		};
		let at = |texture| wgpu::TexelCopyTextureInfo {
			texture,
			mip_level: 0,
			origin,
			aspect: wgpu::TextureAspect::All,
		};
		self.encoder()
			.copy_texture_to_texture(at(&canvas.texture), at(&backdrop.texture), extent(area[2], area[3]));
		let inputs = Inputs {
			source: ink.source,
			second: Some(&backdrop.view),
			..Inputs::default()
		};
		self.draw(ink.entry, Blend::Mix, &canvas.view, Some(area), inputs, &params);
		self.pool.recycle(backdrop);
	}

	/// Draws `ink` stretched over a layer of `size` pixels.
	fn paint_layer(&mut self, ink: Ink<'_>, canvas: &GpuSurface, size: [f32; 2], color: [f32; 4], paint: &Paint) {
		let Some(mapping) = LayerMapping::new(paint.matrix, size) else {
			return;
		};
		let Some((x0, y0, x1, y1)) = mapping.screen_bounds((canvas.width, canvas.height)) else {
			return;
		};
		let inverse = mapping.inverse;
		let scale = paint.matrix.axis_scales();
		let placement = [
			[inverse.a, inverse.b, inverse.c, inverse.d],
			[inverse.tx, inverse.ty, mapping.half[0], mapping.half[1]],
			[size[0], size[1], scale[0], scale[1]],
			color,
		];
		let area = [x0, y0, x1 - x0, y1 - y0];
		self.paint(ink, canvas, area, paint.opacity, paint.blend, placement);
	}

	/// The canvas through the view transform, on a texture of its own.
	/// `None` when the frame has to be drawn on the CPU.
	fn encode_display(&mut self, canvas: GpuSurface, view: &DisplayTransform) -> Option<Arc<wgpu::Texture>> {
		if std::mem::take(&mut self.too_large) {
			// 途中まで記録した分は捨てる
			self.encoder = None;
			self.uploads.abandon_frame();
			self.pool.recycle(canvas);
			self.end_frame();
			return None;
		}
		let output = self.outputs.next(&self.context.device, canvas.width, canvas.height);
		let target = output.create_view(&wgpu::TextureViewDescriptor::default());
		let (params, tables) = self.tables.of(&self.context.device, view);
		let inputs = Inputs {
			source: Some(&canvas.view),
			tables: tables.as_ref(),
			..Inputs::default()
		};
		self.draw("fs_display", Blend::Display, &target, None, inputs, &params);
		self.pool.recycle(canvas);
		Some(output)
	}

	fn submit(&mut self) -> wgpu::SubmissionIndex {
		let commands = self.encoder.take().map(wgpu::CommandEncoder::finish);
		let index = self.context.queue.submit(commands);
		self.end_frame();
		index
	}

	fn end_frame(&mut self) {
		self.uploads.end_frame(&mut self.pool);
		self.pool.end_frame();
	}

	/// Submits the frame and waits until it is drawn. The device may be the
	/// window's: it is only looked at now and then, never blocked on, as a
	/// blocking wait would hold up the window's own submissions.
	pub fn finish_texture(&mut self, canvas: GpuSurface, view: &DisplayTransform) -> Option<Arc<wgpu::Texture>> {
		let output = self.encode_display(canvas, view)?;
		self.submit();
		let done = Arc::new(AtomicBool::new(false));
		let flag = Arc::clone(&done);
		self.context
			.queue
			.on_submitted_work_done(move || flag.store(true, Ordering::Release));
		let started = Instant::now();
		while !done.load(Ordering::Acquire) {
			if self.context.device.poll(wgpu::PollType::Poll).is_err() || started.elapsed() > TIMEOUT {
				self.timed_out = true;
				return None;
			}
			if !done.load(Ordering::Acquire) {
				std::thread::sleep(POLL_INTERVAL);
			}
		}
		Some(output)
	}

	/// Submits the frame and reads it back.
	pub fn finish_image(&mut self, canvas: GpuSurface, view: &DisplayTransform) -> Option<RgbaImage> {
		let (width, height) = (canvas.width, canvas.height);
		let output = self.encode_display(canvas, view)?;
		let row = width as usize * 4;
		let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize);
		let bytes = (padded * height as usize) as u64;
		let buffer = match self.readback.take() {
			Some(buffer) if buffer.size() == bytes => buffer,
			_ => self.context.device.create_buffer(&wgpu::BufferDescriptor {
				label: Some("Nade readback"),
				size: bytes,
				usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
				mapped_at_creation: false,
			}),
		};
		self.encoder().copy_texture_to_buffer(
			output.as_image_copy(),
			wgpu::TexelCopyBufferInfo {
				buffer: &buffer,
				layout: wgpu::TexelCopyBufferLayout {
					offset: 0,
					bytes_per_row: Some(padded as u32),
					rows_per_image: None,
				},
			},
			extent(width, height),
		);
		let submission = self.submit();
		let (sender, mapped) = mpsc::channel();
		buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
			let _ = sender.send(result.is_ok());
		});
		let waited = self.context.device.poll(wgpu::PollType::Wait {
			submission_index: Some(submission),
			timeout: Some(TIMEOUT),
		});
		// 同じデバイスを使う別のスレッドが完了を受け取り、これから知らせてくることがある
		if waited.is_err() || mapped.recv_timeout(TIMEOUT) != Ok(true) {
			self.timed_out = true;
			return None;
		}
		let mut pixels = Vec::with_capacity(row * height as usize);
		for line in buffer.slice(..).get_mapped_range().chunks_exact(padded) {
			pixels.extend_from_slice(&line[..row]);
		}
		buffer.unmap();
		self.readback = Some(buffer);
		RgbaImage::from_raw(width, height, pixels)
	}
}

impl Backend for GpuBackend {
	type Surface = GpuSurface;

	fn surface(&mut self, width: usize, height: usize, fill: [f32; 4]) -> GpuSurface {
		// 大きすぎるネストは描かず、フレームごと CPU に任せる
		let (width, height) = if self.fits(width as u32, height as u32) {
			(width as u32, height as u32)
		} else {
			self.too_large = true;
			(1, 1)
		};
		let surface = self.acquire(width, height);
		let [r, g, b, a] = fill.map(f64::from);
		begin_pass(
			self.encoder(),
			&surface.view,
			wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a }),
		);
		surface
	}

	fn recycle(&mut self, surface: GpuSurface) {
		self.pool.recycle(surface);
	}

	fn size(surface: &GpuSurface) -> [usize; 2] {
		[surface.width as usize, surface.height as usize]
	}

	fn draw_solid(&mut self, canvas: &mut GpuSurface, size: [f32; 2], color: [f32; 4], paint: &Paint) {
		let color = premultiplied_linear(color);
		let ink = Ink {
			entry: "fs_solid",
			source: None,
			encoding: LINEAR,
		};
		self.paint_layer(ink, canvas, size, color, paint);
	}

	fn draw_picture(&mut self, canvas: &mut GpuSurface, picture: &Arc<Picture>, size: [f32; 2], paint: &Paint) {
		let (width, height) = picture.dimensions();
		if width == 0 || height == 0 {
			return;
		}
		if !self.fits(width, height) {
			self.too_large = true;
			return;
		}
		if let Picture::Yuv(frame) = &**picture
			&& !self.fits(width, frame.packed_rows())
		{
			// 平面を並べたテクスチャが上限を超える大きさは、RGB にしてから渡す
			return self.draw_picture(canvas, frame.rgb(), size, paint);
		}
		let view = match self.uploads.known(picture) {
			Some(view) => view,
			None => self.load_picture(picture),
		};
		let encoding = match **picture {
			Picture::Srgb8(_) => SRGB8,
			Picture::Linear(_) | Picture::Yuv(_) => LINEAR,
		};
		let ink = Ink {
			entry: "fs_picture",
			source: Some(&view),
			encoding,
		};
		self.paint_layer(ink, canvas, size, [0.0; 4], paint);
	}

	fn draw_surface(&mut self, canvas: &mut GpuSurface, surface: &GpuSurface, size: [f32; 2], paint: &Paint) {
		let ink = Ink {
			entry: "fs_picture",
			source: Some(&surface.view),
			encoding: LINEAR,
		};
		self.paint_layer(ink, canvas, size, [0.0; 4], paint);
	}

	fn draw_text(&mut self, canvas: &mut GpuSurface, text: &TextLayer, opacity: f32, blend: BlendMode) {
		if text.left < 0 || text.top < 0 || text.width == 0 || text.height == 0 {
			return;
		}
		let (left, top) = (text.left as u32, text.top as u32);
		let (Some(right), Some(bottom)) = (canvas.width.checked_sub(left), canvas.height.checked_sub(top)) else {
			return;
		};
		let halves = Vec::<half::f16>::from_f32_slice(cast_slice(&text.pixels));
		let view = self.uploads.once(
			&self.context,
			&mut self.pool,
			SURFACE_FORMAT,
			[text.width, text.height],
			cast_slice::<u16, u8>(halves.reinterpret_cast()),
		);
		let area = [left, top, text.width.min(right), text.height.min(bottom)];
		let place = [left as f32, top as f32, 0.0, 0.0];
		let ink = Ink {
			entry: "fs_place",
			source: Some(&view),
			encoding: SRGB_FLOAT,
		};
		self.paint(ink, canvas, area, opacity, blend, [[0.0; 4], [0.0; 4], [0.0; 4], place]);
	}

	fn composite(&mut self, canvas: &mut GpuSurface, surface: &GpuSurface, opacity: f32, blend: BlendMode) {
		let area = [0, 0, canvas.width, canvas.height];
		let ink = Ink {
			entry: "fs_place",
			source: Some(&surface.view),
			encoding: LINEAR,
		};
		self.paint(ink, canvas, area, opacity, blend, [[0.0; 4]; 4]);
	}

	fn apply_effects(&mut self, surface: &mut GpuSurface, effects: &[EvaluatedEffect], ctx: &EffectContext) {
		for effect in effects {
			self.apply_effect(surface, effect, ctx);
		}
	}
}

/// What a pass reads (missing textures read as transparent).
#[derive(Default)]
struct Inputs<'a> {
	source: Option<&'a wgpu::TextureView>,
	second: Option<&'a wgpu::TextureView>,
	tables: Option<&'a wgpu::Buffer>,
}

/// A source of `composite.wgsl`: the shader, the texture it reads and how
/// that stores its pixels.
struct Ink<'a> {
	entry: &'static str,
	source: Option<&'a wgpu::TextureView>,
	encoding: f32,
}

/// Values of `mode` in `composite.wgsl`.
fn blend_index(blend: BlendMode) -> f32 {
	match blend {
		BlendMode::Normal => 0.0,
		BlendMode::Add => 1.0,
		BlendMode::Screen => 2.0,
		BlendMode::Multiply => 3.0,
		BlendMode::Overlay => 4.0,
		BlendMode::Lighten => 5.0,
		BlendMode::Darken => 6.0,
		BlendMode::Difference => 7.0,
	}
}

fn extent(width: u32, height: u32) -> wgpu::Extent3d {
	wgpu::Extent3d {
		width,
		height,
		depth_or_array_layers: 1,
	}
}

fn begin_pass<'a>(
	encoder: &'a mut wgpu::CommandEncoder,
	target: &wgpu::TextureView,
	load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'a> {
	encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
		label: None,
		color_attachments: &[Some(wgpu::RenderPassColorAttachment {
			view: target,
			depth_slice: None,
			resolve_target: None,
			ops: wgpu::Operations {
				load,
				store: wgpu::StoreOp::Store,
			},
		})],
		..Default::default()
	})
}
