//! Frame-accurate video decoding through an `ffmpeg` pipe.
//!
//! A decoder keeps one `ffmpeg` process streaming raw frames from the last
//! seek point: the YUV planes the file holds where possible, RGBA otherwise.
//! Requests for the next few frames (playback) are served by reading ahead on
//! the pipe; anything else (scrubbing, jumping back) restarts the process
//! with a fast input seek.
//!
//! Hardware decoders are quicker once they run but slow to open. Footage
//! that is worth it starts in software, and when it keeps playing a hardware
//! decoder is opened on the side for a frame further on (see [`Handover`]).

use anyhow::{Context, Result};
use nade_core::{Chroma, YuvFormat, YuvMatrix};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, mpsc};

use crate::tools::ffmpeg_path;
use crate::yuv::Layout;
use crate::{Picture, YuvPicture, hardware, yuv};

/// Frames we are willing to decode and drop instead of re-seeking.
const MAX_READ_AHEAD_SECS: f32 = 1.5;
/// Moving on by this many frames counts as playback.
const PLAYBACK_FRAMES: i64 = 10;
/// How many of them a single step may bring. Playback of heavy footage skips
/// frames while it catches up; one jump forward is not playback.
const MAX_PLAYBACK_STEP: i64 = 4;
/// How far ahead of playback a hardware decoder is opened at first.
const HANDOVER_LEAD_SECS: f32 = 1.0;
/// Give up when a decoder needs longer than this to open.
const MAX_HANDOVER_LEAD_SECS: f32 = 4.0;
/// Frames a hardware decoder that opened late may skip to catch up.
const MAX_HANDOVER_SKIP: i64 = 4;

/// What the `ffmpeg` processes of a decoder read and write.
#[derive(Clone)]
struct Clip {
	path: PathBuf,
	fps: f32,
	/// Output size of decoded frames.
	size: (u32, u32),
	/// Planes to ask for, instead of RGBA.
	yuv: Option<YuvFormat>,
}

struct Stream {
	child: Child,
	stdout: BufReader<ChildStdout>,
	/// Index of the frame the next read returns.
	next_index: i64,
	/// That frame, when it has been read already.
	waiting: Option<Vec<u8>>,
	size: (u32, u32),
	planes: Option<(YuvFormat, Layout)>,
	hardware: bool,
}

impl Drop for Stream {
	fn drop(&mut self) {
		let _ = self.child.kill();
		let _ = self.child.wait();
	}
}

impl Clip {
	/// Starts decoding at frame `index`, with a hardware `method` if given.
	fn start(&self, index: i64, method: Option<&str>) -> Result<Stream> {
		// ハードウェアのデコーダーは P010 で出すので、並べ替えずにそのまま受け取る
		let planes = self.yuv.map(|format| match format {
			YuvFormat {
				chroma: Chroma::C420,
				depth: 10,
				..
			} if method.is_some() => (format, Layout::P010),
			_ => (format, Layout::Planar),
		});
		// わずかに手前へシークし、目的のフレームが確実に先頭に来るようにする
		let seek = ((index as f64 - 0.25) / f64::from(self.fps)).max(0.0);
		let mut child = Command::new(ffmpeg_path())
			.args(["-v", "error", "-nostdin"])
			.args(method.iter().flat_map(|method| ["-hwaccel", method]))
			.arg("-ss")
			.arg(format!("{seek:.6}"))
			.arg("-i")
			.arg(&self.path)
			.args(["-an", "-sn", "-vf"])
			.arg(scale_filter(self.size, planes))
			.arg("-r")
			.arg(format!("{}", self.fps))
			.args(["-f", "rawvideo", "-"])
			.stdin(Stdio::null())
			.stdout(Stdio::piped())
			.stderr(Stdio::null())
			.spawn()
			.with_context(|| format!("starting {} for {}", ffmpeg_path().display(), self.path.display()))?;
		let stdout = child.stdout.take().context("ffmpeg stdout")?;
		Ok(Stream {
			child,
			stdout: BufReader::with_capacity(frame_bytes(self.size, self.yuv), stdout),
			next_index: index,
			waiting: None,
			size: self.size,
			planes,
			hardware: method.is_some(),
		})
	}
}

impl Stream {
	/// Reads the next frame into `buffer`. `false` when there is none.
	fn read_next(&mut self, buffer: &mut Vec<u8>) -> bool {
		if let Some(waiting) = self.waiting.take() {
			*buffer = waiting;
		} else {
			let frame = frame_bytes(self.size, self.planes.map(|(format, _)| format));
			if self.stdout.read_exact(&mut buffer[..frame]).is_err() {
				return false;
			}
		}
		self.next_index += 1;
		true
	}

	fn buffer(&self) -> Vec<u8> {
		let (width, height) = self.size;
		match self.planes {
			Some((format, _)) => yuv::frame_buffer(width, height, format),
			None => vec![0u8; width as usize * height as usize * 4],
		}
	}

	/// Frame `index`, dropping those before it. `None` past the end.
	fn read_until(&mut self, index: i64) -> Option<Picture> {
		let (width, height) = self.size;
		let mut buffer = self.buffer();
		while self.next_index <= index {
			if !self.read_next(&mut buffer) {
				return None;
			}
		}
		match self.planes {
			Some((format, layout)) => Some(Picture::Yuv(YuvPicture::new(width, height, format, layout, buffer))),
			None => image::RgbaImage::from_raw(width, height, buffer).map(Picture::Srgb8),
		}
	}
}

/// Moves playback from a software to a hardware decoder without a pause.
///
/// The hardware decoder is opened for a frame playback has yet to reach and
/// waits there with that frame. If it is late, one further ahead is opened.
struct Handover {
	/// Frames played since the last seek.
	played: i64,
	/// Seconds ahead of playback the next decoder is opened.
	lead: f32,
	opening: Option<Opening>,
}

struct Opening {
	start: i64,
	/// The decoder, once its first frame is there; `None` when it failed.
	opened: mpsc::Receiver<Option<Stream>>,
	ready: Option<Stream>,
}

impl Handover {
	fn new() -> Self {
		Self {
			played: 0,
			lead: HANDOVER_LEAD_SECS,
			opening: None,
		}
	}

	/// Call when playback moves on by `step` frames to frame `index`. Returns the hardware
	/// decoder to go on with, when it is time.
	fn advance(&mut self, clip: &Clip, step: i64, index: i64, frame_count: Option<i64>) -> Option<Stream> {
		self.played += step.min(MAX_PLAYBACK_STEP);
		if let Some(opening) = &mut self.opening {
			if opening.ready.is_none() {
				match opening.opened.try_recv() {
					Ok(Some(stream)) => opening.ready = Some(stream),
					Err(mpsc::TryRecvError::Empty) => {}
					Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
						// 別の方式が残っていれば、次はそれで開く。何度も失敗するなら諦める
						self.opening = None;
						self.played = 0;
						self.lead *= 2.0;
						return None;
					}
				}
			}
			if index < opening.start {
				return None;
			}
			if index - opening.start <= MAX_HANDOVER_SKIP {
				return opening.ready.take().inspect(|_| self.opening = None);
			}
			self.opening = None;
			self.lead *= 2.0;
		}
		if self.played < PLAYBACK_FRAMES || self.lead > MAX_HANDOVER_LEAD_SECS {
			return None;
		}
		let start = index + (self.lead * clip.fps).ceil() as i64;
		// 残りが短ければ切り替えるまでもない
		if frame_count.is_some_and(|count| start + clip.fps as i64 > count) {
			return None;
		}
		self.opening = hardware::method().and_then(|method| Opening::begin(clip.clone(), start, method));
		None
	}
}

impl Opening {
	fn begin(clip: Clip, start: i64, method: &'static str) -> Option<Self> {
		let (sender, opened) = mpsc::channel();
		std::thread::Builder::new()
			.name("nade-decoder".into())
			.spawn(move || {
				let stream = clip.start(start, Some(method)).ok().and_then(|mut stream| {
					let mut buffer = stream.buffer();
					if stream.read_next(&mut buffer) {
						hardware::succeeded();
						stream.next_index = start;
						stream.waiting = Some(buffer);
						return Some(stream);
					}
					// 正常に終わったのなら、ファイルの終わりを越えただけ
					if stream.child.wait().is_ok_and(|status| !status.success()) {
						hardware::failed(method);
					}
					None
				});
				// 待つ人がいなければ、ここで破棄されて止まる
				let _ = sender.send(stream);
			})
			.ok()?;
		Some(Self {
			start,
			opened,
			ready: None,
		})
	}
}

/// Decodes frames of one video file at a fixed output size.
pub struct VideoDecoder {
	clip: Clip,
	/// Number of frames in the file, when known.
	frame_count: Option<i64>,
	stream: Option<Stream>,
	/// `None` for footage that stays in software.
	handover: Option<Handover>,
	last: Option<(i64, Arc<Picture>)>,
}

impl VideoDecoder {
	/// Decodes to straight RGBA. `size` is the output picture size; frames
	/// are scaled by FFmpeg.
	pub fn new(path: impl Into<PathBuf>, fps: f32, duration: Option<f32>, size: (u32, u32)) -> Self {
		let fps = if fps.is_finite() && fps > 0.0 { fps } else { 30.0 };
		Self {
			clip: Clip {
				path: path.into(),
				fps,
				size: (size.0.max(1), size.1.max(1)),
				yuv: None,
			},
			frame_count: duration.map(|duration| ((duration * fps).round() as i64).max(1)),
			stream: None,
			handover: None,
			last: None,
		}
	}

	/// Decodes to planes of `format`, which is cheapest when it is the
	/// file's own: FFmpeg converts anything else. Alpha is lost.
	pub fn with_yuv(mut self, format: Option<YuvFormat>) -> Self {
		self.clip.yuv = format;
		self
	}

	/// Lets playback move to a hardware decoder where there is one.
	pub fn with_hardware(mut self, wanted: bool) -> Self {
		self.handover = wanted.then(Handover::new);
		self
	}

	pub fn path(&self) -> &Path {
		&self.clip.path
	}

	pub fn size(&self) -> (u32, u32) {
		self.clip.size
	}

	/// Frame index shown at `time` seconds into the footage.
	pub fn frame_index(&self, time: f32) -> i64 {
		let index = nade_core::timecode::frame_index(time, self.clip.fps);
		match self.frame_count {
			Some(count) => index.min(count - 1),
			None => index,
		}
	}

	/// Picture shown at `time` seconds into the footage. Past the end the last
	/// decoded frame is held.
	pub fn frame_at(&mut self, time: f32) -> Option<Arc<Picture>> {
		let index = self.frame_index(time);
		if let Some((last_index, picture)) = &self.last
			&& *last_index == index
		{
			return Some(Arc::clone(picture));
		}

		let read_ahead = (MAX_READ_AHEAD_SECS * self.clip.fps) as i64;
		let reusable = self
			.stream
			.as_ref()
			.filter(|stream| index >= stream.next_index && index - stream.next_index <= read_ahead);
		if let Some(stream) = reusable {
			let step = index - stream.next_index + 1;
			if !stream.hardware
				&& let Some(handover) = &mut self.handover
				&& let Some(stream) = handover.advance(&self.clip, step, index, self.frame_count)
			{
				let software = self.stream.replace(stream);
				// プロセスの後始末には時間がかかるので、再生を止めずに裏で済ませる
				std::thread::spawn(move || drop(software));
			}
		} else if let Err(error) = self.restart(index) {
			tracing::warn!("video: {error:#}");
			return self.last.as_ref().map(|(_, picture)| Arc::clone(picture));
		}

		let mut picture = self.stream.as_mut().and_then(|stream| stream.read_until(index));
		if picture.is_none() && self.stream.as_ref().is_some_and(|stream| stream.hardware) {
			// 終端とは限らない（GPU 側の失敗でも途切れる）ので、ソフトウェアで読み直す
			picture = self
				.restart(index)
				.ok()
				.and_then(|()| self.stream.as_mut()?.read_until(index));
			// 次にシークするまではソフトウェアで続ける
			if let Some(handover) = &mut self.handover {
				handover.lead = f32::INFINITY;
			}
		}
		match picture {
			Some(picture) => {
				let picture = Arc::new(picture);
				self.last = Some((index, Arc::clone(&picture)));
				Some(picture)
			}
			None => {
				// 終端に達した: 最後のフレームを保持する
				self.stream = None;
				if self.frame_count.is_none_or(|count| index < count - 1) {
					self.frame_count = Some(index.max(1));
				}
				self.last.as_ref().map(|(_, picture)| Arc::clone(picture))
			}
		}
	}

	/// Goes to frame `index`, in software.
	fn restart(&mut self, index: i64) -> Result<()> {
		self.stream = None;
		self.handover = self.handover.take().map(|_| Handover::new());
		self.stream = Some(self.clip.start(index, None)?);
		Ok(())
	}
}

/// Bytes of one frame on the pipe.
fn frame_bytes((width, height): (u32, u32), yuv: Option<YuvFormat>) -> usize {
	match yuv {
		Some(format) => yuv::frame_bytes(width, height, format),
		None => width as usize * height as usize * 4,
	}
}

/// Filters that give frames their size and exactly the format asked for,
/// whatever the file holds. Nothing is converted that already fits.
fn scale_filter((width, height): (u32, u32), planes: Option<(YuvFormat, Layout)>) -> String {
	let scale = format!("scale={width}:{height}:flags=bilinear");
	let Some((format, layout)) = planes else {
		return format!("{scale},format=rgba");
	};
	let matrix = match format.matrix {
		YuvMatrix::Bt601 => "bt601",
		YuvMatrix::Bt709 => "bt709",
		YuvMatrix::Bt2020 => "bt2020",
	};
	let range = if format.full_range { "pc" } else { "tv" };
	let scale = format!("{scale}:out_color_matrix={matrix}:out_range={range}");
	if layout == Layout::P010 {
		return format!("{scale},format=p010le");
	}
	let chroma = match format.chroma {
		Chroma::C420 => "420",
		Chroma::C422 => "422",
		Chroma::C444 => "444",
	};
	let depth = match format.depth {
		0..=8 => String::new(),
		depth => format!("{depth}le"),
	};
	format!("{scale},format=yuv{chroma}p{depth}")
}

#[cfg(test)]
pub(crate) mod tests {
	use super::*;
	use std::process::Command;

	/// 64×36, 30fps, 2s. Frame `n` has red = `n * 4`.
	pub(crate) fn numbered_clip() -> Option<PathBuf> {
		static CLIP: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
		CLIP.get_or_init(create_numbered_clip).clone()
	}

	fn create_numbered_clip() -> Option<PathBuf> {
		let dir = std::env::temp_dir().join(format!("nade-media-test-{}", std::process::id()));
		std::fs::create_dir_all(&dir).ok()?;
		let path = dir.join("numbered.mkv");
		let status = Command::new(ffmpeg_path())
			.args([
				"-v",
				"error",
				"-y",
				"-f",
				"lavfi",
				"-i",
				"color=c=black:s=64x36:r=30:d=2,format=rgb24,geq=r='N*4':g='0':b='0'",
				"-c:v",
				"ffv1",
			])
			.arg(&path)
			.status()
			.ok()?;
		status.success().then_some(path)
	}

	/// 64×36, 10fps, 0.5s of red in FFmpeg's pixel format `format`, half
	/// transparent where that has an alpha channel.
	pub(crate) fn red_clip(format: &str) -> Option<PathBuf> {
		let dir = std::env::temp_dir().join(format!("nade-media-test-{}", std::process::id()));
		std::fs::create_dir_all(&dir).ok()?;
		let path = dir.join(format!("red-{format}.mkv"));
		let status = Command::new(ffmpeg_path())
			.args(["-v", "error", "-y", "-f", "lavfi", "-i"])
			.arg(format!(
				"color=c=red@0.5:s=64x36:r=10:d=0.5,format=yuva420p,format={format}"
			))
			.args(["-c:v", "ffv1"])
			.arg(&path)
			.status()
			.ok()?;
		status.success().then_some(path)
	}

	fn red(picture: &Picture) -> u8 {
		let Picture::Srgb8(image) = picture else {
			panic!("video frames are 8-bit sRGB");
		};
		image.get_pixel(32, 18)[0]
	}

	#[test]
	fn decodes_requested_frames_in_order_and_after_seeks() {
		let Some(path) = numbered_clip() else {
			eprintln!("ffmpeg unavailable; skipping");
			return;
		};
		let mut decoder = VideoDecoder::new(&path, 30.0, Some(2.0), (64, 36));

		for (time, frame) in [(0.0, 0), (1.0 / 30.0, 1), (0.1, 3), (0.5, 15), (0.2, 6), (1.99, 59)] {
			let picture = decoder.frame_at(time).expect("frame decodes");
			assert_eq!(picture.dimensions(), (64, 36));
			let expected = frame * 4;
			assert!(
				(i32::from(red(&picture)) - expected).abs() <= 2,
				"time {time}: expected red {expected}, got {}",
				red(&picture)
			);
		}

		// 終端を越えたら最後のフレームを保持
		let held = decoder.frame_at(5.0).expect("last frame is held");
		assert!((i32::from(red(&held)) - 59 * 4).abs() <= 2);
	}

	#[test]
	fn scales_output() {
		let Some(path) = numbered_clip() else {
			return;
		};
		let mut decoder = VideoDecoder::new(&path, 30.0, Some(2.0), (32, 18));
		assert_eq!(decoder.frame_at(0.0).expect("frame").dimensions(), (32, 18));
	}

	/// 256×144, 30fps, 10s of 10-bit HEVC. Frame `n` has red = `20 + n % 200`.
	fn hevc_clip() -> Option<PathBuf> {
		static CLIP: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
		CLIP.get_or_init(create_hevc_clip).clone()
	}

	fn create_hevc_clip() -> Option<PathBuf> {
		let dir = std::env::temp_dir().join(format!("nade-media-test-{}", std::process::id()));
		std::fs::create_dir_all(&dir).ok()?;
		let path = dir.join("hevc.mkv");
		let status = Command::new(ffmpeg_path())
			.args(["-v", "error", "-y", "-f", "lavfi", "-i"])
			.arg("color=c=black:s=256x144:r=30:d=10,format=rgb24,geq=r='20+mod(N,200)':g='60':b='60',scale=out_color_matrix=bt709,format=yuv420p10le")
			.args(["-c:v", "libx265", "-preset", "ultrafast", "-crf", "5", "-x265-params", "log-level=none"])
			.arg(&path)
			.status()
			.ok()?;
		status.success().then_some(path)
	}

	fn hevc_decoder(path: &Path) -> VideoDecoder {
		let info = crate::probe(path).unwrap();
		assert!(info.hevc);
		VideoDecoder::new(path, 30.0, info.duration, (info.width, info.height))
			.with_yuv(info.yuv)
			.with_hardware(true)
	}

	fn assert_shows(picture: &Picture, index: i64) {
		let Picture::Yuv(frame) = picture else {
			panic!("HEVC is taken as planes");
		};
		let red = i64::from(red(frame.rgb()));
		assert!((red - (20 + index % 200)).abs() <= 3, "frame {index} shows red {red}");
	}

	#[test]
	fn playback_moves_to_hardware_on_the_same_frame() {
		let Some(path) = hevc_clip() else {
			eprintln!("no HEVC encoder; skipping");
			return;
		};
		let mut decoder = hevc_decoder(&path);
		let mut moved_at = None;
		for index in 0..100 {
			let picture = decoder.frame_at(index as f32 / 30.0).expect("frame decodes");
			assert_shows(&picture, index);
			if let Some(opening) = decoder.handover.as_mut().and_then(|handover| handover.opening.as_mut())
				&& opening.ready.is_none()
			{
				// 実時間の再生と違って待ち時間が無いので、開くのを待つ
				opening.ready = opening.opened.recv().ok().flatten();
				if opening.ready.is_none() {
					eprintln!("no hardware decoder; skipping");
					return;
				}
			}
			if moved_at.is_none() && decoder.stream.as_ref().is_some_and(|stream| stream.hardware) {
				moved_at = Some(index);
				let Picture::Yuv(frame) = &*picture else { unreachable!() };
				assert_eq!(frame.layout(), Layout::P010);
			}
		}
		assert!(moved_at.is_some_and(|index| (30..60).contains(&index)), "{moved_at:?}");

		// 戻ると、またソフトウェアから始まる
		assert_shows(&decoder.frame_at(0.5).unwrap(), 15);
		assert!(decoder.stream.as_ref().is_some_and(|stream| !stream.hardware));
	}

	/// Heavy footage skips frames while it catches up with playback.
	#[test]
	fn playback_that_skips_frames_moves_to_hardware_too() {
		let Some(path) = hevc_clip() else { return };
		let decoder = hevc_decoder(&path);
		let mut handover = Handover::new();
		assert!(handover.advance(&decoder.clip, 20, 20, Some(300)).is_none());
		assert!(handover.opening.is_none(), "one jump is not playback");
		assert!(handover.advance(&decoder.clip, 12, 32, Some(300)).is_none());
		assert!(handover.advance(&decoder.clip, 8, 40, Some(300)).is_none());
		assert!(hardware::method().is_none() || handover.opening.is_some());
	}

	/// A hardware decoder that stops is not taken for the end of the file.
	#[test]
	fn playback_goes_on_when_the_hardware_stops() {
		let Some(path) = hevc_clip() else { return };
		let mut decoder = hevc_decoder(&path);
		assert_shows(&decoder.frame_at(0.0).unwrap(), 0);
		let stream = decoder.stream.as_mut().unwrap();
		stream.hardware = true;
		stream.child.kill().unwrap();
		stream.child.wait().unwrap();
		for index in [40, 41, 299] {
			assert_shows(&decoder.frame_at(index as f32 / 30.0).unwrap(), index);
		}
		assert!(decoder.stream.as_ref().is_some_and(|stream| !stream.hardware));
	}

	#[test]
	fn playback_stays_in_software_without_the_hardware() {
		let Some(path) = hevc_clip() else { return };
		let mut decoder = hevc_decoder(&path);
		let mut handover = Handover::new();
		handover.opening = Opening::begin(decoder.clip.clone(), 30, "no-such-decoder");
		assert!(handover.opening.is_some());
		let started = std::time::Instant::now();
		while handover.opening.is_some() {
			assert!(started.elapsed().as_secs() < 30, "the failure goes unnoticed");
			assert!(handover.advance(&decoder.clip, 0, 1, Some(300)).is_none());
			std::thread::sleep(std::time::Duration::from_millis(5));
		}
		assert!(handover.lead > HANDOVER_LEAD_SECS);
		assert_shows(&decoder.frame_at(0.1).unwrap(), 3);
	}
}
