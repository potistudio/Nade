//! # Media
//!
//! Probing and decoding of footage for the renderer.
//!
//! Stills are decoded with the `image` crate; OpenEXR (through the `exr`
//! crate) keeps its scene-linear light, values past 1 included. Moving
//! pictures and sound go through the FFmpeg command line tools (`ffprobe` /
//! `ffmpeg`), which are looked up on `PATH` and in the usual install
//! locations. Footage enters the cache already read as its asset's input
//! color says, and is read again once its file changes on disk (see
//! [`refresh`]).

mod cache;
mod decode;
mod exr;
mod frames;
mod hardware;
mod interpret;
mod picture;
mod probe;
mod revision;
mod sequence;
mod tools;
mod video;
mod yuv;

pub use cache::{MediaCache, mip_level};
pub use decode::{decode_still, decodes_as_float};
pub use exr::passes as exr_passes;
pub use picture::{LinearImage, Picture};
pub use probe::{is_still_image, probe};
pub use revision::{refresh, refresh_all, reload_all, renew};
pub use sequence::{
	FramesOnDisk, ImportSource, ProbedSource, frames_on_disk, group_imports, probe_source, sequence_of_frame,
};
pub use tools::{ffmpeg_path, ffprobe_path};
pub use video::VideoDecoder;
pub use yuv::{Layout, YuvPicture};
