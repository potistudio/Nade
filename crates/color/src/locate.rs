//! Finding the color management folder of an installed Blender.
//!
//! AgX and Filmic are built from the lookup tables Blender ships. Nade does
//! not carry them; it reads them from the Blender found here.

use std::path::{Path, PathBuf};

/// Environment variable naming a color management folder to use (one with
/// `luts/` and `filmic/`, as Blender's `datafiles/colormanagement`).
pub const FOLDER_VARIABLE: &str = "NADE_COLOR_MANAGEMENT";

/// The color management folder to read AgX and Filmic from: the one named by
/// [`FOLDER_VARIABLE`], else the folder of the OpenColorIO config named by
/// `OCIO`, else the newest installed Blender's.
pub fn color_management_folder() -> Option<PathBuf> {
	let named = [
		std::env::var_os(FOLDER_VARIABLE).map(PathBuf::from),
		std::env::var_os("OCIO").and_then(|config| Path::new(&config).parent().map(Path::to_path_buf)),
	];
	if let Some(folder) = named.into_iter().flatten().find(|folder| holds_tables(folder)) {
		return Some(folder);
	}
	let mut found: Vec<PathBuf> = install_roots()
		.into_iter()
		.flat_map(|root| version_folders(&root))
		.filter(|folder| holds_tables(folder))
		.collect();
	// 版のフォルダー名（5.3 など）で並べ、いちばん新しい Blender を使う
	found.sort_by_key(|folder| version_key(folder));
	found.pop()
}

/// Has the tables of at least one of AgX and Filmic.
fn holds_tables(folder: &Path) -> bool {
	folder.join("luts/AgX_Base_sRGB.cube").is_file() || folder.join("filmic/filmic_desat_33.cube").is_file()
}

/// `<root>/<version>/datafiles/colormanagement` for every version folder.
fn version_folders(root: &Path) -> Vec<PathBuf> {
	let Ok(entries) = std::fs::read_dir(root) else {
		return Vec::new();
	};
	entries
		.flatten()
		.map(|entry| entry.path().join("datafiles").join("colormanagement"))
		.chain(std::iter::once(root.join("datafiles").join("colormanagement")))
		.collect()
}

/// Folders that may hold Blender's version folders.
fn install_roots() -> Vec<PathBuf> {
	let mut roots = Vec::new();
	// PATH 上の blender（リンクならその先）の隣
	if let Some(path) = std::env::var_os("PATH") {
		for folder in std::env::split_paths(&path) {
			for name in ["blender", "blender.exe"] {
				let binary = folder.join(name);
				if let Ok(binary) = binary.canonicalize()
					&& let Some(parent) = binary.parent()
				{
					roots.push(parent.to_path_buf());
					// macOS: Blender.app/Contents/MacOS/Blender → Contents/Resources
					roots.push(parent.join("../Resources"));
				}
			}
		}
	}
	let home = std::env::var_os("HOME").map(PathBuf::from);
	let mut parents: Vec<PathBuf> = vec![
		"/usr/share/blender".into(),
		"/usr/local/share/blender".into(),
		"/opt".into(),
		"/snap/blender/current".into(),
		"/var/lib/flatpak/app/org.blender.Blender/current/active/files/blender".into(),
		"/Applications".into(),
	];
	if let Some(home) = &home {
		parents.push(home.join(".local/opt"));
		parents.push(home.join(".local/share/flatpak/app/org.blender.Blender/current/active/files/blender"));
		parents.push(home.join("Applications"));
	}
	for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
		if let Some(folder) = std::env::var_os(variable).map(PathBuf::from) {
			parents.push(folder.join("Blender Foundation"));
			parents.push(folder.join("Steam/steamapps/common/Blender"));
		}
	}
	for parent in parents {
		roots.push(parent.clone());
		// /opt/blender-5.3.1-linux-x64、Blender Foundation/Blender 5.3、Blender.app/Contents/Resources など
		if let Ok(entries) = std::fs::read_dir(&parent) {
			for entry in entries.flatten() {
				let name = entry.file_name().to_string_lossy().to_lowercase();
				if name.starts_with("blender") {
					roots.push(entry.path());
					roots.push(entry.path().join("Contents/Resources"));
				}
			}
		}
	}
	roots
}

/// Sort key of a `<version>/datafiles/colormanagement` folder: its version
/// numbers (unknown names sort first).
fn version_key(folder: &Path) -> Vec<u32> {
	folder
		.ancestors()
		.nth(2)
		.and_then(Path::file_name)
		.map(|name| {
			name.to_string_lossy()
				.split('.')
				.map_while(|part| part.parse().ok())
				.collect()
		})
		.unwrap_or_default()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn newer_versions_sort_last() {
		let key = |path: &str| version_key(Path::new(path));
		assert!(key("/b/4.2/datafiles/colormanagement") < key("/b/5.3/datafiles/colormanagement"));
		assert!(key("/b/5.3/datafiles/colormanagement") < key("/b/10.0/datafiles/colormanagement"));
		assert!(key("/b/scripts/datafiles/colormanagement").is_empty());
	}
}
