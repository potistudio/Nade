//! What the app takes from the machine it runs on: the time, the file dialogs,
//! the speakers and the menu bar. Without a window ([`Host::headless`]) the
//! time stands still until it is moved on, dialogs get answers prepared
//! beforehand, playback is silent and the menu bar is left alone.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use iced::time::Instant;

#[derive(Debug)]
pub struct Host {
	pub clock: Clock,
	pub dialogs: Dialogs,
	/// Whether playback is heard. Without sound the picture follows the clock.
	pub sound: bool,
	/// Whether the menus go to the system's menu bar, which only the main
	/// thread of an app with a window may change.
	#[cfg(target_os = "macos")]
	pub native_menu: bool,
}

impl Host {
	pub fn desktop() -> Self {
		Self {
			clock: Clock::default(),
			dialogs: Dialogs::default(),
			sound: true,
			#[cfg(target_os = "macos")]
			native_menu: true,
		}
	}

	#[cfg(any(test, debug_assertions))]
	pub fn headless() -> Self {
		Self {
			clock: Clock {
				stopped_at: Some(Instant::now()),
			},
			dialogs: Dialogs {
				answers: Some(Arc::default()),
			},
			sound: false,
			#[cfg(target_os = "macos")]
			native_menu: false,
		}
	}
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Clock {
	/// `None` runs with the system.
	stopped_at: Option<Instant>,
}

impl Clock {
	pub fn now(self) -> Instant {
		self.stopped_at.unwrap_or_else(Instant::now)
	}

	/// Moves a stopped clock on.
	#[cfg(any(test, debug_assertions))]
	pub fn advance(&mut self, by: std::time::Duration) {
		if let Some(time) = &mut self.stopped_at {
			*time += by;
		}
	}
}

/// Files picked for one dialog, empty when it is cancelled.
type Answer = Vec<PathBuf>;

/// Opens file dialogs, or answers them without showing any.
#[derive(Debug, Clone, Default)]
pub struct Dialogs {
	/// Answers of the next dialogs, in order; a dialog without one counts as
	/// cancelled. `None` shows real dialogs.
	answers: Option<Arc<Mutex<VecDeque<Answer>>>>,
}

impl Dialogs {
	/// Prepares the answer of the next dialog that has none yet.
	#[cfg(test)]
	pub fn answer(&self, files: Answer) {
		if let Some(answers) = &self.answers {
			answers.lock().unwrap().push_back(files);
		}
	}

	pub async fn pick_file(&self, dialog: rfd::AsyncFileDialog) -> Option<PathBuf> {
		match self.prepared() {
			Some(files) => files.into_iter().next(),
			None => dialog.pick_file().await.map(|handle| handle.path().to_path_buf()),
		}
	}

	pub async fn pick_files(&self, dialog: rfd::AsyncFileDialog) -> Vec<PathBuf> {
		match self.prepared() {
			Some(files) => files,
			None => dialog
				.pick_files()
				.await
				.unwrap_or_default()
				.into_iter()
				.map(|handle| handle.path().to_path_buf())
				.collect(),
		}
	}

	pub async fn save_file(&self, dialog: rfd::AsyncFileDialog) -> Option<PathBuf> {
		match self.prepared() {
			Some(files) => files.into_iter().next(),
			None => dialog.save_file().await.map(|handle| handle.path().to_path_buf()),
		}
	}

	/// The answer of a dialog that is not shown.
	fn prepared(&self) -> Option<Answer> {
		let mut answers = self.answers.as_ref()?.lock().unwrap();
		Some(answers.pop_front().unwrap_or_default())
	}
}
