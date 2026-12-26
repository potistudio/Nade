//! Which of FFmpeg's hardware decoders this machine has.
//!
//! There is no asking ahead: a decoder that cannot be opened makes FFmpeg
//! fail at once, and the next one is tried from then on.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// `-hwaccel` methods, the one to prefer first.
const METHODS: &[&str] = if cfg!(target_os = "macos") {
	&["videotoolbox"]
} else if cfg!(windows) {
	&["d3d11va", "cuda"]
} else {
	&["cuda", "vaapi"]
};

/// Index of the method in use; past the end when none works.
static CURRENT: AtomicUsize = AtomicUsize::new(0);
/// A picture came out of the method in use.
static PROVEN: AtomicBool = AtomicBool::new(false);

/// The method to decode with. `None` without hardware, or when `NADE_CPU`
/// keeps to the CPU.
pub(crate) fn method() -> Option<&'static str> {
	static CPU_ONLY: LazyLock<bool> = LazyLock::new(|| std::env::var_os("NADE_CPU").is_some());
	if *CPU_ONLY {
		return None;
	}
	METHODS.get(CURRENT.load(Ordering::Relaxed)).copied()
}

/// `method` decoded a picture.
pub(crate) fn succeeded() {
	PROVEN.store(true, Ordering::Relaxed);
}

/// FFmpeg gave up on `method`. One that worked before is kept: it may only
/// be short of memory or decoding sessions.
pub(crate) fn failed(method: &str) {
	if PROVEN.load(Ordering::Relaxed) {
		return;
	}
	let Some(index) = METHODS.iter().position(|known| *known == method) else {
		return;
	};
	if CURRENT
		.compare_exchange(index, index + 1, Ordering::Relaxed, Ordering::Relaxed)
		.is_ok()
	{
		tracing::debug!("video: no {method} decoder on this machine");
	}
}
