//! View transforms (see [`nade_color`]) as parameters and tables of
//! `display.wgsl`.

use nade_color::{AgxLook, DisplayProgram, DisplayTransform};
use std::collections::HashMap;
use wgpu::util::DeviceExt;

/// Tables on the GPU, by the address and size of their entries and the look
/// (tables stay in memory for as long as the program runs).
#[derive(Default)]
pub(super) struct DisplayTables(HashMap<(usize, bool), wgpu::Buffer>);

impl DisplayTables {
	/// Parameters of `view`, and the tables it reads.
	pub fn of(&mut self, device: &wgpu::Device, view: &DisplayTransform) -> (Vec<[f32; 4]>, Option<wgpu::Buffer>) {
		let gain = view.gain();
		match view.program() {
			DisplayProgram::Standard => (vec![[0.0, gain, 0.0, 1.0]], None),
			DisplayProgram::Baked { table, stops } => {
				let params = vec![[1.0, gain, stops[0], stops[1]], [table.size as f32, 0.0, 0.0, 0.0]];
				let key = (table.entries.as_ptr() as usize, false);
				(params, Some(self.buffer(device, key, &[table.entries], &[])))
			}
			DisplayProgram::Agx(agx) => {
				let (look, numbers, curve): (f32, [f32; 4], &[f32]) = match agx.look {
					AgxLook::None => (0.0, [0.0; 4], &[]),
					AgxLook::Curve { values, range } => (1.0, [range[0], range[1], values.len() as f32, 0.0], values),
					AgxLook::Greyscale { weights: [r, g, b] } => (2.0, [r, g, b, 0.0], &[]),
					AgxLook::Grade {
						pivot,
						contrast,
						saturation,
					} => (3.0, [pivot, contrast, saturation, 0.0], &[]),
				};
				let mut params = vec![
					[2.0, gain, agx.stops[0], agx.stops[1]],
					[agx.base.size as f32, agx.luminance.size as f32, look, 0.0],
					numbers,
				];
				let matrices = [
					agx.rec709_to_egamut,
					agx.egamut_to_rec2020,
					agx.inset,
					agx.inset_inverse,
					agx.rec2020_to_egamut,
				];
				params.extend(matrices.as_flattened().iter().map(|[r, g, b]| [*r, *g, *b, 0.0]));
				let key = (agx.base.entries.as_ptr() as usize, !curve.is_empty());
				let tables = [agx.base.entries, agx.luminance.entries];
				(params, Some(self.buffer(device, key, &tables, curve)))
			}
		}
	}

	fn buffer(
		&mut self,
		device: &wgpu::Device,
		key: (usize, bool),
		tables: &[&[[f32; 3]]],
		curve: &[f32],
	) -> wgpu::Buffer {
		let build = || {
			let entries: Vec<[f32; 4]> = tables
				.iter()
				.flat_map(|table| table.iter().map(|[r, g, b]| [*r, *g, *b, 0.0]))
				.chain(curve.iter().map(|value| [*value, 0.0, 0.0, 0.0]))
				.collect();
			device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
				label: Some("Nade display tables"),
				contents: bytemuck::cast_slice(&entries),
				usage: wgpu::BufferUsages::STORAGE,
			})
		};
		self.0.entry(key).or_insert_with(build).clone()
	}
}
