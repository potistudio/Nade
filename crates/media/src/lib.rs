//! # Media
//!
//! Probing and decoding of footage for the renderer.
//!
//! Stills are decoded with the `image` crate (OpenEXR is converted from
//! scene-linear light to sRGB). Moving pictures and sound go
//! through the FFmpeg command line tools (`ffprobe` / `ffmpeg`), which are
//! looked up on `PATH` and in the usual install locations.

mod cache;
mod decode;
mod exr;
mod frames;
mod probe;
mod sequence;
mod tools;
mod video;

pub use cache::{MediaCache, mip_level};
pub use decode::decode_still;
pub use exr::{view_layer_name, view_layers as exr_view_layers};
pub use probe::{is_still_image, probe};
pub use sequence::{ImportSource, ProbedSource, group_imports, probe_source};
pub use tools::{ffmpeg_path, ffprobe_path};
pub use video::VideoDecoder;

/// Decoded picture (premultiplied RGBA for stills, opaque RGBA for video).
pub type Picture = image::RgbaImage;
