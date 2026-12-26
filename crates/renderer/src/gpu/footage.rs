//! Decoded footage on its way to the GPU.

use half::slice::HalfFloatSliceExt;
use nade_color::DisplayTransform;
use nade_media::{Layout, Picture, YuvPicture};
use std::sync::Arc;

use super::pipelines::Blend;
use super::textures::{PICTURE_FORMAT, SURFACE_FORMAT};
use super::{GpuBackend, Inputs};

/// Row of `Params` in `footage.wgsl` the footage's own numbers start at,
/// after those of the input view.
const FOOTAGE_ROW: usize = 18;

impl GpuBackend {
	/// Puts a picture on a texture that stays while the picture is around.
	pub(super) fn load_picture(&mut self, picture: &Arc<Picture>) -> wgpu::TextureView {
		let (format, bytes): (_, &[u8]) = match &**picture {
			Picture::Srgb8(image) => (PICTURE_FORMAT, image.as_raw()),
			Picture::Linear(image) => (
				SURFACE_FORMAT,
				bytemuck::cast_slice(image.pixels().as_flattened().reinterpret_cast()),
			),
			Picture::Yuv(frame) => return self.convert_yuv(picture, frame),
		};
		self.uploads.copy(&self.context, &mut self.pool, picture, format, bytes)
	}

	/// Copies the planes of a video frame and turns them into light, through
	/// its input color.
	fn convert_yuv(&mut self, picture: &Arc<Picture>, frame: &YuvPicture) -> wgpu::TextureView {
		let format = match frame.format().sample_bytes() {
			1 => wgpu::TextureFormat::R8Unorm,
			_ => wgpu::TextureFormat::Rg8Unorm,
		};
		let planes = self.uploads.once(
			&self.context,
			&mut self.pool,
			format,
			[frame.width(), frame.packed_rows()],
			frame.bytes(),
		);

		let view = frame.view().map(|view| DisplayTransform::new(&view));
		let (mut params, tables) = match &view {
			Some(view) => self.tables.of(&self.context.device, view),
			None => (Vec::new(), None),
		};
		params.resize(FOOTAGE_ROW, [0.0; 4]);
		let (curve, to_rec709) = frame.space().rec709_program();
		params.extend(to_rec709.map(|[r, g, b]| [r, g, b, 0.0]));
		params.extend(frame.sample_to_rgb());
		let [chroma_width, chroma_height] = frame.chroma_size();
		params.push([frame.width(), frame.height(), chroma_width, chroma_height].map(|side| side as f32));
		let [step_x, step_y] = frame.format().chroma.step();
		let flag = |set| if set { 1.0 } else { 0.0 };
		params.push([step_x as f32, step_y as f32, flag(curve), flag(view.is_some())]);
		params.push([flag(frame.layout() == Layout::P010), 0.0, 0.0, 0.0]);

		let surface = self.acquire(frame.width(), frame.height());
		let inputs = Inputs {
			source: Some(&planes),
			tables: tables.as_ref(),
			..Inputs::default()
		};
		self.draw("fs_footage", Blend::Replace, &surface.view, None, inputs, &params);
		self.uploads.keep_drawn(picture, surface)
	}
}
