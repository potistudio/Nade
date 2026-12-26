//! Frame-accurate time formatting shared by the viewer, timeline and status bar.

/// Clamp a frame rate to something usable for frame math.
fn sanitize_fps(fps: f32) -> f32 {
	if fps.is_finite() && fps >= 1.0 { fps } else { 30.0 }
}

/// Frame index at `seconds` (floored, never negative).
pub fn frame_at(seconds: f32, fps: f32) -> u32 {
	frame_index(seconds, sanitize_fps(fps)).max(0) as u32
}

/// Frame of footage running at `fps` shown at `seconds` into it: floored,
/// except that a time held as `f32` just short of a frame's start (frame
/// 30725 at 60 fps is 512.0833 s, stored a little early) is that frame.
/// The allowance grows with the time, as `f32` grows coarser.
pub fn frame_index(seconds: f32, fps: f32) -> i64 {
	let (seconds, fps) = (f64::from(seconds.max(0.0)), f64::from(fps));
	let slack = 1e-3 + 4.0 * f64::from(f32::EPSILON) * seconds * fps;
	(seconds * fps + slack).floor() as i64
}

/// Time in seconds at the start of `frame`.
pub fn time_of_frame(frame: u32, fps: f32) -> f32 {
	frame as f32 / sanitize_fps(fps)
}

/// Snap `seconds` to the start of its frame.
pub fn snap_to_frame(seconds: f32, fps: f32) -> f32 {
	time_of_frame(frame_at(seconds, fps), fps)
}

/// Non-drop timecode `HH:MM:SS:FF`.
pub fn format(seconds: f32, fps: f32) -> String {
	let fps = sanitize_fps(fps);
	let whole_fps = fps.round().max(1.0) as u32;
	let frame = frame_at(seconds, fps);
	let total_seconds = frame / whole_fps;
	let frames = frame % whole_fps;
	let hours = total_seconds / 3600;
	let minutes = (total_seconds / 60) % 60;
	let secs = total_seconds % 60;
	format!("{hours:02}:{minutes:02}:{secs:02}:{frames:02}")
}

#[cfg(test)]
mod frame_index_tests {
	use super::*;

	/// Frame times of a long export land on their own frame.
	#[test]
	fn long_times_land_on_their_frame() {
		for fps in [24.0, 30.0, 59.94, 60.0] {
			for frame in (0..400_000).step_by(7) {
				let time = time_of_frame(frame, fps);
				assert_eq!(frame_index(time, fps), i64::from(frame), "{frame} at {fps}");
			}
		}
		assert_eq!(frame_index(time_of_frame(30_725, 60.0), 60.0), 30_725);
		assert_eq!(frame_index(0.5 / 24.0, 24.0), 0, "the middle of a frame is that frame");
	}
}

/// Ruler label: whole seconds as `2s` (`1:30` past a minute), other ticks as
/// their frame within the second (`15f`).
pub fn format_ruler(seconds: f32, fps: f32) -> String {
	let fps = sanitize_fps(fps);
	let whole_fps = fps.round().max(1.0) as u32;
	let frame = frame_at(seconds, fps);
	let total_seconds = frame / whole_fps;
	let frames = frame % whole_fps;
	if frames != 0 {
		format!("{frames}f")
	} else if total_seconds >= 60 {
		format!("{}:{:02}", total_seconds / 60, total_seconds % 60)
	} else {
		format!("{total_seconds}s")
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn formats_hours_minutes_seconds_frames() {
		assert_eq!(format(0.0, 60.0), "00:00:00:00");
		assert_eq!(format(1.5, 60.0), "00:00:01:30");
		assert_eq!(format(3661.0 + 2.0 / 30.0, 30.0), "01:01:01:02");
	}

	#[test]
	fn frame_math_round_trips() {
		for frame in [0, 1, 59, 60, 61, 599] {
			assert_eq!(frame_at(time_of_frame(frame, 60.0), 60.0), frame);
		}
		assert_eq!(frame_at(-1.0, 60.0), 0);
	}

	#[test]
	fn ruler_labels_use_seconds_and_frames() {
		assert_eq!(format_ruler(2.0, 30.0), "2s");
		assert_eq!(format_ruler(2.5, 30.0), "15f");
		assert_eq!(format_ruler(90.0, 30.0), "1:30");
	}

	#[test]
	fn invalid_fps_falls_back() {
		assert_eq!(format(1.0, 0.0), "00:00:01:00");
	}
}
