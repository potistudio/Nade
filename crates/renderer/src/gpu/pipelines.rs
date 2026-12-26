//! Shaders and what they are bound to. Pipelines are built when a pass is
//! first needed.

use std::collections::HashMap;
use wgpu::util::DeviceExt;

use super::Inputs;
use super::textures::SURFACE_FORMAT;

/// Rows of `Params` in `common.wgsl`.
const PARAM_ROWS: usize = 26;

/// What a pass does with the pixels already on its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Blend {
	/// Overwrites them.
	Replace,
	/// Source over, by the blend unit.
	Over,
	/// Mixes with a copy of them in the shader (`MIX` in `composite.wgsl`).
	Mix,
	/// Overwrites an 8-bit frame.
	Display,
}

pub(super) struct Pipelines {
	module: wgpu::ShaderModule,
	layout: wgpu::BindGroupLayout,
	pipeline_layout: wgpu::PipelineLayout,
	built: HashMap<(&'static str, Blend), wgpu::RenderPipeline>,
	blur_layout: wgpu::BindGroupLayout,
	blur: wgpu::ComputePipeline,
	sampler: wgpu::Sampler,
	/// Bound where a pass reads no texture / table.
	empty: wgpu::TextureView,
	no_tables: wgpu::Buffer,
}

impl Pipelines {
	pub fn new(device: &wgpu::Device) -> Self {
		let source = concat!(
			include_str!("shaders/common.wgsl"),
			include_str!("shaders/composite.wgsl"),
			include_str!("shaders/effects.wgsl"),
			include_str!("shaders/display.wgsl"),
			include_str!("shaders/footage.wgsl"),
		);
		let shader = |label, source: &'static str| {
			device.create_shader_module(wgpu::ShaderModuleDescriptor {
				label: Some(label),
				source: wgpu::ShaderSource::Wgsl(source.into()),
			})
		};
		let module = shader("Nade renderer", source);
		let blur_module = shader("Nade blur", include_str!("shaders/blur.wgsl"));

		let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
			binding,
			visibility,
			ty,
			count: None,
		};
		let uniform = wgpu::BindingType::Buffer {
			ty: wgpu::BufferBindingType::Uniform,
			has_dynamic_offset: false,
			min_binding_size: None,
		};
		let storage = wgpu::BindingType::Buffer {
			ty: wgpu::BufferBindingType::Storage { read_only: true },
			has_dynamic_offset: false,
			min_binding_size: None,
		};
		let texture = wgpu::BindingType::Texture {
			sample_type: wgpu::TextureSampleType::Float { filterable: true },
			view_dimension: wgpu::TextureViewDimension::D2,
			multisampled: false,
		};
		let fragment = wgpu::ShaderStages::FRAGMENT;
		let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
			label: Some("Nade pass"),
			entries: &[
				entry(0, fragment, uniform),
				entry(1, fragment, texture),
				entry(2, fragment, texture),
				entry(
					3,
					fragment,
					wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
				),
				entry(4, fragment, storage),
			],
		});
		let compute = wgpu::ShaderStages::COMPUTE;
		let blur_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
			label: Some("Nade blur"),
			entries: &[
				entry(0, compute, uniform),
				entry(1, compute, texture),
				entry(
					2,
					compute,
					wgpu::BindingType::StorageTexture {
						access: wgpu::StorageTextureAccess::WriteOnly,
						format: SURFACE_FORMAT,
						view_dimension: wgpu::TextureViewDimension::D2,
					},
				),
			],
		});
		let pipeline_layout = |layout| {
			device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
				label: None,
				bind_group_layouts: &[layout],
				push_constant_ranges: &[],
			})
		};
		let blur = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
			label: Some("Nade blur"),
			layout: Some(&pipeline_layout(&blur_layout)),
			module: &blur_module,
			entry_point: Some("blur"),
			compilation_options: Default::default(),
			cache: None,
		});
		let empty = device.create_texture(&wgpu::TextureDescriptor {
			label: Some("Nade empty"),
			size: super::extent(1, 1),
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format: SURFACE_FORMAT,
			usage: wgpu::TextureUsages::TEXTURE_BINDING,
			view_formats: &[],
		});
		Self {
			pipeline_layout: pipeline_layout(&layout),
			layout,
			module,
			built: HashMap::new(),
			blur_layout,
			blur,
			sampler: device.create_sampler(&wgpu::SamplerDescriptor {
				label: Some("Nade bilinear"),
				mag_filter: wgpu::FilterMode::Linear,
				min_filter: wgpu::FilterMode::Linear,
				..Default::default()
			}),
			empty: empty.create_view(&wgpu::TextureViewDescriptor::default()),
			no_tables: device.create_buffer(&wgpu::BufferDescriptor {
				label: Some("Nade no tables"),
				size: 16,
				usage: wgpu::BufferUsages::STORAGE,
				mapped_at_creation: false,
			}),
		}
	}

	/// Pipeline of the fragment shader `entry`.
	pub fn render(&mut self, device: &wgpu::Device, entry: &'static str, blend: Blend) -> wgpu::RenderPipeline {
		let Self {
			module,
			pipeline_layout,
			built,
			..
		} = self;
		let build = || {
			let format = match blend {
				Blend::Display => wgpu::TextureFormat::Rgba8Unorm,
				_ => SURFACE_FORMAT,
			};
			let mix: &[(&str, f64)] = &[("MIX", 1.0)];
			device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
				label: Some(entry),
				layout: Some(pipeline_layout),
				vertex: wgpu::VertexState {
					module,
					entry_point: Some("vs_main"),
					buffers: &[],
					compilation_options: Default::default(),
				},
				fragment: Some(wgpu::FragmentState {
					module,
					entry_point: Some(entry),
					targets: &[Some(wgpu::ColorTargetState {
						format,
						blend: (blend == Blend::Over).then_some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
						write_mask: wgpu::ColorWrites::ALL,
					})],
					compilation_options: wgpu::PipelineCompilationOptions {
						constants: if blend == Blend::Mix { mix } else { &[] },
						..Default::default()
					},
				}),
				primitive: Default::default(),
				depth_stencil: None,
				multisample: Default::default(),
				multiview: None,
				cache: None,
			})
		};
		built.entry((entry, blend)).or_insert_with(build).clone()
	}

	pub fn bind(&self, device: &wgpu::Device, inputs: Inputs<'_>, params: &[[f32; 4]]) -> wgpu::BindGroup {
		let mut rows = [[0.0; 4]; PARAM_ROWS];
		rows[..params.len()].copy_from_slice(params);
		let uniform = uniform(device, bytemuck::cast_slice(&rows));
		let texture = |view: Option<&wgpu::TextureView>| view.unwrap_or(&self.empty).clone();
		device.create_bind_group(&wgpu::BindGroupDescriptor {
			label: None,
			layout: &self.layout,
			entries: &[
				bound(0, uniform.as_entire_binding()),
				bound(1, wgpu::BindingResource::TextureView(&texture(inputs.source))),
				bound(2, wgpu::BindingResource::TextureView(&texture(inputs.second))),
				bound(3, wgpu::BindingResource::Sampler(&self.sampler)),
				bound(4, inputs.tables.unwrap_or(&self.no_tables).as_entire_binding()),
			],
		})
	}

	/// The box blur and its bindings; `vertical` blurs the columns.
	pub fn blur(
		&self,
		device: &wgpu::Device,
		source: &wgpu::TextureView,
		target: &wgpu::TextureView,
		vertical: bool,
		radius: usize,
	) -> (wgpu::ComputePipeline, wgpu::BindGroup) {
		let params = [f32::from(u8::from(vertical)), radius as f32, 0.0, 0.0];
		let uniform = uniform(device, bytemuck::cast_slice(&params));
		let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
			label: None,
			layout: &self.blur_layout,
			entries: &[
				bound(0, uniform.as_entire_binding()),
				bound(1, wgpu::BindingResource::TextureView(source)),
				bound(2, wgpu::BindingResource::TextureView(target)),
			],
		});
		(self.blur.clone(), group)
	}
}

fn uniform(device: &wgpu::Device, contents: &[u8]) -> wgpu::Buffer {
	device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
		label: None,
		contents,
		usage: wgpu::BufferUsages::UNIFORM,
	})
}

fn bound(binding: u32, resource: wgpu::BindingResource<'_>) -> wgpu::BindGroupEntry<'_> {
	wgpu::BindGroupEntry { binding, resource }
}
