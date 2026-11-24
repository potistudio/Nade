//! The user text-style preset library: the platform directory it lives in and the file
//! helpers behind the Text section's Save / Delete buttons.
//!
//! Only the standard library and `nade_typography`'s JSON persistence are used; a missing
//! directory simply means an empty library.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use nade_typography::{TextDocument, TextStylePreset, builtin_preset, load_presets_from_dir, preset_filename};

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
/// Presets whose name shadows a built-in one are skipped, so the picker never offers two
/// entries with the same label (built-ins are never deletable, user presets are).
pub fn load_user_presets(dir: &Path) -> Vec<TextStylePreset> {
	let mut presets = load_presets_from_dir(dir);
	presets.retain(|preset| builtin_preset(&preset.name).is_none());
	presets
}

/// Saves `document`'s look as the user preset `name` in `dir` and returns the written preset.
pub fn save_user_preset(dir: &Path, name: &str, document: &TextDocument) -> io::Result<TextStylePreset> {
	let name = validate_name(name)?;
	let preset = TextStylePreset::from_document(name, document);
	preset.save_to_file(&dir.join(preset_filename(name)))?;
	Ok(preset)
}

/// Removes the user preset called `name` from `dir`.
///
/// Returns `Ok(false)` when there is no such preset (and always for built-in names, which are
/// not deletable).
pub fn delete_user_preset(dir: &Path, name: &str) -> io::Result<bool> {
	let name = name.trim();
	if name.is_empty() || builtin_preset(name).is_some() {
		return Ok(false);
	}
	let path = user_preset_path(dir, name);
	if !path.is_file() {
		return Ok(false);
	}
	fs::remove_file(path)?;
	Ok(true)
}

/// File of the user preset called `name`: the `.json` in `dir` holding that name, or else the
/// file the name would be saved as.
pub fn user_preset_path(dir: &Path, name: &str) -> PathBuf {
	let name = name.trim();
	if let Ok(entries) = fs::read_dir(dir) {
		for path in entries.flatten().map(|entry| entry.path()) {
			let is_json = path
				.extension()
				.is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
			if path.is_file()
				&& is_json
				&& TextStylePreset::load_from_file(&path).is_ok_and(|preset| preset.name.trim() == name)
			{
				return path;
			}
		}
	}
	dir.join(preset_filename(name))
}

/// A preset name that can be saved: non-empty and not the name of a built-in preset.
fn validate_name(name: &str) -> io::Result<&str> {
	let name = name.trim();
	if name.is_empty() {
		return Err(io::Error::new(io::ErrorKind::InvalidInput, "a preset needs a name"));
	}
	if builtin_preset(name).is_some() {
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
