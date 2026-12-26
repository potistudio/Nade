//! Display transforms as data: the steps and tables of a
//! [`DisplayTransform`](crate::DisplayTransform), for the GPU renderer.

use crate::blender::Matrix;
use crate::lut::Lut3d;

/// A 3D table over `0..=1` per axis, sampled with tetrahedral interpolation.
#[derive(Debug, Clone, Copy)]
pub struct Table<'a> {
	/// Entries per axis.
	pub size: usize,
	/// Red varies fastest, then green, then blue.
	pub entries: &'a [[f32; 3]],
}

impl<'a> Table<'a> {
	pub(crate) fn of(table: &'a Lut3d) -> Self {
		let (size, entries) = table.entries();
		Self { size, entries }
	}
}

/// How scene-linear Rec.709 light becomes sRGB display code values.
#[derive(Debug, Clone)]
pub enum DisplayProgram<'a> {
	/// The sRGB curve, clipped.
	Standard,
	/// One table over log2 light spanning `stops`.
	Baked { table: Table<'a>, stops: [f32; 2] },
	/// Blender's AgX in full.
	Agx(Box<AgxProgram<'a>>),
}

/// The numbers of Blender's AgX, in the order they apply (matrices are row
/// major; see the `blender` module for the chain).
#[derive(Debug, Clone)]
pub struct AgxProgram<'a> {
	/// Forms the picture: Rec.1886 code values over log2 E-Gamut light.
	pub base: Table<'a>,
	/// Luminance compensation the looks are graded through.
	pub luminance: Table<'a>,
	/// Range of the log2 encodings.
	pub stops: [f32; 2],
	pub rec709_to_egamut: Matrix,
	pub egamut_to_rec2020: Matrix,
	pub inset: Matrix,
	pub inset_inverse: Matrix,
	pub rec2020_to_egamut: Matrix,
	pub look: AgxLook,
}

/// An AgX look, on AgX Log values.
#[derive(Debug, Clone, Copy)]
pub enum AgxLook {
	None,
	/// One curve for every channel, evenly spaced over `range`.
	Curve {
		values: &'static [f32],
		range: [f32; 2],
	},
	/// Luminance with `weights`, taken on linear light.
	Greyscale {
		weights: [f32; 3],
	},
	/// Contrast around `pivot`, then saturation.
	Grade {
		pivot: f32,
		contrast: f32,
		saturation: f32,
	},
}
