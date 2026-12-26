//! Revisions of footage files, so that a file changed on disk (a frame
//! rendered again) is read again.
//!
//! Every read notes the file's modification time and size. The caches keep
//! the revision they read and drop what they hold once the file's revision
//! moves on: when a read, [`refresh`] or [`reload_all`] finds the file
//! different from the last time it was seen. The revisions are shared by
//! every thread, so the preview and an export see the same change.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};
use std::time::SystemTime;

/// What a file looked like: `None` when it could not be read.
type Stamp = Option<(Option<SystemTime>, u64)>;

struct FileState {
	stamp: Stamp,
	revision: u64,
}

static FILES: LazyLock<RwLock<HashMap<PathBuf, FileState>>> = LazyLock::new(Default::default);

fn stamp(path: &Path) -> Stamp {
	let metadata = std::fs::metadata(path).ok()?;
	Some((metadata.modified().ok(), metadata.len()))
}

/// Revision of `path` as the caches should hold it (0 before it is read).
pub(crate) fn revision(path: &Path) -> u64 {
	let files = FILES.read().unwrap_or_else(|poisoned| poisoned.into_inner());
	files.get(path).map_or(0, |state| state.revision)
}

/// Call right before reading `path`: notes what the file looks like and
/// returns the revision the read picture belongs to. A file that changed
/// since it was last seen gets a new revision, so copies read earlier (on
/// another thread too) are read again.
pub(crate) fn note_read(path: &Path) -> u64 {
	let now = stamp(path);
	let mut files = FILES.write().unwrap_or_else(|poisoned| poisoned.into_inner());
	let state = files.entry(path.to_path_buf()).or_insert(FileState {
		stamp: now,
		revision: 0,
	});
	if state.stamp != now {
		state.stamp = now;
		state.revision += 1;
	}
	state.revision
}

/// Looks at the given files again and gives each one that changed since it
/// was read a new revision. Returns those that did. Files never read are
/// skipped: nothing holds them.
pub fn refresh<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<PathBuf> {
	let known: Vec<(PathBuf, Stamp)> = {
		let files = FILES.read().unwrap_or_else(|poisoned| poisoned.into_inner());
		paths
			.into_iter()
			.filter_map(|path| files.get(path).map(|state| (path.to_path_buf(), state.stamp)))
			.collect()
	};
	// 調べている間は書き込みロックを持たない（ネットワーク越しのファイルは時間がかかる）
	let changed: Vec<(PathBuf, Stamp)> = known
		.into_iter()
		.filter_map(|(path, seen)| {
			let now = stamp(&path);
			(now != seen).then_some((path, now))
		})
		.collect();
	if changed.is_empty() {
		return Vec::new();
	}
	let mut files = FILES.write().unwrap_or_else(|poisoned| poisoned.into_inner());
	for (path, now) in &changed {
		if let Some(state) = files.get_mut(path) {
			state.stamp = *now;
			state.revision += 1;
		}
	}
	changed.into_iter().map(|(path, _)| path).collect()
}

/// Gives each of the given files that was read a new revision, changed
/// or not: for files seen being written, whose modification time and size
/// may look the same afterwards (a coarse clock, a frame written again at
/// the same size). Returns those that were read.
pub fn renew<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<PathBuf> {
	let paths: Vec<&Path> = paths.into_iter().collect();
	let now: Vec<Stamp> = paths.iter().map(|path| stamp(path)).collect();
	let mut files = FILES.write().unwrap_or_else(|poisoned| poisoned.into_inner());
	let mut renewed = Vec::new();
	for (path, now) in paths.into_iter().zip(now) {
		if let Some(state) = files.get_mut(path) {
			state.stamp = now;
			state.revision += 1;
			renewed.push(path.to_path_buf());
		}
	}
	renewed
}

/// [`refresh`] for every file read so far.
pub fn refresh_all() -> Vec<PathBuf> {
	let paths: Vec<PathBuf> = {
		let files = FILES.read().unwrap_or_else(|poisoned| poisoned.into_inner());
		files.keys().cloned().collect()
	};
	refresh(paths.iter().map(PathBuf::as_path))
}

/// Has every file read so far read again, changed or not (After Effects'
/// Reload Footage).
pub fn reload_all() {
	let mut files = FILES.write().unwrap_or_else(|poisoned| poisoned.into_inner());
	for (path, state) in files.iter_mut() {
		state.stamp = stamp(path);
		state.revision += 1;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Held by tests that a [`reload_all`] in between would upset.
	static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

	fn alone() -> std::sync::MutexGuard<'static, ()> {
		ALONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
	}

	fn file(name: &str) -> PathBuf {
		let dir = std::env::temp_dir().join(format!("nade-media-revision-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join(name);
		std::fs::write(&path, b"one").unwrap();
		path
	}

	#[test]
	fn changed_files_get_a_new_revision() {
		let _alone = alone();
		let path = file("changed");
		let read = note_read(&path);
		assert!(revision(&path) >= read);
		assert!(refresh([path.as_path()]).is_empty(), "nothing changed yet");

		std::fs::write(&path, b"longer").unwrap();
		assert_eq!(refresh([path.as_path()]), vec![path.clone()]);
		assert!(revision(&path) > read);
		assert!(refresh([path.as_path()]).is_empty(), "the change is noted once");
	}

	#[test]
	fn a_read_notices_a_change_nobody_refreshed() {
		let path = file("read");
		let read = note_read(&path);
		std::fs::write(&path, b"longer").unwrap();
		assert!(note_read(&path) > read);
	}

	#[test]
	fn unread_files_are_not_tracked() {
		let path = file("unread");
		assert!(refresh([path.as_path()]).is_empty());
		assert_eq!(revision(&path), 0);
	}

	#[test]
	fn files_seen_written_are_read_again_even_when_they_look_the_same() {
		let _alone = alone();
		let path = file("same");
		let read = note_read(&path);
		// 同じ大きさで書き直し、時刻も戻す（時刻の粗いファイルシステム）
		let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
		std::fs::write(&path, b"two").unwrap();
		std::fs::File::options()
			.write(true)
			.open(&path)
			.unwrap()
			.set_modified(modified)
			.unwrap();
		assert!(refresh([path.as_path()]).is_empty(), "looks unchanged");
		assert_eq!(renew([path.as_path()]), vec![path.clone()]);
		assert!(revision(&path) > read);
		assert!(renew([file("never-read").as_path()]).is_empty());
	}

	#[test]
	fn reloading_renews_every_read_file() {
		let _alone = alone();
		let path = file("reload");
		let read = note_read(&path);
		reload_all();
		assert!(revision(&path) > read);
	}
}
