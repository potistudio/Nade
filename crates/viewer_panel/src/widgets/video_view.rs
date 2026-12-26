use crate::message::PreviewMessage;
use iced::advanced::graphics::Viewport;
use iced::widget::shader::{Pipeline, Primitive, Program};
use iced::{Color, Rectangle, Vector, mouse};
use nade_core::{FrameData, FrameImage};
use std::fmt::Debug;
use std::sync::Arc;

use wgpu;

use nade_constants::style;

/// Backdrop around the comp frame (pasteboard).
const CANVAS_BG: Color = style::WELL_COLOR;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct ViewUniforms {
	viewport_size: [f32; 2],
	frame_size: [f32; 2],
	offset: [f32; 2],
	zoom: f32,
	_pad: f32,
	background: [f32; 4],
}

// Manual impls: this crate depends on `core`, which shadows `::core` in derives.
unsafe impl bytemuck::Zeroable for ViewUniforms {}
unsafe impl bytemuck::Pod for ViewUniforms {}

#[derive(Debug, Clone)]
pub struct VideoView {
	frame: Option<FrameData>,
	zoom: f32,
	offset: Vector,
}

impl VideoView {
	pub fn new(frame: Option<FrameData>, zoom: f32, offset: [f32; 2]) -> Self {
		Self {
			frame,
			zoom: if zoom <= 0.0 { 1.0 } else { zoom },
			offset: Vector::new(offset[0], offset[1]),
		}
	}
}

impl Program<PreviewMessage> for VideoView {
	type State = ();
	type Primitive = VideoPrimitive;

	// 入力はすべて ViewerOverlay が扱う。ここでは描画のみ。
	fn mouse_interaction(
		&self,
		_state: &Self::State,
		_bounds: Rectangle,
		_cursor: mouse::Cursor,
	) -> mouse::Interaction {
		mouse::Interaction::None
	}

	fn draw(&self, _state: &Self::State, _cursor: mouse::Cursor, bounds: Rectangle) -> Self::Primitive {
		let (frame_w, frame_h) = self
			.frame
			.as_ref()
			.map(|f| (f.width as f32, f.height as f32))
			.unwrap_or((1.0, 1.0));

		VideoPrimitive {
			frame: self.frame.clone(),
			uniforms: ViewUniforms {
				viewport_size: [bounds.width, bounds.height],
				frame_size: [frame_w, frame_h],
				offset: [self.offset.x, self.offset.y],
				zoom: self.zoom,
				_pad: 0.0,
				background: [CANVAS_BG.r, CANVAS_BG.g, CANVAS_BG.b, 1.0],
			},
		}
	}
}

#[derive(Debug)]
pub struct VideoPrimitive {
	frame: Option<FrameData>,
	uniforms: ViewUniforms,
}

#[derive(Debug)]
pub struct VideoPipeline {
	/// What the bind group shows: the frame's own texture, or `upload`. Held
	/// so the renderer does not draw into it meanwhile.
	shown: Option<Arc<wgpu::Texture>>,
	/// Texture frames from memory are copied to.
	upload: Option<Arc<wgpu::Texture>>,
	uniform_buffer: wgpu::Buffer,
	bind_group: Option<wgpu::BindGroup>,
	pipeline: wgpu::RenderPipeline,
	layout: wgpu::BindGroupLayout,
	sampler: wgpu::Sampler,
	last_ptr: usize,
}

impl Pipeline for VideoPipeline {
	fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
		// プレビューは同じデバイスで描き、読み戻さずにここで映す
		nade_gpu::share(device, queue);

		let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
			label: Some("Video Bind Group Layout"),
			entries: &[
				wgpu::BindGroupLayoutEntry {
					binding: 0,
					visibility: wgpu::ShaderStages::FRAGMENT,
					ty: wgpu::BindingType::Texture {
						sample_type: wgpu::TextureSampleType::Float { filterable: true },
						view_dimension: wgpu::TextureViewDimension::D2,
						multisampled: false,
					},
					count: None,
				},
				wgpu::BindGroupLayoutEntry {
					binding: 1,
					visibility: wgpu::ShaderStages::FRAGMENT,
					ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
					count: None,
				},
				wgpu::BindGroupLayoutEntry {
					binding: 2,
					visibility: wgpu::ShaderStages::FRAGMENT,
					ty: wgpu::BindingType::Buffer {
						ty: wgpu::BufferBindingType::Uniform,
						has_dynamic_offset: false,
						min_binding_size: None,
					},
					count: None,
				},
			],
		});

		let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
			label: Some("Video Shader"),
			source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(include_str!("../shaders/video_view.wgsl"))),
		});

		let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
			label: Some("Video Pipeline Layout"),
			bind_group_layouts: &[&layout],
			push_constant_ranges: &[],
		});

		let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
			label: Some("Video Render Pipeline"),
			layout: Some(&pipeline_layout),
			vertex: wgpu::VertexState {
				module: &shader,
				entry_point: Some("vs_main"),
				buffers: &[],
				compilation_options: wgpu::PipelineCompilationOptions::default(),
			},
			fragment: Some(wgpu::FragmentState {
				module: &shader,
				entry_point: Some("fs_main"),
				targets: &[Some(wgpu::ColorTargetState {
					format,
					blend: Some(wgpu::BlendState::REPLACE),
					write_mask: wgpu::ColorWrites::ALL,
				})],
				compilation_options: wgpu::PipelineCompilationOptions::default(),
			}),
			primitive: wgpu::PrimitiveState::default(),
			depth_stencil: None,
			multisample: wgpu::MultisampleState::default(),
			multiview: None,
			cache: None,
		});

		let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
			label: Some("Video View Uniforms"),
			size: std::mem::size_of::<ViewUniforms>() as u64,
			usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
			mapped_at_creation: false,
		});

		let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
			mag_filter: wgpu::FilterMode::Linear,
			min_filter: wgpu::FilterMode::Linear,
			address_mode_u: wgpu::AddressMode::ClampToEdge,
			address_mode_v: wgpu::AddressMode::ClampToEdge,
			..Default::default()
		});

		Self {
			shown: None,
			upload: None,
			uniform_buffer,
			bind_group: None,
			pipeline,
			layout,
			sampler,
			last_ptr: 0,
		}
	}
}

impl VideoPipeline {
	/// Texture holding a frame drawn on the CPU, copied when it is a new one.
	fn upload(
		&mut self,
		device: &wgpu::Device,
		queue: &wgpu::Queue,
		[width, height]: [u32; 2],
		pixels: &[u8],
	) -> Arc<wgpu::Texture> {
		let size = wgpu::Extent3d {
			width,
			height,
			depth_or_array_layers: 1,
		};
		let texture = match self.upload.take() {
			Some(texture) if texture.size() == size => texture,
			_ => {
				self.last_ptr = 0;
				Arc::new(device.create_texture(&wgpu::TextureDescriptor {
					label: Some("Video Frame Texture"),
					size,
					mip_level_count: 1,
					sample_count: 1,
					dimension: wgpu::TextureDimension::D2,
					format: wgpu::TextureFormat::Rgba8Unorm,
					usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
					view_formats: &[],
				}))
			}
		};
		let current_ptr = pixels.as_ptr() as usize;
		if current_ptr != self.last_ptr {
			queue.write_texture(
				texture.as_image_copy(),
				pixels,
				wgpu::TexelCopyBufferLayout {
					offset: 0,
					bytes_per_row: Some(4 * width),
					rows_per_image: Some(height),
				},
				size,
			);
			self.last_ptr = current_ptr;
		}
		self.upload = Some(Arc::clone(&texture));
		texture
	}
}

impl Primitive for VideoPrimitive {
	type Pipeline = VideoPipeline;

	fn prepare(
		&self,
		pipeline: &mut Self::Pipeline,
		device: &wgpu::Device,
		queue: &wgpu::Queue,
		bounds: &Rectangle,
		viewport: &Viewport,
	) {
		// iced は render 時に bounds * scale_factor を viewport にする。
		// uniforms も物理ピクセルに揃えないと Retina でサンプリングがずれる。
		let scale = viewport.scale_factor();
		let uniforms = ViewUniforms {
			viewport_size: [bounds.width * scale, bounds.height * scale],
			frame_size: self.uniforms.frame_size,
			offset: [self.uniforms.offset[0] * scale, self.uniforms.offset[1] * scale],
			zoom: self.uniforms.zoom,
			_pad: 0.0,
			background: self.uniforms.background,
		};
		queue.write_buffer(&pipeline.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));

		let Some(frame) = &self.frame else {
			pipeline.bind_group = None;
			pipeline.shown = None;
			return;
		};
		let texture = match &frame.image {
			FrameImage::Texture(texture) => Arc::clone(texture),
			FrameImage::Pixels(pixels) => pipeline.upload(device, queue, [frame.width, frame.height], pixels),
		};
		if pipeline
			.shown
			.as_ref()
			.is_some_and(|shown| Arc::ptr_eq(shown, &texture))
			&& pipeline.bind_group.is_some()
		{
			return;
		}
		let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
		pipeline.bind_group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
			label: Some("Video Bind Group"),
			layout: &pipeline.layout,
			entries: &[
				wgpu::BindGroupEntry {
					binding: 0,
					resource: wgpu::BindingResource::TextureView(&view),
				},
				wgpu::BindGroupEntry {
					binding: 1,
					resource: wgpu::BindingResource::Sampler(&pipeline.sampler),
				},
				wgpu::BindGroupEntry {
					binding: 2,
					resource: pipeline.uniform_buffer.as_entire_binding(),
				},
			],
		}));
		pipeline.shown = Some(texture);
	}

	fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
		let Some(bind_group) = &pipeline.bind_group else {
			return true;
		};

		render_pass.set_pipeline(&pipeline.pipeline);
		render_pass.set_bind_group(0, bind_group, &[]);
		render_pass.draw(0..6, 0..1);
		true
	}
}
