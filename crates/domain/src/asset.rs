use nade_core::color::InputColor;
use nade_core::{AssetId, ImageSequence, MediaInfo};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
pub enum AssetType {
	Image,
	Video,
	Audio,
	/// Numbered stills played one per composition frame.
	ImageSequence,
	Composition,
	Folder,
}

impl AssetType {
	/// Infer a media asset type from a file path extension.
	pub fn from_path(path: &Path) -> Option<Self> {
		match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
			"png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "exr" => Some(Self::Image),
			"mov" | "mp4" | "mkv" | "avi" | "webm" | "m4v" => Some(Self::Video),
			"mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" => Some(Self::Audio),
			_ => None,
		}
	}

	pub fn is_media(self) -> bool {
		matches!(self, Self::Image | Self::Video | Self::Audio | Self::ImageSequence)
	}
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Asset {
	id: AssetId,
	kind: AssetType,

	pub name: String,
	pub parent: Option<AssetId>,
	pub children: Vec<AssetId>,
	/// Source media path when this asset was imported from disk.
	pub source_path: Option<PathBuf>,
	/// Probed stream facts (set once the file has been inspected).
	pub media_info: Option<MediaInfo>,
	/// Frames of an image sequence asset (`source_path` is its first frame).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub sequence: Option<ImageSequence>,
	/// Passes of a multi-layer OpenEXR render (`Beauty.Combined`,
	/// `Beauty.Depth`, …) a layer made from this asset can show.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub exr_passes: Vec<String>,
	/// How the footage's pixel values are read into the working space
	/// (After Effects' Interpret Footage). Every layer made from the asset
	/// follows it.
	#[serde(default, skip_serializing_if = "InputColor::is_default")]
	pub color: InputColor,
	/// Frames per second an image sequence plays at (After Effects' Assume
	/// This Frame Rate). `None`: one frame per frame of the composition a
	/// layer was placed in. Set it with [`crate::Project::set_frame_rate`]
	/// so the layers follow.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub frame_rate: Option<f32>,
	/// The footage was not on disk when it was last looked for. Found again
	/// on every run, so not saved.
	#[serde(skip)]
	pub offline: bool,
}

/// The footage an asset reads: what Replace Footage changes.
#[derive(Debug, Clone, PartialEq)]
pub struct Footage {
	/// File read (an image sequence's first frame).
	pub path: PathBuf,
	pub info: MediaInfo,
	pub sequence: Option<ImageSequence>,
	/// Passes of a multi-layer OpenEXR render (empty for anything else).
	pub exr_passes: Vec<String>,
}

impl Footage {
	/// Whether `other` is read from the same place: the same file, or the
	/// same frames of an image sequence (which frames are missing aside).
	pub fn same_place(&self, other: &Footage) -> bool {
		match (&self.sequence, &other.sequence) {
			(Some(sequence), Some(other)) => sequence.same_frames(other),
			(None, None) => self.path == other.path,
			_ => false,
		}
	}

	/// Name an asset imported from this footage gets: the sequence's name,
	/// or the file name without its extension.
	pub fn default_name(&self) -> String {
		match &self.sequence {
			Some(sequence) => sequence.base_name(),
			None => self
				.path
				.file_stem()
				.map(|stem| stem.to_string_lossy().into_owned())
				.unwrap_or_default(),
		}
	}
}

impl Asset {
	pub fn new(id: AssetId, name: String, kind: AssetType, parent: Option<AssetId>) -> Self {
		Self {
			id,
			name,
			kind,
			parent,
			children: Vec::new(),
			source_path: None,
			media_info: None,
			sequence: None,
			exr_passes: Vec::new(),
			color: InputColor::default(),
			frame_rate: None,
			offline: false,
		}
	}

	pub fn id(&self) -> AssetId {
		self.id
	}

	pub fn kind(&self) -> AssetType {
		self.kind
	}

	/// The footage the asset reads, when it was imported from disk.
	pub fn footage(&self) -> Option<Footage> {
		Some(Footage {
			path: self.source_path.clone()?,
			info: self.media_info.unwrap_or_default(),
			sequence: self.sequence.clone(),
			exr_passes: self.exr_passes.clone(),
		})
	}

	/// Reads `footage` from now on. An asset still named after its old
	/// footage takes the new footage's name; one the user renamed keeps its
	/// name.
	pub(crate) fn set_footage(&mut self, footage: Footage) {
		if self.footage().is_some_and(|old| old.default_name() == self.name) {
			self.name = footage.default_name();
		}
		self.source_path = Some(footage.path);
		self.media_info = Some(footage.info);
		self.sequence = footage.sequence;
		self.exr_passes = footage.exr_passes;
		self.offline = false;
	}
}
