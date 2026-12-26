//! The layer effects as passes of `effects.wgsl` and `blur.wgsl`. What does
//! not change from pixel to pixel is worked out here, as the versions in
//! [`nade_effects`] do.

use nade_core::color::srgb_color_to_linear;
use nade_effect_model::{EffectKind, EvaluatedEffect};
use nade_effects::{EffectContext, box_sizes, sigma_for};
use std::f32::consts::TAU;

use super::pipelines::Blend;
use super::{GpuBackend, GpuSurface, Inputs};
use crate::backend::Backend;

/// Pixels one invocation / one workgroup of the blur covers along the axis.
const BLUR_RUN: u32 = 64;
const BLUR_GROUP: u32 = 8;

impl GpuBackend {
	/// New surface of `size` drawn from `source` (and `second`).
	fn pass(
		&mut self,
		entry: &'static str,
		[width, height]: [u32; 2],
		source: &GpuSurface,
		second: Option<&GpuSurface>,
		params: &[[f32; 4]],
	) -> GpuSurface {
		let target = self.acquire(width, height);
		let inputs = Inputs {
			source: Some(&source.view),
			second: second.map(|surface| &surface.view),
			..Inputs::default()
		};
		self.draw(entry, Blend::Replace, &target.view, None, inputs, params);
		target
	}

	/// Replaces the surface with `entry` run over it.
	fn filter(&mut self, entry: &'static str, surface: &mut GpuSurface, params: &[[f32; 4]]) {
		let size = [surface.width, surface.height];
		let result = self.pass(entry, size, surface, None, params);
		self.replace(surface, result);
	}

	fn replace(&mut self, surface: &mut GpuSurface, with: GpuSurface) {
		let old = std::mem::replace(surface, with);
		self.pool.recycle(old);
	}

	/// Three box blurs per axis, like [`nade_effects`]' Gaussian.
	fn gaussian(&mut self, surface: &mut GpuSurface, sigma: [f32; 2]) {
		for (vertical, sigma) in [(false, sigma[0]), (true, sigma[1])] {
			if sigma <= 0.2 {
				continue;
			}
			for radius in box_sizes(sigma).map(|size| (size - 1) / 2) {
				if radius > 0 {
					self.box_blur(surface, vertical, radius);
				}
			}
		}
	}

	fn box_blur(&mut self, surface: &mut GpuSurface, vertical: bool, radius: usize) {
		let (width, height) = (surface.width, surface.height);
		let target = self.acquire(width, height);
		let (pipeline, group) =
			self.pipelines
				.blur(&self.context.device, &surface.view, &target.view, vertical, radius);
		let (length, lines) = if vertical { (height, width) } else { (width, height) };
		let mut pass = self.encoder().begin_compute_pass(&Default::default());
		pass.set_pipeline(&pipeline);
		pass.set_bind_group(0, &group, &[]);
		pass.dispatch_workgroups(length.div_ceil(BLUR_RUN * BLUR_GROUP), lines.div_ceil(BLUR_GROUP), 1);
		drop(pass);
		self.replace(surface, target);
	}

	pub(super) fn apply_effect(&mut self, surface: &mut GpuSurface, effect: &EvaluatedEffect, ctx: &EffectContext) {
		let size = [surface.width, surface.height];
		let [width, height] = size.map(|side| side as f32);
		let v = |slot: usize| effect.value(slot);
		let index = |slot: usize| v(slot).round().max(0.0);
		let flag = |on: bool| if on { 1.0 } else { 0.0 };
		let point = |slot: usize| ctx.point([v(slot), v(slot + 1)]);
		// 色のパラメーターは sRGB で選ばれるので、合成と同じリニアに直す
		let rgb = |slot: usize| {
			let [r, g, b] = srgb_color_to_linear([v(slot), v(slot + 1), v(slot + 2)]);
			[r, g, b, 0.0]
		};
		// 角度の向き（0° = 上、時計回り）
		let heading = |degrees: f32| {
			let (sin, cos) = degrees.to_radians().sin_cos();
			[sin, -cos]
		};
		let inverse_gamma = |gamma: f32| 1.0 / gamma.max(0.01);
		let [cx, cy] = ctx.point([0.0, 0.0]);

		match effect.kind {
			EffectKind::GaussianBlur => {
				let sigma = sigma_for(v(0) * ctx.scale);
				let sigma = match index(1) as usize {
					1 => [sigma, 0.0],
					2 => [0.0, sigma],
					_ => [sigma, sigma],
				};
				self.gaussian(surface, sigma);
			}
			EffectKind::DirectionalBlur => {
				let length = v(1) * ctx.scale;
				if length < 0.5 {
					return;
				}
				let samples = (length.ceil() as usize + 1).clamp(2, 96) as f32;
				let [dx, dy] = heading(v(0)).map(|side| side * length / (samples - 1.0));
				self.filter("fs_directional_blur", surface, &[[dx, dy, samples, 0.0]]);
			}
			EffectKind::RadialBlur => {
				let amount = v(0);
				if amount <= 0.0 {
					return;
				}
				let [x, y] = point(1);
				let zoom = index(3) == 1.0;
				let reach = if zoom {
					amount / 100.0 * 0.5
				} else {
					amount.to_radians()
				};
				self.filter(
					"fs_radial_blur",
					surface,
					&[[x, y, reach, flag(zoom)], [32.0, 0.0, 0.0, 0.0]],
				);
			}
			EffectKind::Sharpen => {
				let strength = v(0) / 25.0;
				if strength > 0.0 {
					self.filter("fs_sharpen", surface, &[[strength, 0.0, 0.0, 0.0]]);
				}
			}
			EffectKind::BrightnessContrast => {
				let contrast = v(1);
				let factor = if contrast >= 0.0 {
					1.0 / (1.0 - contrast / 100.0 * 0.99)
				} else {
					1.0 + contrast / 100.0
				};
				self.filter("fs_brightness_contrast", surface, &[[v(0) / 255.0, factor, 0.0, 0.0]]);
			}
			EffectKind::HueSaturation => {
				let params = [v(0) / 360.0, 1.0 + v(1) / 100.0, v(2) / 100.0, 0.0];
				self.filter("fs_hue_saturation", surface, &[params]);
			}
			EffectKind::Levels => {
				let [in_black, in_white, out_black, out_white] = [v(0), v(1), v(3), v(4)].map(|value| value / 255.0);
				let span = (in_white - in_black).max(1e-4);
				self.filter(
					"fs_levels",
					surface,
					&[
						[in_black, span, inverse_gamma(v(2)), out_black],
						[out_white, 0.0, 0.0, 0.0],
					],
				);
			}
			EffectKind::Exposure => {
				let params = [v(0).exp2(), v(1), inverse_gamma(v(2)), 0.0];
				self.filter("fs_exposure", surface, &[params]);
			}
			EffectKind::Tint => self.filter("fs_tint", surface, &[[v(6), 0.0, 0.0, 0.0], rgb(0), rgb(3)]),
			EffectKind::BlackAndWhite => {
				let weights = [[v(0), v(1), v(2), v(3)], [v(4), v(5), 0.0, 0.0]];
				self.filter("fs_black_and_white", surface, &weights);
			}
			EffectKind::Invert => self.filter("fs_invert", surface, &[[v(0), 0.0, 0.0, 0.0]]),
			EffectKind::Posterize => {
				let steps = v(0).round().max(2.0) - 1.0;
				self.filter("fs_posterize", surface, &[[steps, 0.0, 0.0, 0.0]]);
			}
			EffectKind::Threshold => self.filter("fs_threshold", surface, &[[v(0) / 255.0, 0.0, 0.0, 0.0]]),
			EffectKind::Vignette => {
				let (midpoint, feather) = (v(1), v(2));
				let params = [v(0), midpoint - feather / 2.0, midpoint + feather / 2.0, 0.0];
				self.filter("fs_vignette", surface, &[params]);
			}
			EffectKind::WaveWarp => {
				let height = v(1) * ctx.scale;
				if height.abs() < 0.01 {
					return;
				}
				let [dx, dy] = heading(v(3));
				// 時間とともに大きくなる位相は 1 周の中に収める（精度のため）
				let phase = (v(5).to_radians() - TAU * v(4) * ctx.time).rem_euclid(TAU);
				let shape = [index(0), height, (v(2) * ctx.scale).max(1.0), phase];
				self.filter("fs_wave_warp", surface, &[shape, [dx, dy, cx, cy]]);
			}
			EffectKind::Twirl => {
				let radius = v(1) * width.min(height);
				if radius <= 0.0 || v(0) == 0.0 {
					return;
				}
				let [x, y] = point(2);
				self.filter("fs_twirl", surface, &[[x, y, v(0).to_radians(), radius]]);
			}
			EffectKind::Bulge => {
				let radius = v(0) * ctx.scale;
				if radius <= 0.0 || v(1) == 0.0 {
					return;
				}
				let [x, y] = point(2);
				self.filter("fs_bulge", surface, &[[x, y, v(1), radius]]);
			}
			EffectKind::Offset => {
				let [x, y] = [v(0) * ctx.scale, v(1) * ctx.scale];
				if x.abs() < 1e-3 && y.abs() < 1e-3 {
					return;
				}
				self.filter(
					"fs_offset",
					surface,
					&[[x.rem_euclid(width), y.rem_euclid(height), v(2), 0.0]],
				);
			}
			EffectKind::Mirror => {
				let [x, y] = point(0);
				let (ny, nx) = v(2).to_radians().sin_cos();
				self.filter("fs_mirror", surface, &[[x, y, nx, ny]]);
			}
			EffectKind::Fill => self.filter("fs_fill", surface, &[[v(3), 0.0, 0.0, 0.0], rgb(0)]),
			EffectKind::GradientRamp => {
				let ([sx, sy], [ex, ey]) = (point(0), point(5));
				let params = [
					[sx, sy, ex - sx, ey - sy],
					rgb(2),
					rgb(7),
					[flag(index(10) == 1.0), v(11), 0.0, 0.0],
				];
				self.filter("fs_gradient_ramp", surface, &params);
			}
			EffectKind::Noise => {
				if v(0) <= 0.0 {
					return;
				}
				let animated = v(2) >= 0.5;
				let frame = if animated {
					(ctx.time * 1000.0).round() as i64 as u32
				} else {
					0
				};
				let seed = frame.wrapping_mul(0x9e37_79b9);
				let params = [v(0), flag(v(1) >= 0.5), (seed >> 16) as f32, (seed & 0xffff) as f32];
				self.filter("fs_noise", surface, &[params]);
			}
			EffectKind::DropShadow => {
				let distance = v(5) * ctx.scale;
				let [x, y] = heading(v(4)).map(|side| side * distance);
				let mut shade = self.pass("fs_shadow", size, surface, None, &[[x, y, v(3), 0.0], rgb(0)]);
				self.gaussian(&mut shade, [sigma_for(v(6) * ctx.scale); 2]);
				if v(7) >= 0.5 {
					self.replace(surface, shade);
					return;
				}
				let result = self.pass("fs_over", size, surface, Some(&shade), &[]);
				self.pool.recycle(shade);
				self.replace(surface, result);
			}
			EffectKind::Glow => {
				let intensity = v(2);
				if intensity <= 0.0 {
					return;
				}
				let mut light = self.pass("fs_highlights", size, surface, None, &[[v(0), 0.0, 0.0, 0.0]]);
				self.gaussian(&mut light, [sigma_for(v(1) * ctx.scale); 2]);
				let result = self.pass("fs_glow", size, surface, Some(&light), &[[intensity, 0.0, 0.0, 0.0]]);
				self.pool.recycle(light);
				self.replace(surface, result);
			}
			EffectKind::Mosaic => {
				let columns = (v(0).round() as u32).clamp(1, size[0]);
				let rows = (v(1).round() as u32).clamp(1, size[1]);
				let sharp = v(2) >= 0.5;
				let params = [
					[columns as f32, rows as f32, width, height],
					[flag(sharp), 0.0, 0.0, 0.0],
				];
				if sharp {
					self.filter("fs_mosaic", surface, &params);
					return;
				}
				// 列、行の順に平均し、1 画素 1 ブロックの絵を引き伸ばす
				let count = |count: u32| [[count as f32, 0.0, 0.0, 0.0]];
				let strips = self.pass("fs_mean_columns", [columns, size[1]], surface, None, &count(columns));
				let blocks = self.pass("fs_mean_rows", [columns, rows], &strips, None, &count(rows));
				let result = self.pass("fs_mosaic", size, &blocks, None, &params);
				self.pool.recycle(strips);
				self.pool.recycle(blocks);
				self.replace(surface, result);
			}
			EffectKind::FindEdges => {
				let params = [flag(v(0) >= 0.5), v(1), 0.0, 0.0];
				self.filter("fs_find_edges", surface, &[params]);
			}
			EffectKind::Emboss => {
				let relief = (v(1) * ctx.scale).max(0.5);
				let (sin, cos) = v(0).to_radians().sin_cos();
				self.filter("fs_emboss", surface, &[[cos * relief, -sin * relief, v(2), v(3)]]);
			}
			EffectKind::LinearWipe => {
				let completion = v(0);
				if completion <= 0.0 {
					return;
				}
				let [dx, dy] = heading(v(1));
				let extent = (width / 2.0 * dx).abs() + (height / 2.0 * dy).abs();
				let feather = v(2) * ctx.scale;
				let edge = -extent - feather / 2.0 + completion * (2.0 * extent + feather);
				self.filter(
					"fs_linear_wipe",
					surface,
					&[[cx, cy, dx, dy], [edge, feather, 0.0, 0.0]],
				);
			}
			EffectKind::RadialWipe => {
				let completion = v(0);
				if completion <= 0.0 {
					return;
				}
				if completion >= 1.0 {
					// 閉じきったら何も残さない
					let empty = self.surface(size[0] as usize, size[1] as usize, [0.0; 4]);
					self.replace(surface, empty);
					return;
				}
				let [x, y] = point(2);
				let feather = v(5) * ctx.scale;
				self.filter(
					"fs_radial_wipe",
					surface,
					&[[x, y, completion, v(1)], [index(4), feather, 0.0, 0.0]],
				);
			}
			EffectKind::VenetianBlinds => {
				let completion = v(0);
				if completion <= 0.0 {
					return;
				}
				let stripe = (v(2) * ctx.scale).max(1.0);
				let [sin, minus_cos] = heading(v(1));
				let direction = [cx, cy, -sin, -minus_cos];
				let params = [stripe, completion * stripe, v(3) * ctx.scale, 0.0];
				self.filter("fs_venetian_blinds", surface, &[direction, params]);
			}
		}
	}
}
