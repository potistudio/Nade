//! The user text-style preset library: the platform directory it lives in and the file
//! helpers behind the Text section's Save / Delete buttons.
//!
//! Only the standard library and `nade_typography`'s JSON persistence are used; a missing
//! directory simply means an empty library.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use nade_typography::{TextDocument, TextStylePreset, builtin_presets, load_presets_from_dir, preset_filename};

/// Folder the library lives in, under the platform's configuration directory.
const PRESET_DIR_NAME: &str = "text-presets";
/// Application folder name used by the macOS / Windows locations.
const APP_DIR_NAME: &str = "Nade";

/// Where user presets are stored without an injected directory:
/// `$HOME/Library/Application Support/Nade/text-presets` on macOS,
/// `$XDG_CONFIG_HOME/nade/text-presets` (else `$HOME/.config/nade/text-presets`) on Linux and
/// `%APPDATA%\Nade\text-presets` on Windows.
///
/// Without any of those variables the temporary directory is used, so saving still works.
pub fn default_preset_dir() -> PathBuf {
	if cfg!(target_os = "macos") {
		return home()
			.map(|home| home.join("Library").join("Application Support"))
			.unwrap_or_else(std::env::temp_dir)
			.join(APP_DIR_NAME)
			.join(PRESET_DIR_NAME);
	}
	if cfg!(target_os = "windows") {
		return std::env::var_os("APPDATA")
			.map(PathBuf::from)
			.unwrap_or_else(std::env::temp_dir)
			.join(APP_DIR_NAME)
			.join(PRESET_DIR_NAME);
	}
	// Linux and the other Unixes: the XDG base directory specification.
	let config = std::env::var_os("XDG_CONFIG_HOME")
		.map(PathBuf::from)
		.filter(|path| path.is_absolute())
		.or_else(|| home().map(|home| home.join(".config")))
		.unwrap_or_else(std::env::temp_dir);
	config.join("nade").join(PRESET_DIR_NAME)
}

fn home() -> Option<PathBuf> {
	std::env::var_os("HOME")
		.map(PathBuf::from)
		.filter(|path| path.is_absolute())
}

/// Every user preset in `dir`, sorted by name.
///
/// Presets whose name shadows a built-in one (ASCII case-insensitively) are skipped, so the
/// picker never offers two entries with the same label (built-ins are never deletable, user
/// presets are).
pub fn load_user_presets(dir: &Path) -> Vec<TextStylePreset> {
	let mut presets = load_presets_from_dir(dir);
	presets.retain(|preset| !is_builtin_name(&preset.name));
	presets
}

/// Saves `document`'s look as the user preset `name` in `dir` and returns the written preset.
///
/// Saving an existing name updates that preset in place. A name that differs from another
/// preset only by case, or maps to the same file name on a case-insensitive file system
/// (APFS, NTFS), is refused with [`io::ErrorKind::AlreadyExists`] instead of overwriting it.
pub fn save_user_preset(dir: &Path, name: &str, document: &TextDocument) -> io::Result<TextStylePreset> {
	let name = validate_name(name)?;
	let filename = preset_filename(name);
	if let Some(existing) = load_presets_from_dir(dir).into_iter().find(|existing| {
		let existing = existing.name.trim();
		existing != name
			&& (existing.eq_ignore_ascii_case(name) || preset_filename(existing).eq_ignore_ascii_case(&filename))
	}) {
		return Err(io::Error::new(
			io::ErrorKind::AlreadyExists,
			format!("the preset \"{}\" already uses this name", existing.name.trim()),
		));
	}
	let path = user_preset_path(dir, name);
	// 既存のシンボリックリンクやフォルダ越しには書き込まない
	if fs::symlink_metadata(&path).is_ok_and(|meta| !meta.file_type().is_file()) {
		return Err(io::Error::new(
			io::ErrorKind::AlreadyExists,
			"the preset file is not a regular file",
		));
	}
	let preset = TextStylePreset::from_document(name, document);
	preset.save_to_file(&path)?;
	Ok(preset)
}

/// Removes the user preset called `name` from `dir`.
///
/// Returns `Ok(false)` when there is no such preset (and always for built-in names, which are
/// not deletable).
pub fn delete_user_preset(dir: &Path, name: &str) -> io::Result<bool> {
	let name = name.trim();
	if name.is_empty() || is_builtin_name(name) {
		return Ok(false);
	}
	let path = user_preset_path(dir, name);
	// シンボリックリンクは消さない（リンク先が別の場所のファイルかもしれない）
	if !is_regular_file(&path) {
		return Ok(false);
	}
	fs::remove_file(path)?;
	Ok(true)
}

/// File of the user preset called `name`: the first regular `.json` file in `dir` (by file
/// name, so the pick is deterministic) holding that name, or else the file the name would be
/// saved as. Symbolic links are never followed.
pub fn user_preset_path(dir: &Path, name: &str) -> PathBuf {
	let name = name.trim();
	if let Ok(entries) = fs::read_dir(dir) {
		let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
		paths.sort();
		let found = paths.into_iter().find(|path| {
			let is_json = path
				.extension()
				.is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
			is_json
				&& is_regular_file(path)
				&& TextStylePreset::load_from_file(path).is_ok_and(|preset| preset.name.trim() == name)
		});
		if let Some(path) = found {
			return path;
		}
	}
	dir.join(preset_filename(name))
}

/// Whether `path` is a regular file itself (not a symbolic link to one).
fn is_regular_file(path: &Path) -> bool {
	fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
}

/// Whether `name` is a built-in preset's name, ignoring ASCII case.
fn is_builtin_name(name: &str) -> bool {
	let name = name.trim();
	builtin_presets()
		.iter()
		.any(|builtin| builtin.name.eq_ignore_ascii_case(name))
}

/// A preset name that can be saved: non-empty and not the name of a built-in preset (in any
/// case).
fn validate_name(name: &str) -> io::Result<&str> {
	let name = name.trim();
	if name.is_empty() {
		return Err(io::Error::new(io::ErrorKind::InvalidInput, "a preset needs a name"));
	}
	if is_builtin_name(name) {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"a built-in preset cannot be overwritten",
		));
	}
	Ok(name)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn temp_dir(tag: &str) -> PathBuf {
		let dir = std::env::temp_dir().join(format!("nade_inspector_presets_{tag}_{}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	fn document(font_size: f32) -> TextDocument {
		let mut document = TextDocument::new("Title");
		document.default_style.font_size = font_size;
		document
	}

	#[test]
	fn the_default_directory_names_the_library() {
		let dir = default_preset_dir();
		let text = dir.to_string_lossy().to_lowercase();
		if cfg!(target_os = "windows") {
			assert!(text.ends_with("nade\\text-presets"), "{text}");
		} else if cfg!(target_os = "macos") {
			assert!(
				text.ends_with("library/application support/nade/text-presets"),
				"{text}"
			);
		} else {
			assert!(text.ends_with("/nade/text-presets"), "{text}");
		}
		assert!(dir.is_absolute());
	}

	#[test]
	fn presets_save_list_and_delete() {
		let dir = temp_dir("save");
		let preset = save_user_preset(&dir, "  Red Title  ", &document(96.0)).unwrap();
		assert_eq!(preset.name, "Red Title");
		save_user_preset(&dir, "Blue Title", &document(48.0)).unwrap();

		let loaded = load_user_presets(&dir);
		assert_eq!(
			loaded.iter().map(|preset| preset.name.as_str()).collect::<Vec<_>>(),
			vec!["Blue Title", "Red Title"]
		);
		assert_eq!(loaded[1].default_style.font_size, 96.0);

		// A built-in name can neither be saved nor deleted.
		let clean = nade_typography::CLEAN_SUBTITLE_PRESET;
		assert_eq!(
			save_user_preset(&dir, clean, &document(1.0)).unwrap_err().kind(),
			io::ErrorKind::InvalidInput
		);
		assert_eq!(
			save_user_preset(&dir, "  ", &document(1.0)).unwrap_err().kind(),
			io::ErrorKind::InvalidInput
		);
		assert!(!delete_user_preset(&dir, clean).unwrap());
		assert!(!delete_user_preset(&dir, "Absent").unwrap());

		assert!(delete_user_preset(&dir, "Red Title").unwrap());
		assert_eq!(load_user_presets(&dir).len(), 1);
		assert!(!delete_user_preset(&dir, "Red Title").unwrap());
		// The name lookup follows the file, even when its stem differs from the name.
		assert_eq!(user_preset_path(&dir, "Blue Title"), dir.join("Blue Title.json"));

		fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn a_missing_directory_lists_nothing() {
		let dir = std::env::temp_dir().join(format!("nade_inspector_presets_absent_{}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		assert!(load_user_presets(&dir).is_empty());
		assert!(!delete_user_preset(&dir, "Any").unwrap());
		// Saving creates the directory.
		save_user_preset(&dir, "Any", &document(10.0)).unwrap();
		assert_eq!(load_user_presets(&dir).len(), 1);
		assert!(user_preset_path(&dir, "Any").is_file());
		fs::remove_dir_all(&dir).unwrap();
	}

	/// On a case-insensitive file system "red title" would overwrite "Red Title": such names
	/// are refused; saving the exact name again updates the preset in place.
	#[test]
	fn case_insensitive_collisions_are_refused() {
		let dir = temp_dir("collision");
		save_user_preset(&dir, "Red Title", &document(96.0)).unwrap();
		for other in ["red title", "RED TITLE"] {
			assert_eq!(
				save_user_preset(&dir, other, &document(10.0)).unwrap_err().kind(),
				io::ErrorKind::AlreadyExists,
				"{other}"
			);
		}
		// Different names that share a file name ("A/B" and "A_B" both save as "A_B.json").
		save_user_preset(&dir, "A/B", &document(20.0)).unwrap();
		assert_eq!(
			save_user_preset(&dir, "a_b", &document(10.0)).unwrap_err().kind(),
			io::ErrorKind::AlreadyExists
		);

		save_user_preset(&dir, "Red Title", &document(48.0)).unwrap();
		let loaded = load_user_presets(&dir);
		assert_eq!(
			loaded.iter().map(|preset| preset.name.as_str()).collect::<Vec<_>>(),
			vec!["A/B", "Red Title"]
		);
		assert_eq!(loaded[1].default_style.font_size, 48.0, "updated in place");

		fs::remove_dir_all(&dir).unwrap();
	}

	/// Built-in names are reserved in any case: never saved, listed or deleted.
	#[test]
	fn builtin_names_are_reserved_case_insensitively() {
		let dir = temp_dir("builtin_case");
		let clean = nade_typography::CLEAN_SUBTITLE_PRESET;
		let lower = clean.to_lowercase();
		assert_ne!(lower, clean);
		assert_eq!(
			save_user_preset(&dir, &lower, &document(1.0)).unwrap_err().kind(),
			io::ErrorKind::InvalidInput
		);
		let mut shadow = nade_typography::clean_subtitle_preset();
		shadow.name = clean.to_uppercase();
		shadow.save_to_file(&dir.join("shadow.json")).unwrap();
		assert!(load_user_presets(&dir).is_empty());
		assert!(!delete_user_preset(&dir, &clean.to_uppercase()).unwrap());
		assert!(dir.join("shadow.json").is_file());

		fs::remove_dir_all(&dir).unwrap();
	}

	/// With two files holding one name, lookup and delete take the first by file name.
	#[test]
	fn duplicate_names_resolve_deterministically() {
		let dir = temp_dir("duplicates");
		for file in ["b.json", "a.json", "c.json"] {
			TextStylePreset::from_document("Twin", &document(12.0))
				.save_to_file(&dir.join(file))
				.unwrap();
		}
		assert_eq!(user_preset_path(&dir, "Twin"), dir.join("a.json"));
		assert!(delete_user_preset(&dir, "Twin").unwrap());
		assert!(!dir.join("a.json").exists());
		assert_eq!(user_preset_path(&dir, "Twin"), dir.join("b.json"));

		fs::remove_dir_all(&dir).unwrap();
	}

	/// Symbolic links in the library are neither deleted nor written through.
	#[cfg(unix)]
	#[test]
	fn symlinks_are_refused() {
		let dir = temp_dir("symlink");
		let outside = temp_dir("symlink_target");
		let target = outside.join("Linked.json");
		TextStylePreset::from_document("Linked", &document(12.0))
			.save_to_file(&target)
			.unwrap();
		std::os::unix::fs::symlink(&target, dir.join("Linked.json")).unwrap();
		let before = fs::read(&target).unwrap();

		assert!(load_user_presets(&dir).is_empty(), "links are not listed");
		assert!(!delete_user_preset(&dir, "Linked").unwrap());
		assert!(target.is_file());
		assert!(dir.join("Linked.json").symlink_metadata().is_ok());
		assert_eq!(
			save_user_preset(&dir, "Linked", &document(99.0)).unwrap_err().kind(),
			io::ErrorKind::AlreadyExists
		);
		assert_eq!(fs::read(&target).unwrap(), before, "the link target is untouched");

		fs::remove_dir_all(&dir).unwrap();
		fs::remove_dir_all(&outside).unwrap();
	}

	#[test]
	fn user_presets_shadowing_builtins_are_skipped() {
		let dir = temp_dir("shadow");
		let mut preset = nade_typography::clean_subtitle_preset();
		preset.name = "Clean Title".to_string();
		preset.save_to_file(&dir.join(preset_filename("Clean Title"))).unwrap();
		let mut shadow = nade_typography::clean_subtitle_preset();
		shadow.name = nade_typography::CLEAN_SUBTITLE_PRESET.to_string();
		shadow
			.save_to_file(&dir.join(preset_filename("Clean Subtitle")))
			.unwrap();

		let names: Vec<String> = load_user_presets(&dir).into_iter().map(|preset| preset.name).collect();
		assert_eq!(names, vec!["Clean Title".to_string()]);

		fs::remove_dir_all(&dir).unwrap();
	}
}
