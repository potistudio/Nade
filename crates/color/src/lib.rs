//! # Color
//!
//! Display transforms: the tone mapping that turns a composition's
//! scene-linear light into the sRGB picture on screen and in the exported
//! file (see [`nade_core::color::ColorView`]).
//!
//! AgX and Filmic are Blender's, rebuilt from the lookup tables of an
//! installed Blender (see [`color_management_folder`]); Nade does not carry
//! those tables. ACES and Khronos PBR Neutral are formulas.
//!
//! AgX is computed in full for every pixel; Filmic, ACES and Khronos PBR
//! Neutral are baked once into a 3D table over log2 light, so a frame
//! costs one table lookup per pixel.

mod analytic;
mod blender;
mod locate;
mod lut;
mod program;
mod punchy;

pub use program::{AgxLook, AgxProgram, DisplayProgram, Table};
#[cfg(test)]
mod reference;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use nade_core::color::{ColorView, Look, ViewTransform, encode_srgb_clipped};

pub use locate::{FOLDER_VARIABLE, color_management_folder};

use blender::{Agx, Filmic};
use lut::Lut3d;

/// Entries per axis of a baked transform.
const BAKED_SIZE: usize = 65;
/// Light the baked tables span, in stops (log2): the range AgX encodes.
const BAKED_STOPS: [f32; 2] = [-12.473_93, 12.526_069];

/// A view transform ready to apply to finished frames.
#[derive(Clone)]
pub struct DisplayTransform {
	/// Linear gain of the view's exposure.
	gain: f32,
	kind: Kind,
	/// The view asked for Blender's tables, which are missing: Standard is
	/// shown instead.
	fallback: bool,
}

#[derive(Clone)]
enum Kind {
	Standard,
	/// A table over log2 Rec.709 light (see [`shape`]).
	Baked(Arc<Lut3d>),
	/// AgX in full, through its own tables: its looks bend too sharply
	/// near the primaries to bake well.
	Agx {
		agx: &'static Agx,
		look: Look,
	},
}

impl DisplayTransform {
	/// The transform of `view`. Falls back to Standard (with the view's
	/// exposure) when it needs Blender's tables and they are not found.
	pub fn new(view: &ColorView) -> Self {
		let gain = if view.exposure.is_finite() {
			view.exposure.exp2()
		} else {
			1.0
		};
		let kind = match view.transform {
			ViewTransform::Standard => Some(Kind::Standard),
			ViewTransform::AgX => blender_tables().agx.as_ref().ok().map(|agx| Kind::Agx {
				agx,
				look: view.effective_look(),
			}),
			transform => baked(transform, view.effective_look()).map(Kind::Baked),
		};
		let fallback = kind.is_none();
		Self {
			gain,
			kind: kind.unwrap_or(Kind::Standard),
			fallback,
		}
	}

	/// Leaves the light as it is (Standard, no exposure).
	pub fn is_plain(&self) -> bool {
		matches!(self.kind, Kind::Standard) && self.gain == 1.0
	}

	/// The view needs Blender's tables, which were not found; Standard is
	/// shown instead.
	pub fn falls_back(&self) -> bool {
		self.fallback
	}

	/// Linear gain the light is multiplied with first.
	pub fn gain(&self) -> f32 {
		self.gain
	}

	/// What [`Self::display`] computes after the gain, for running it
	/// somewhere else (the GPU).
	pub fn program(&self) -> DisplayProgram<'_> {
		match &self.kind {
			Kind::Standard => DisplayProgram::Standard,
			Kind::Baked(table) => DisplayProgram::Baked {
				table: Table::of(table),
				stops: BAKED_STOPS,
			},
			Kind::Agx { agx, look } => DisplayProgram::Agx(Box::new(agx.program(*look))),
		}
	}

	/// sRGB display code values (`0..=1`) of scene-linear Rec.709 light.
	#[inline]
	pub fn display(&self, linear: [f32; 3]) -> [f32; 3] {
		let linear = linear.map(|value| value * self.gain);
		match &self.kind {
			Kind::Standard => linear.map(encode_srgb_clipped),
			Kind::Baked(table) => table.sample(shape(linear)),
			Kind::Agx { agx, look } => agx.display(linear, *look),
		}
	}
}

/// Why `transform` cannot be shown, if it cannot (Blender's tables are
/// missing or unreadable).
pub fn unavailable_reason(transform: ViewTransform) -> Option<String> {
	// 表を使わないビューでは Blender を探さない
	let result = match transform {
		ViewTransform::AgX => blender_tables().agx.as_ref().err(),
		ViewTransform::Filmic => blender_tables().filmic.as_ref().err(),
		_ => None,
	};
	result.cloned()
}

/// Baked-table coordinates of scene-linear Rec.709 light: log2 over
/// [`BAKED_STOPS`].
#[inline]
fn shape(linear: [f32; 3]) -> [f32; 3] {
	let [lo, hi] = BAKED_STOPS;
	linear.map(|value| (value.max(f32::MIN_POSITIVE).log2() - lo) / (hi - lo))
}

/// Scene-linear Rec.709 light at baked-table coordinates.
fn unshape(coordinates: [f32; 3]) -> [f32; 3] {
	let [lo, hi] = BAKED_STOPS;
	coordinates.map(|value| (value * (hi - lo) + lo).exp2())
}

type Chain = Box<dyn Fn([f32; 3]) -> [f32; 3] + Sync>;

/// sRGB display code values of `transform` with `look`, computed in full.
/// `None` when Blender's tables are missing.
fn exact(transform: ViewTransform, look: Look) -> Option<Chain> {
	let tables = blender_tables();
	Some(match transform {
		ViewTransform::Standard => Box::new(|linear: [f32; 3]| linear.map(encode_srgb_clipped)),
		ViewTransform::AgX => {
			let agx = tables.agx.as_ref().ok()?;
			Box::new(move |linear| agx.display(linear, look))
		}
		ViewTransform::Filmic => {
			let filmic = tables.filmic.as_ref().ok()?;
			Box::new(move |linear| filmic.display(linear, look))
		}
		ViewTransform::Aces => Box::new(|linear| analytic::aces_fitted(linear).map(encode_srgb_clipped)),
		ViewTransform::PbrNeutral => Box::new(|linear| analytic::pbr_neutral(linear).map(encode_srgb_clipped)),
	})
}

/// The baked table of `transform` with `look`, built on first use.
///
/// The table is built on the rayon pool without holding the lock: a worker
/// that helps the pool meanwhile may ask for a table itself.
fn baked(transform: ViewTransform, look: Look) -> Option<Arc<Lut3d>> {
	type Tables = HashMap<(ViewTransform, Look), Arc<Lut3d>>;
	static BAKED: OnceLock<Mutex<Tables>> = OnceLock::new();
	let tables = || {
		BAKED
			.get_or_init(Default::default)
			.lock()
			.unwrap_or_else(|error| error.into_inner())
	};
	if let Some(table) = tables().get(&(transform, look)) {
		return Some(Arc::clone(table));
	}
	let started = std::time::Instant::now();
	let exact = exact(transform, look)?;
	let table = Lut3d::build(BAKED_SIZE, |coordinates| {
		exact(unshape(coordinates)).map(|value| value.clamp(0.0, 1.0))
	});
	tracing::debug!("color: baked {transform} / {look} in {:.0?}", started.elapsed());
	// 同時に焼いた別のスレッドがあれば、先に入ったほうを使う
	Some(Arc::clone(
		tables().entry((transform, look)).or_insert_with(|| Arc::new(table)),
	))
}

/// Blender's AgX and Filmic tables, read once.
struct BlenderTables {
	agx: Result<Agx, String>,
	filmic: Result<Filmic, String>,
}

fn blender_tables() -> &'static BlenderTables {
	static TABLES: OnceLock<BlenderTables> = OnceLock::new();
	TABLES.get_or_init(|| {
		let Some(folder) = color_management_folder() else {
			let missing =
				format!("Blender’s color management was not found (install Blender 5, or set {FOLDER_VARIABLE})");
			tracing::info!("color: {missing}");
			return BlenderTables {
				agx: Err(missing.clone()),
				filmic: Err(missing),
			};
		};
		tracing::info!("color: reading AgX and Filmic from {}", folder.display());
		let tables = BlenderTables {
			agx: Agx::load(&folder),
			filmic: Filmic::load(&folder),
		};
		for (name, result) in [
			("AgX", tables.agx.as_ref().err()),
			("Filmic", tables.filmic.as_ref().err()),
		] {
			if let Some(error) = result {
				tracing::warn!("color: {name} is unavailable: {error}");
			}
		}
		tables
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::reference::{CASES, INPUTS};

	/// Largest difference between two display colors.
	fn difference(a: [f32; 3], b: [f32; 3]) -> f32 {
		(0..3)
			.map(|channel| (a[channel] - b[channel]).abs())
			.fold(0.0, f32::max)
	}

	/// The full chains and the baked tables match Blender's output (where
	/// Blender is installed). Display values are compared after clipping,
	/// as Nade clips them.
	#[test]
	fn transforms_match_blender() {
		for case in CASES {
			// ACES は近似なので別に確かめる
			if case.transform == ViewTransform::Aces {
				continue;
			}
			let view = ColorView {
				transform: case.transform,
				look: case.look,
				exposure: case.exposure,
			};
			let Some(exact) = exact(case.transform, case.look) else {
				eprintln!(
					"skipping {} / {}: Blender’s tables were not found",
					case.transform, case.look
				);
				continue;
			};
			let display = DisplayTransform::new(&view);
			let gain = case.exposure.exp2();
			// Blender の PBR Neutral は式を 3D の表に焼いたもので、その補間の分だけずれる
			let tolerance = match case.transform {
				ViewTransform::PbrNeutral => 1e-2,
				_ => 2e-3,
			};
			for (input, expected) in INPUTS.iter().zip(&case.outputs) {
				let expected = expected.map(|value| value.clamp(0.0, 1.0));
				let full = exact(input.map(|value| value * gain)).map(|value| value.clamp(0.0, 1.0));
				assert!(
					difference(full, expected) < tolerance,
					"{} / {} {input:?}: {full:?}, Blender {expected:?}",
					case.transform,
					case.look
				);
				let baked = display.display(*input);
				assert!(
					difference(baked, expected) < tolerance + 2e-3,
					"baked {} / {} {input:?}: {baked:?}, Blender {expected:?}",
					case.transform,
					case.look
				);
			}
		}
	}

	/// The ACES fit stays close to Blender's ACES 1.3 over the usual range.
	#[test]
	fn aces_fit_follows_aces() {
		let case = CASES.iter().find(|case| case.transform == ViewTransform::Aces).unwrap();
		let display = DisplayTransform::new(&ColorView {
			transform: ViewTransform::Aces,
			..ColorView::default()
		});
		for (input, expected) in INPUTS.iter().zip(&case.outputs) {
			let expected = expected.map(|value| value.clamp(0.0, 1.0));
			let out = display.display(*input);
			assert!(
				difference(out, expected) < 0.06,
				"{input:?}: {out:?}, Blender {expected:?}"
			);
		}
	}

	/// Time per pixel of each transform (`cargo test --release -p
	/// nade_color -- --ignored --nocapture`).
	#[test]
	#[ignore]
	fn speed() {
		let pixels: Vec<[f32; 3]> = (0..1_000_000)
			.map(|index| {
				let value = index as f32 / 1_000_000.0;
				[value * 4.0, (1.0 - value) * 2.0, (value * 37.0).fract()]
			})
			.collect();
		for (transform, look) in [
			(ViewTransform::AgX, Look::None),
			(ViewTransform::AgX, Look::HighContrast),
			(ViewTransform::Filmic, Look::HighContrast),
			(ViewTransform::PbrNeutral, Look::None),
		] {
			let display = DisplayTransform::new(&ColorView {
				transform,
				look,
				exposure: 0.4,
			});
			let started = std::time::Instant::now();
			let sum: f32 = pixels.iter().map(|pixel| display.display(*pixel)[1]).sum();
			let each = started.elapsed().as_nanos() as f64 / pixels.len() as f64;
			eprintln!("{transform} / {look}: {each:.1} ns per pixel ({sum})");
		}
	}

	#[test]
	fn standard_is_the_srgb_curve_with_exposure() {
		let plain = DisplayTransform::new(&ColorView::default());
		assert!(plain.is_plain());
		assert_eq!(plain.display([0.0, 1.0, 4.0]), [0.0, 1.0, 1.0]);
		let brighter = DisplayTransform::new(&ColorView {
			exposure: 1.0,
			..ColorView::default()
		});
		assert!(!brighter.is_plain());
		assert_eq!(brighter.display([0.5, 0.0, 0.0])[0], 1.0);
	}
}
