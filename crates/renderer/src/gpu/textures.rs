//! Textures kept between frames.

use nade_gpu::GpuContext;
use nade_media::Picture;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use super::extent;

/// Surfaces and float footage.
pub(super) const SURFACE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub(super) const PICTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Frames an unused texture is kept for.
const IDLE_FRAMES: u64 = 8;
/// Footage kept on the GPU before the least recently drawn is dropped.
const UPLOAD_BUDGET: u64 = 512 * 1024 * 1024;

/// A texture of the pool. Give it back with [`Pool::recycle`].
#[derive(Debug)]
pub(crate) struct GpuSurface {
	pub texture: wgpu::Texture,
	pub view: wgpu::TextureView,
	pub width: u32,
	pub height: u32,
}

impl GpuSurface {
	fn bytes(&self) -> u64 {
		let pixel = self.texture.format().block_copy_size(None).unwrap_or(8);
		u64::from(self.width) * u64::from(self.height) * u64::from(pixel)
	}
}

/// Textures waiting to be used again.
#[derive(Default)]
pub(super) struct Pool {
	free: Vec<(u64, GpuSurface)>,
	frame: u64,
}

impl Pool {
	/// Surface with undefined content. One given back during the same frame
	/// may be handed out again: passes run in the order they are recorded.
	pub fn surface(&mut self, device: &wgpu::Device, width: u32, height: u32) -> GpuSurface {
		let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
			| wgpu::TextureUsages::TEXTURE_BINDING
			| wgpu::TextureUsages::STORAGE_BINDING
			| wgpu::TextureUsages::COPY_SRC
			| wgpu::TextureUsages::COPY_DST;
		self.take(device, SURFACE_FORMAT, usage, width, height)
	}

	fn upload(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, width: u32, height: u32) -> GpuSurface {
		let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
		self.take(device, format, usage, width, height)
	}

	fn take(
		&mut self,
		device: &wgpu::Device,
		format: wgpu::TextureFormat,
		usage: wgpu::TextureUsages,
		width: u32,
		height: u32,
	) -> GpuSurface {
		let fitting = self.free.iter().position(|(_, surface)| {
			surface.width == width
				&& surface.height == height
				&& surface.texture.format() == format
				&& surface.texture.usage() == usage
		});
		if let Some(index) = fitting {
			return self.free.swap_remove(index).1;
		}
		let texture = device.create_texture(&wgpu::TextureDescriptor {
			label: Some("Nade surface"),
			size: extent(width, height),
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format,
			usage,
			view_formats: &[],
		});
		GpuSurface {
			view: texture.create_view(&wgpu::TextureViewDescriptor::default()),
			texture,
			width,
			height,
		}
	}

	pub fn recycle(&mut self, surface: GpuSurface) {
		self.free.push((self.frame, surface));
	}

	pub fn end_frame(&mut self) {
		self.frame += 1;
		let frame = self.frame;
		self.free.retain(|(used, _)| frame - used <= IDLE_FRAMES);
	}
}

struct Upload {
	/// Keeps the address of the picture from being used for another one.
	picture: Weak<Picture>,
	surface: GpuSurface,
	last_used: u64,
	/// The frame whose passes draw the picture, if it is not just copied.
	drawn_in: Option<u64>,
}

/// Pictures copied to the GPU.
#[derive(Default)]
pub(super) struct Uploads {
	/// Footage by the address of its decoded picture.
	pictures: HashMap<usize, Upload>,
	/// Used by the frame being drawn only. Copies run before the frame's
	/// passes, so these must not be written again until it is submitted.
	once: Vec<GpuSurface>,
	frame: u64,
}

impl Uploads {
	/// Texture of a picture that is on the GPU already.
	pub fn known(&mut self, picture: &Arc<Picture>) -> Option<wgpu::TextureView> {
		let upload = self.pictures.get_mut(&(Arc::as_ptr(picture) as usize))?;
		upload.last_used = self.frame;
		Some(upload.surface.view.clone())
	}

	/// Copies the pixels of a decoded picture to the GPU.
	pub fn copy(
		&mut self,
		context: &GpuContext,
		pool: &mut Pool,
		picture: &Arc<Picture>,
		format: wgpu::TextureFormat,
		bytes: &[u8],
	) -> wgpu::TextureView {
		let (width, height) = picture.dimensions();
		let surface = pool.upload(&context.device, format, width, height);
		write(context, &surface, bytes);
		self.keep(picture, surface, None)
	}

	/// Keeps the surface the passes of this frame draw `picture` on.
	pub fn keep_drawn(&mut self, picture: &Arc<Picture>, surface: GpuSurface) -> wgpu::TextureView {
		self.keep(picture, surface, Some(self.frame))
	}

	fn keep(&mut self, picture: &Arc<Picture>, surface: GpuSurface, drawn_in: Option<u64>) -> wgpu::TextureView {
		let view = surface.view.clone();
		let upload = Upload {
			picture: Arc::downgrade(picture),
			surface,
			last_used: self.frame,
			drawn_in,
		};
		self.pictures.insert(Arc::as_ptr(picture) as usize, upload);
		view
	}

	/// The passes recorded for this frame never run: forgets what they were
	/// to draw.
	pub fn abandon_frame(&mut self) {
		let frame = self.frame;
		self.pictures.retain(|_, upload| upload.drawn_in != Some(frame));
	}

	/// Texture of pixels drawn in this frame only.
	pub fn once(
		&mut self,
		context: &GpuContext,
		pool: &mut Pool,
		format: wgpu::TextureFormat,
		[width, height]: [u32; 2],
		bytes: &[u8],
	) -> wgpu::TextureView {
		let surface = pool.upload(&context.device, format, width, height);
		write(context, &surface, bytes);
		let view = surface.view.clone();
		self.once.push(surface);
		view
	}

	/// Call once the frame is submitted: gives back the textures of pictures
	/// that are gone (a video's last frame) and those past the budget.
	pub fn end_frame(&mut self, pool: &mut Pool) {
		for surface in self.once.drain(..) {
			pool.recycle(surface);
		}
		let gone: Vec<usize> = self
			.pictures
			.iter()
			.filter(|(_, upload)| upload.picture.strong_count() == 0)
			.map(|(key, _)| *key)
			.collect();
		for upload in gone.iter().filter_map(|key| self.pictures.remove(key)) {
			pool.recycle(upload.surface);
		}
		let mut total: u64 = self.pictures.values().map(|upload| upload.surface.bytes()).sum();
		if total > UPLOAD_BUDGET {
			let mut order: Vec<_> = self
				.pictures
				.iter()
				.filter(|(_, upload)| upload.last_used < self.frame)
				.map(|(key, upload)| (upload.last_used, *key))
				.collect();
			order.sort_unstable();
			for (_, key) in order {
				if total <= UPLOAD_BUDGET {
					break;
				}
				if let Some(upload) = self.pictures.remove(&key) {
					total -= upload.surface.bytes();
				}
			}
		}
		self.frame += 1;
	}
}

fn write(context: &GpuContext, surface: &GpuSurface, bytes: &[u8]) {
	context.queue.write_texture(
		surface.texture.as_image_copy(),
		bytes,
		wgpu::TexelCopyBufferLayout {
			offset: 0,
			bytes_per_row: Some((bytes.len() / surface.height as usize) as u32),
			rows_per_image: None,
		},
		extent(surface.width, surface.height),
	);
}

/// Textures finished frames are handed out on.
#[derive(Default)]
pub(super) struct Outputs(Vec<Arc<wgpu::Texture>>);

impl Outputs {
	/// A texture nobody looks at any more, or a new one.
	pub fn next(&mut self, device: &wgpu::Device, width: u32, height: u32) -> Arc<wgpu::Texture> {
		self.0
			.retain(|texture| texture.width() == width && texture.height() == height);
		if let Some(texture) = self.0.iter().find(|texture| Arc::strong_count(texture) == 1) {
			return Arc::clone(texture);
		}
		let texture = Arc::new(device.create_texture(&wgpu::TextureDescriptor {
			label: Some("Nade frame"),
			size: extent(width, height),
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format: PICTURE_FORMAT,
			usage: wgpu::TextureUsages::RENDER_ATTACHMENT
				| wgpu::TextureUsages::TEXTURE_BINDING
				| wgpu::TextureUsages::COPY_SRC,
			view_formats: &[],
		}));
		self.0.push(Arc::clone(&texture));
		texture
	}
}
