//! Font discovery, matching, fallback and byte caching.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use fontdb::{Database, ID, Source, Style};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::string::StringId;
use skrifa::{FontRef, GlyphId, MetadataProvider};

pub use crate::color_font::{ColorGlyphFormat, has_color_tables};
use crate::model::font::font_family_from_legacy_path;
use crate::model::font::{DEFAULT_FONT_FAMILY, FontSpec, FontTag, is_bundled_font_path};
use crate::shaper::{is_default_ignorable, shape_glyph_ids};

/// Shared, immutable font file contents.
///
/// Large font files inside the operating system's read-only font directories are memory mapped
/// (a 180 MB emoji collection costs address space only, and pages of tables that are never read
/// are never loaded); every other file is read onto the heap once, and embedded fonts point
/// straight at the binary. Cloning shares the same bytes; two `FontBytes` are the same face data
/// exactly when [`FontBytes::address`] is equal.
#[derive(Clone)]
pub struct FontBytes {
	data: Arc<dyn AsRef<[u8]> + Send + Sync>,
	mapped: bool,
}

/// Reads `file` from its start to the end. `len` (the size from its metadata) only sizes the
/// buffer up front, capped so a bogus size never reserves an unbounded allocation.
fn read_whole_file(file: &mut std::fs::File, len: u64) -> std::io::Result<Vec<u8>> {
	use std::io::{Read, Seek, SeekFrom};
	const MAX_RESERVE: u64 = 256 * 1024 * 1024;
	file.seek(SeekFrom::Start(0))?;
	let mut bytes = Vec::with_capacity(usize::try_from(len.min(MAX_RESERVE)).unwrap_or(0));
	file.read_to_end(&mut bytes)?;
	Ok(bytes)
}

impl FontBytes {
	/// Bytes owned on the heap (tests, fonts built at run time).
	pub fn from_vec(bytes: Vec<u8>) -> Self {
		Self {
			data: Arc::new(bytes),
			mapped: false,
		}
	}

	/// Bytes compiled into the binary: never copied.
	pub fn from_static(bytes: &'static [u8]) -> Self {
		Self {
			data: Arc::new(bytes),
			mapped: false,
		}
	}

	/// Loads the font file at `path`: memory mapped when it is a large file in an OS-managed,
	/// read-only font directory ([`MIN_MAPPED_FONT_BYTES`], [`is_system_readonly_font_path`]),
	/// otherwise read onto the heap (also the fallback when mapping fails). The file is opened
	/// once; its canonical path only decides whether it may be mapped.
	pub fn from_file(path: &Path) -> std::io::Result<Self> {
		let mut file = std::fs::File::open(path)?;
		let len = file.metadata()?.len();
		// Without a canonical path (`..` components or links unresolved) the file's directory is
		// unknown: never map it.
		let Ok(canonical) = path.canonicalize() else {
			return read_whole_file(&mut file, len).map(Self::from_vec);
		};
		if len < MIN_MAPPED_FONT_BYTES || !is_system_readonly_font_path(&canonical) {
			return read_whole_file(&mut file, len).map(Self::from_vec);
		}
		// SAFETY: a mapping is only UB-free while nobody truncates or rewrites the file in place.
		// Long-lived mappings made here are restricted to files of at least
		// `MIN_MAPPED_FONT_BYTES` in the read-only OS font directories above, which only the
		// system (updates and asset downloads, replacing files by rename, which keeps the mapped
		// inode alive) writes; user and project font files, which apps and users edit freely, are
		// always heap copies. (`fontdb::Database::with_face_data` maps files on its own, but only
		// transiently while checking fallback charmaps, never for the lifetime of a `FontBytes`.)
		match unsafe { memmap2::Mmap::map(&file) } {
			Ok(map) => Ok(Self {
				data: Arc::new(map),
				mapped: true,
			}),
			Err(error) => {
				tracing::debug!("Cannot map font {}: {error}; reading it", path.display());
				read_whole_file(&mut file, len).map(Self::from_vec)
			}
		}
	}

	/// The bytes of a `fontdb` source that already holds its data in memory.
	fn from_shared(data: Arc<dyn AsRef<[u8]> + Send + Sync>) -> Self {
		Self { data, mapped: false }
	}

	pub fn as_slice(&self) -> &[u8] {
		(*self.data).as_ref()
	}

	/// The bytes are a memory map of a file (not a heap copy).
	pub fn is_mapped(&self) -> bool {
		self.mapped
	}

	/// Identity of the shared bytes (stable while any clone is alive).
	pub fn address(&self) -> usize {
		Arc::as_ptr(&self.data).cast::<()>() as usize
	}
}

impl std::ops::Deref for FontBytes {
	type Target = [u8];

	fn deref(&self) -> &[u8] {
		self.as_slice()
	}
}

impl AsRef<[u8]> for FontBytes {
	fn as_ref(&self) -> &[u8] {
		self.as_slice()
	}
}

impl fmt::Debug for FontBytes {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("FontBytes")
			.field("len", &self.as_slice().len())
			.field("mapped", &self.mapped)
			.finish()
	}
}

/// Smaller font files are read onto the heap: mapping saves little for them.
pub const MIN_MAPPED_FONT_BYTES: u64 = 16 * 1024 * 1024;

/// `path` (already canonical) lies inside a font directory managed read-only by the operating
/// system: `/System/Library/Fonts` and `/System/Library/AssetsV2` on macOS,
/// `/usr/share/fonts` and `/usr/local/share/fonts` on Linux, `%SystemRoot%\Fonts` on Windows.
pub fn is_system_readonly_font_path(path: &Path) -> bool {
	#[cfg(target_os = "macos")]
	{
		path.starts_with("/System/Library/Fonts") || path.starts_with("/System/Library/AssetsV2")
	}
	#[cfg(windows)]
	{
		let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
		let normalize = |path: &Path| {
			let text = path.to_string_lossy().replace('/', "\\").to_lowercase();
			// `canonicalize` yields verbatim (`\\?\C:\…`) paths.
			text.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(text)
		};
		let fonts = normalize(&root.join("Fonts"));
		let path = normalize(path);
		path.strip_prefix(fonts.as_str())
			.is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
	}
	#[cfg(all(unix, not(target_os = "macos")))]
	{
		path.starts_with("/usr/share/fonts") || path.starts_with("/usr/local/share/fonts")
	}
	#[cfg(not(any(unix, windows)))]
	{
		let _ = path;
		false
	}
}

/// Bundled fonts compiled into the binary, keyed by their path inside `assets/fonts`.
/// The first entry is the default font every lookup can fall back to.
static EMBEDDED_FONTS: &[(&str, &[u8])] = &[
	(
		"Rubik/Rubik_regular.ttf",
		include_bytes!(concat!(
			env!("CARGO_MANIFEST_DIR"),
			"/../../assets/fonts/Rubik/Rubik_regular.ttf"
		)),
	),
	(
		"Inter/Inter_regular.otf",
		include_bytes!(concat!(
			env!("CARGO_MANIFEST_DIR"),
			"/../../assets/fonts/Inter/Inter_regular.otf"
		)),
	),
	(
		"JetBrainsMono/JetBrainsMono-Regular.ttf",
		include_bytes!(concat!(
			env!("CARGO_MANIFEST_DIR"),
			"/../../assets/fonts/JetBrainsMono/JetBrainsMono-Regular.ttf"
		)),
	),
];

const FONT_EXTENSIONS: &[&str] = &["ttf", "otf", "ttc", "otc"];

/// Families tried for Japanese / CJK characters before scanning every font.
const CJK_FALLBACK_FAMILIES: &[&str] = &[
	"Hiragino Sans",
	"Hiragino Kaku Gothic ProN",
	"Hiragino Kaku Gothic Pro",
	"Yu Gothic",
	"YuGothic",
	"Noto Sans JP",
	"Noto Sans CJK JP",
	"Source Han Sans JP",
	"Meiryo",
	"MS Gothic",
	"PingFang SC",
	"Apple SD Gothic Neo",
	"Noto Sans CJK SC",
	"Noto Sans",
];

/// Families tried for every other character before scanning every font.
const COMMON_FALLBACK_FAMILIES: &[&str] = &[
	"Rubik",
	"Inter",
	"Noto Sans",
	"Helvetica Neue",
	"Arial",
	"Segoe UI",
	"DejaVu Sans",
	"Arial Unicode MS",
	"Apple Symbols",
	"Segoe UI Symbol",
	"Apple Color Emoji",
	"Segoe UI Emoji",
	"Noto Color Emoji",
];

/// Families tried first for characters shown as emoji ([`FontCatalog::resolve_emoji`]).
const EMOJI_FALLBACK_FAMILIES: &[&str] = &[
	"Apple Color Emoji",
	"Segoe UI Emoji",
	"Noto Color Emoji",
	"Twemoji",
	"Twitter Color Emoji",
	"JoyPixels",
	"OpenMoji Color",
];

/// Identity of a loaded face, stable for the lifetime of a catalog.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FontKey {
	/// A face known to the catalog's database.
	Database(ID),
	/// A font file loaded through [`FontSpec::custom_path`].
	File { path: PathBuf, index: u32 },
}

/// The bytes of one face, ready for shaping and outlining.
#[derive(Clone)]
pub struct ResolvedFontData {
	pub key: FontKey,
	pub data: FontBytes,
	pub face_index: u32,
}

impl ResolvedFontData {
	pub fn font_ref(&self) -> Option<FontRef<'_>> {
		FontRef::from_index(&self.data, self.face_index).ok()
	}

	/// Nominal glyph id of `ch`, `None` when the font has no glyph for it.
	pub fn glyph_id(&self, ch: char) -> Option<u32> {
		self.font_ref().and_then(|font| nominal_glyph(&font, ch))
	}

	pub fn has_glyph(&self, ch: char) -> bool {
		self.glyph_id(ch).is_some()
	}

	/// The face has a glyph for `ch` that the text renderer can draw: a non-empty outline, a
	/// color glyph ([`ColorGlyphFormat`]), or any glyph for characters drawn without ink
	/// ([`is_inkless`]). Monochrome bitmap glyphs (`EBDT`) without an outline do not count.
	pub fn can_draw(&self, ch: char) -> bool {
		self.font_ref().is_some_and(|font| can_draw(&font, ch))
	}

	/// The face draws `ch` in colors of its own.
	pub fn draws_in_color(&self, ch: char) -> bool {
		self.font_ref().is_some_and(|font| draws_in_color(&font, ch))
	}
}

impl PartialEq for ResolvedFontData {
	fn eq(&self, other: &Self) -> bool {
		self.key == other.key && self.face_index == other.face_index
	}
}

impl fmt::Debug for ResolvedFontData {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("ResolvedFontData")
			.field("key", &self.key)
			.field("face_index", &self.face_index)
			.field("bytes", &self.data.len())
			.finish()
	}
}

/// Result of [`FontCatalog::resolve_font`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFont {
	pub data: ResolvedFontData,
	pub family: String,
	pub weight: u16,
	pub italic: bool,
	pub postscript_name: String,
	/// The requested path / family was not found and a fallback face was used instead.
	pub is_missing: bool,
}

/// A family and the other names its faces give it, such as the Japanese `A P-OTF A1ゴシック Std`
/// of `A P-OTF A1Gothic Std`, so a search finds it under either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFamilyNames {
	/// The catalog's name (each face's first, usually English, family name).
	pub family: String,
	/// The other names, in the order the faces list them.
	pub localized: Vec<String>,
}

/// One face of a family, for weight / style pickers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FontVariantInfo {
	pub weight: u16,
	pub italic: bool,
	pub postscript_name: String,
}

/// One variable font axis, in user coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct VariableAxisInfo {
	pub tag: FontTag,
	pub name: String,
	pub min_value: f32,
	pub default_value: f32,
	pub max_value: f32,
	/// Flagged hidden in `fvar`: not meant for direct user control.
	pub hidden: bool,
}

/// A font file loaded from [`FontSpec::custom_path`] that is not in the database.
#[derive(Debug, Clone)]
struct CustomFace {
	path: PathBuf,
	data: FontBytes,
	family: String,
	weight: u16,
	italic: bool,
	postscript_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CharCacheKey {
	primary: FontKey,
	primary_index: u32,
	fallback_families: Vec<String>,
	ch: char,
}

/// `(FontBytes::address, face index, emoji)`.
type FaceEmojiKey = (usize, u32, Box<[char]>);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct EmojiCacheKey {
	chars: Box<[char]>,
	fallback_families: Box<[String]>,
}

/// Every font the app can use: system fonts plus the bundled `assets/fonts`.
///
/// Thread safe; lookups cache font bytes, custom files and fallback decisions.
pub struct FontCatalog {
	/// Unique per catalog instance (never reused), so caches keyed by it never mix catalogs.
	id: u64,
	db: Database,
	/// Normalized family name (every localized name) → faces.
	family_index: HashMap<String, Vec<ID>>,
	/// Canonical file path → faces loaded from it.
	path_index: HashMap<PathBuf, Vec<ID>>,
	bundled_dir: Option<PathBuf>,
	default_font: ResolvedFont,
	data_by_id: RwLock<HashMap<ID, FontBytes>>,
	data_by_path: RwLock<HashMap<PathBuf, FontBytes>>,
	custom_faces: RwLock<HashMap<PathBuf, Option<Arc<CustomFace>>>>,
	char_cache: RwLock<HashMap<CharCacheKey, Option<ResolvedFontData>>>,
	/// [`ResolvedFontData::can_draw`] of primary faces with bitmap / color tables, keyed by
	/// `(FontBytes::address, face index, character)`.
	drawable_cache: RwLock<HashMap<(usize, u32, char), bool>>,
	/// [`font_has_bitmap_or_color_tables`] per `(FontBytes::address, face index)`.
	color_table_cache: RwLock<HashMap<(usize, u32), bool>>,
	/// [`FontCatalog::resolve_text_form`] results.
	text_form_cache: RwLock<HashMap<CharCacheKey, Option<ResolvedFontData>>>,
	/// [`FontCatalog::resolve_emoji`] results per emoji and fallback families.
	emoji_cache: RwLock<HashMap<EmojiCacheKey, Option<ResolvedFontData>>>,
	/// [`draws_emoji`] of primary faces.
	emoji_drawable_cache: RwLock<HashMap<FaceEmojiKey, bool>>,
	/// First face covering a character, with color glyphs (`true`) or without.
	scan_cache: RwLock<HashMap<(char, bool), Option<ID>>>,
	/// [`FontCatalog::is_emoji_font`] per `(FontBytes::address, face index)`.
	emoji_font_cache: RwLock<HashMap<(usize, u32), bool>>,
	scan_order: OnceLock<Vec<ID>>,
	/// `wght` axis range of each face looked at so far (`None`: no weight axis).
	weight_ranges: RwLock<HashMap<ID, Option<(u16, u16)>>>,
}

impl fmt::Debug for FontCatalog {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("FontCatalog")
			.field("faces", &self.db.len())
			.field("bundled_dir", &self.bundled_dir)
			.finish_non_exhaustive()
	}
}

impl FontCatalog {
	/// Process wide catalog with system and bundled fonts, loaded on first use.
	pub fn global() -> &'static Self {
		static GLOBAL: OnceLock<FontCatalog> = OnceLock::new();
		GLOBAL.get_or_init(Self::with_system_fonts)
	}

	/// System fonts plus bundled fonts (a fresh, non-shared catalog).
	pub fn with_system_fonts() -> Self {
		Self::build(true)
	}

	/// Bundled fonts only: deterministic across machines (tests, render farms).
	pub fn with_bundled_only() -> Self {
		Self::build(false)
	}

	fn build(load_system: bool) -> Self {
		let mut db = Database::new();
		let bundled_dir = find_bundled_dir();
		let mut data_by_id = HashMap::new();
		let mut embedded_paths: HashMap<PathBuf, Vec<ID>> = HashMap::new();
		let mut default_id = None;

		for (relative, bytes) in EMBEDDED_FONTS {
			// One shared, uncopied view of the embedded bytes for the database and the catalog.
			let shared: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(*bytes);
			let data = FontBytes::from_shared(shared.clone());
			let ids: Vec<ID> = db.load_font_source(Source::Binary(shared)).into_iter().collect();
			for id in &ids {
				data_by_id.insert(*id, data.clone());
			}
			default_id = default_id.or_else(|| ids.first().copied());
			if let Some(path) = bundled_dir
				.as_ref()
				.and_then(|dir| dir.join(relative).canonicalize().ok())
			{
				embedded_paths.entry(path).or_default().extend(ids);
			}
		}

		if let Some(dir) = &bundled_dir {
			let mut files = Vec::new();
			collect_font_files(dir, &mut files);
			files.sort();
			for file in files {
				let canonical = file.canonicalize().unwrap_or_else(|_| file.clone());
				if embedded_paths.contains_key(&canonical) {
					continue;
				}
				if let Err(error) = db.load_font_file(&file) {
					tracing::warn!("Failed to load bundled font {}: {error}", file.display());
				}
			}
		}
		if load_system {
			db.load_system_fonts();
		}

		let mut family_index: HashMap<String, Vec<ID>> = HashMap::new();
		let mut path_index = embedded_paths;
		for face in db.faces() {
			for (name, _) in &face.families {
				let ids = family_index.entry(normalize_family(name)).or_default();
				if !ids.contains(&face.id) {
					ids.push(face.id);
				}
			}
			if let Some(path) = source_path(&face.source) {
				let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
				path_index.entry(canonical).or_default().push(face.id);
			}
		}

		let default_id = default_id.expect("the embedded default font is a valid font file");
		let default_font = face_to_resolved(&db, default_id, data_by_id[&default_id].clone(), false)
			.expect("the embedded default font is in the database");
		tracing::debug!(
			"Font catalog ready: {} faces, bundled dir {:?}",
			db.len(),
			bundled_dir.as_deref()
		);

		static NEXT_ID: AtomicU64 = AtomicU64::new(0);
		Self {
			id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
			db,
			family_index,
			path_index,
			bundled_dir,
			default_font,
			data_by_id: RwLock::new(data_by_id),
			data_by_path: RwLock::new(HashMap::new()),
			custom_faces: RwLock::new(HashMap::new()),
			char_cache: RwLock::new(HashMap::new()),
			drawable_cache: RwLock::new(HashMap::new()),
			color_table_cache: RwLock::new(HashMap::new()),
			scan_cache: RwLock::new(HashMap::new()),
			emoji_font_cache: RwLock::new(HashMap::new()),
			text_form_cache: RwLock::new(HashMap::new()),
			emoji_cache: RwLock::new(HashMap::new()),
			emoji_drawable_cache: RwLock::new(HashMap::new()),
			scan_order: OnceLock::new(),
			weight_ranges: RwLock::new(HashMap::new()),
		}
	}

	/// Identity of this catalog instance, unique for the process lifetime. Two catalogs never share
	/// an id, even after one is dropped.
	pub fn id(&self) -> u64 {
		self.id
	}

	/// The underlying database (for code that needs raw face info).
	pub fn database(&self) -> &Database {
		&self.db
	}

	/// The `assets/fonts` directory that was found, if any.
	pub fn bundled_dir(&self) -> Option<&Path> {
		self.bundled_dir.as_deref()
	}

	/// The font used when nothing else matches (bundled Rubik).
	pub fn default_font(&self) -> &ResolvedFont {
		&self.default_font
	}

	/// Every family name, deduplicated and sorted. Hidden system families (`.SF…`) are omitted.
	pub fn families(&self) -> Vec<String> {
		self.family_names().into_iter().map(|names| names.family).collect()
	}

	/// Every family with its localized names, sorted like [`Self::families`].
	pub fn family_names(&self) -> Vec<FontFamilyNames> {
		group_family_names(
			self.db
				.faces()
				.map(|face| face.families.iter().map(|(name, _)| name.as_str())),
		)
	}

	/// The catalog's spelling of `family`, matched ignoring case, spaces and punctuation.
	pub fn canonical_family_name(&self, family: &str) -> Option<String> {
		let id = *self.family_index.get(&normalize_family(family))?.first()?;
		self.db
			.face(id)
			.and_then(|face| face.families.first())
			.map(|(name, _)| name.clone())
	}

	/// Faces of `family`, sorted upright first then by weight.
	pub fn variants_for_family(&self, family: &str) -> Vec<FontVariantInfo> {
		let Some(ids) = self.family_index.get(&normalize_family(family)) else {
			return Vec::new();
		};
		let mut variants: Vec<FontVariantInfo> = ids
			.iter()
			.filter_map(|id| self.db.face(*id))
			.map(|face| FontVariantInfo {
				weight: face.weight.0,
				italic: face.style != Style::Normal,
				postscript_name: face.post_script_name.clone(),
			})
			.collect();
		variants
			.sort_by(|a, b| (a.italic, a.weight, &a.postscript_name).cmp(&(b.italic, b.weight, &b.postscript_name)));
		variants.dedup();
		variants
	}

	/// Variable axes of the face `spec` resolves to (empty for static fonts).
	pub fn variable_axes(&self, spec: &FontSpec) -> Vec<VariableAxisInfo> {
		let resolved = self.resolve_font(spec);
		let Some(font) = resolved.data.font_ref() else {
			return Vec::new();
		};
		font.axes()
			.iter()
			.map(|axis| {
				let tag = FontTag::from_bytes(axis.tag().to_be_bytes());
				let name = font
					.localized_strings(axis.name_id())
					.english_or_first()
					.map(|name| name.to_string())
					.filter(|name| !name.is_empty())
					.unwrap_or_else(|| tag.as_str().trim().to_string());
				VariableAxisInfo {
					tag,
					name,
					min_value: axis.min_value(),
					default_value: axis.default_value(),
					max_value: axis.max_value(),
					hidden: axis.is_hidden(),
				}
			})
			.collect()
	}

	/// The face for `spec`: `custom_path`, then `family`, then `fallback_families`, then the
	/// default font. `is_missing` is set whenever the requested font itself was not found.
	pub fn resolve_font(&self, spec: &FontSpec) -> ResolvedFont {
		let weight = spec.clamped_weight();
		if let Some(path) = &spec.custom_path
			&& let Some(font) = self.resolve_path(path, weight, spec.italic)
		{
			return font;
		}
		if let Some(font) = self.resolve_family(&spec.family, weight, spec.italic) {
			return font;
		}
		tracing::debug!("Font family {:?} not found, falling back", spec.family);
		let fallback = spec
			.fallback_families
			.iter()
			.find_map(|family| self.resolve_family(family, weight, spec.italic))
			.or_else(|| self.resolve_family(DEFAULT_FONT_FAMILY, weight, spec.italic));
		let mut font = fallback.unwrap_or_else(|| self.default_font.clone());
		font.is_missing = true;
		font
	}

	/// A face that can draw `ch` ([`ResolvedFontData::can_draw`]): the primary font, its
	/// `fallback_families`, well known system / bundled families, then any font in the catalog.
	/// `None` if nothing covers `ch` with a glyph the text renderer can draw. Control characters
	/// always map to the primary font.
	///
	/// Resolves `primary` first (which may touch the file system for custom paths); callers that
	/// already hold the resolved face should use [`FontCatalog::resolve_for_char_with_primary`].
	pub fn resolve_for_char(&self, ch: char, primary: &FontSpec) -> Option<ResolvedFontData> {
		let primary_font = self.resolve_font(primary);
		self.resolve_for_char_with_primary(ch, &primary_font.data, &primary.fallback_families)
	}

	/// [`FontCatalog::resolve_for_char`] with an already resolved primary face: never resolves a
	/// [`FontSpec`] or touches the file system. Fallback faces are matched to the primary face's
	/// weight and slant. Decisions are cached per primary face, fallback list and character.
	pub fn resolve_for_char_with_primary(
		&self,
		ch: char,
		primary: &ResolvedFontData,
		fallback_families: &[String],
	) -> Option<ResolvedFontData> {
		if ch.is_control() || self.primary_can_draw(primary, ch) {
			return Some(primary.clone());
		}
		let key = CharCacheKey {
			primary: primary.key.clone(),
			primary_index: primary.face_index,
			fallback_families: fallback_families.to_vec(),
			ch,
		};
		if let Some(cached) = read_lock(&self.char_cache).get(&key) {
			return cached.clone();
		}
		let (weight, italic) = self.face_style(&primary.key);
		let found = self.find_fallback(ch, fallback_families, weight, italic);
		write_lock(&self.char_cache).insert(key, found.clone());
		found
	}

	/// A face drawing `chars` (one emoji: a base with its modifiers, selectors and joiners) as an
	/// emoji: those of the user's `fallback_families` that draw it in color or are emoji fonts,
	/// then the color emoji fonts of the system. `None` when no such font is installed; callers
	/// then fall back like for any other character. Decisions are cached.
	pub fn resolve_emoji(&self, chars: &[char], fallback_families: &[String]) -> Option<ResolvedFontData> {
		let key = EmojiCacheKey {
			chars: chars.into(),
			fallback_families: fallback_families.into(),
		};
		if let Some(cached) = read_lock(&self.emoji_cache).get(&key) {
			return cached.clone();
		}
		let found = self.find_emoji(chars, fallback_families);
		write_lock(&self.emoji_cache).insert(key, found.clone());
		found
	}

	fn find_emoji(&self, chars: &[char], fallback_families: &[String]) -> Option<ResolvedFontData> {
		let draws_all = |id: &ID| self.check_face(*id, |font| draws_emoji(font, chars));
		let chosen = fallback_families
			.iter()
			.filter_map(|family| self.best_face_id(family, 400, false))
			.filter(draws_all)
			.filter_map(|id| self.face_data_for(id))
			.find(|font| chars.iter().any(|ch| font.draws_in_color(*ch)) || self.is_emoji_font(font));
		chosen.or_else(|| {
			EMOJI_FALLBACK_FAMILIES
				.iter()
				.filter_map(|family| self.best_face_id(family, 400, false))
				.find(draws_all)
				.and_then(|id| self.face_data_for(id))
		})
	}

	/// The primary face draws `chars` (one emoji, see [`Self::resolve_emoji`]) as an emoji: it is
	/// an emoji font or draws the base in color. `primary` as in [`Self::primary_can_draw`].
	pub fn primary_draws_emoji(&self, primary: &ResolvedFontData, chars: &[char]) -> bool {
		let has_emoji = |base: &char| primary.draws_in_color(*base) || self.is_emoji_font(primary);
		if !chars.first().is_some_and(has_emoji) {
			return false;
		}
		let key = (primary.data.address(), primary.face_index, chars.into());
		if let Some(cached) = read_lock(&self.emoji_drawable_cache).get(&key) {
			return *cached;
		}
		let drawable = primary.font_ref().is_some_and(|font| draws_emoji(&font, chars));
		write_lock(&self.emoji_drawable_cache).insert(key, drawable);
		drawable
	}

	/// A face drawing `ch` as text (not in color), for a primary font that only has an emoji.
	/// Decisions are cached.
	pub fn resolve_text_form(
		&self,
		ch: char,
		primary: &ResolvedFontData,
		fallback_families: &[String],
	) -> Option<ResolvedFontData> {
		let key = CharCacheKey {
			primary: primary.key.clone(),
			primary_index: primary.face_index,
			fallback_families: fallback_families.to_vec(),
			ch,
		};
		if let Some(cached) = read_lock(&self.text_form_cache).get(&key) {
			return cached.clone();
		}
		let (weight, italic) = self.face_style(&primary.key);
		let found = self
			.fallback_families(ch, fallback_families)
			.filter_map(|family| self.best_face_id(family, weight, italic))
			.find(|id| self.face_draws_plain(*id, ch))
			.or_else(|| self.scan_for_char(ch, false))
			.and_then(|id| self.face_data_for(id));
		write_lock(&self.text_form_cache).insert(key, found.clone());
		found
	}

	/// The font is made for emoji: it draws them in color, or is named after them (such as the
	/// monochrome "Noto Emoji"). Text fonts that happen to have a few are not.
	pub fn is_emoji_font(&self, font: &ResolvedFontData) -> bool {
		const SAMPLE: char = '\u{1F600}';
		let face = (font.data.address(), font.face_index);
		if let Some(known) = read_lock(&self.emoji_font_cache).get(&face) {
			return *known;
		}
		let is_named_emoji = || {
			let font = font.font_ref()?;
			let name = localized(&font, StringId::FAMILY_NAME)?;
			Some(name.to_lowercase().contains("emoji"))
		};
		let is_emoji = font.draws_in_color(SAMPLE) || (font.can_draw(SAMPLE) && is_named_emoji().unwrap_or_default());
		write_lock(&self.emoji_font_cache).insert(face, is_emoji);
		is_emoji
	}

	/// [`ResolvedFontData::can_draw`] of a primary face. Pure vector faces decide from the
	/// charmap alone; faces with bitmap / color tables are cached per face and character. Keys are
	/// the shared byte address, so lookups never clone the face's path.
	///
	/// `primary` must be a face resolved by this catalog, whose [`FontBytes`] the catalog keeps
	/// alive for its whole lifetime: the address key is only unique while those bytes are never
	/// freed, since a dropped allocation's address can be reused by an unrelated face.
	pub fn primary_can_draw(&self, primary: &ResolvedFontData, ch: char) -> bool {
		if !primary.has_glyph(ch) {
			return false;
		}
		if is_inkless(ch) {
			return true;
		}
		let address = primary.data.address();
		let face = (address, primary.face_index);
		let has_color = read_lock(&self.color_table_cache).get(&face).copied();
		let has_color = has_color.unwrap_or_else(|| {
			let has_color = primary
				.font_ref()
				.is_some_and(|font| font_has_bitmap_or_color_tables(&font));
			write_lock(&self.color_table_cache).insert(face, has_color);
			has_color
		});
		if !has_color {
			return true;
		}
		let key = (address, primary.face_index, ch);
		if let Some(cached) = read_lock(&self.drawable_cache).get(&key) {
			return *cached;
		}
		let drawable = primary.can_draw(ch);
		write_lock(&self.drawable_cache).insert(key, drawable);
		drawable
	}

	/// `(weight, italic)` of a loaded face (`(400, false)` when unknown).
	fn face_style(&self, key: &FontKey) -> (u16, bool) {
		match key {
			FontKey::Database(id) => self
				.db
				.face(*id)
				.map_or((400, false), |face| (face.weight.0, face.style != Style::Normal)),
			FontKey::File { path, .. } => read_lock(&self.custom_faces)
				.get(path)
				.and_then(Option::as_ref)
				.map_or((400, false), |face| (face.weight, face.italic)),
		}
	}

	fn find_fallback(
		&self,
		ch: char,
		fallback_families: &[String],
		weight: u16,
		italic: bool,
	) -> Option<ResolvedFontData> {
		let best = |family: &str| self.best_face_id(family, weight, italic);
		// A color font the user picked is fine for anything but the emoji form of a symbol.
		let chosen = fallback_families
			.iter()
			.filter_map(|family| best(family))
			.filter(|id| self.face_has_glyph(*id, ch))
			.filter_map(|id| self.face_data_for(id))
			.find(|font| !font.draws_in_color(ch) || !self.is_emoji_font(font));
		if chosen.is_some() {
			return chosen;
		}
		// Emoji ask for their font first (`resolve_emoji`); here an emoji is the last resort.
		let id = self
			.fallback_families(ch, &[])
			.filter_map(best)
			.find(|id| self.face_draws_plain(*id, ch))
			.or_else(|| self.scan_for_char(ch, false))
			.or_else(|| {
				self.fallback_families(ch, fallback_families)
					.filter_map(best)
					.find(|id| self.face_has_glyph(*id, ch))
			})
			.or_else(|| self.scan_for_char(ch, true))?;
		self.face_data_for(id)
	}

	/// The user's families, then the usual ones for `ch`.
	fn fallback_families<'a>(&self, ch: char, chosen: &'a [String]) -> impl Iterator<Item = &'a str> + use<'a> {
		let preferred: &'static [&'static str] = if is_cjk(ch) {
			CJK_FALLBACK_FAMILIES
		} else {
			COMMON_FALLBACK_FAMILIES
		};
		chosen.iter().map(String::as_str).chain(preferred.iter().copied())
	}

	/// First face (in a deterministic order) covering `ch`, cached per character. Faces that draw
	/// it in color only count with `allow_color`.
	fn scan_for_char(&self, ch: char, allow_color: bool) -> Option<ID> {
		let key = (ch, allow_color);
		if let Some(cached) = read_lock(&self.scan_cache).get(&key) {
			return *cached;
		}
		let order = self.scan_order.get_or_init(|| {
			let mut faces: Vec<_> = self.db.faces().collect();
			faces.sort_by_key(|face| {
				(
					face.style != Style::Normal,
					face.weight.0.abs_diff(400),
					face.families.first().map(|(name, _)| name.to_lowercase()),
					face.post_script_name.clone(),
				)
			});
			faces.into_iter().map(|face| face.id).collect()
		});
		let found = order.iter().copied().find(|id| {
			if allow_color {
				self.face_has_glyph(*id, ch)
			} else {
				self.face_draws_plain(*id, ch)
			}
		});
		write_lock(&self.scan_cache).insert(key, found);
		found
	}

	fn resolve_family(&self, family: &str, weight: u16, italic: bool) -> Option<ResolvedFont> {
		let id = self.best_face_id(family, weight, italic)?;
		self.font_for_id(id)
	}

	fn best_face_id(&self, family: &str, weight: u16, italic: bool) -> Option<ID> {
		let ids = self.family_index.get(&normalize_family(family))?;
		self.best_of(ids, weight, italic)
	}

	/// The face of `ids` closest to `weight` / `italic`. A variable face draws every weight of
	/// its `wght` range, so it beats a static face of the same family (a bundled Regular next to
	/// the installed variable font, say).
	fn best_of(&self, ids: &[ID], weight: u16, italic: bool) -> Option<ID> {
		ids.iter()
			.filter_map(|id| self.db.face(*id))
			.min_by_key(|face| {
				face_score(
					face.weight.0,
					face.style != Style::Normal,
					self.weight_range(face.id),
					weight,
					italic,
				)
			})
			.map(|face| face.id)
	}

	/// The `wght` axis range of face `id`, read once per face.
	fn weight_range(&self, id: ID) -> Option<(u16, u16)> {
		if let Some(range) = read_lock(&self.weight_ranges).get(&id) {
			return *range;
		}
		let range = self
			.db
			.with_face_data(id, |data, index| {
				let font = FontRef::from_index(data, index).ok()?;
				let axis = font
					.axes()
					.iter()
					.find(|axis| axis.tag().to_be_bytes() == FontTag::WEIGHT.to_bytes())?;
				let to_weight = |value: f32| value.round().clamp(1.0, 1000.0) as u16;
				Some((to_weight(axis.min_value()), to_weight(axis.max_value())))
			})
			.flatten();
		write_lock(&self.weight_ranges).insert(id, range);
		range
	}

	fn resolve_path(&self, path: &Path, weight: u16, italic: bool) -> Option<ResolvedFont> {
		for candidate in self.path_candidates(path) {
			let Ok(canonical) = candidate.canonicalize() else {
				continue;
			};
			if let Some(ids) = self.path_index.get(&canonical) {
				let best = self.best_of(ids, weight, italic);
				if let Some(font) = best.and_then(|id| self.font_for_id(id)) {
					return Some(font);
				}
			}
			if let Some(face) = self.custom_face(&canonical) {
				return Some(ResolvedFont {
					data: ResolvedFontData {
						key: FontKey::File {
							path: face.path.clone(),
							index: 0,
						},
						data: face.data.clone(),
						face_index: 0,
					},
					family: face.family.clone(),
					weight: face.weight,
					italic: face.italic,
					postscript_name: face.postscript_name.clone(),
					is_missing: false,
				});
			}
		}
		tracing::debug!("Font file {} not found", path.display());
		None
	}

	/// Where a (possibly legacy, project relative) font path may live.
	fn path_candidates(&self, path: &Path) -> Vec<PathBuf> {
		let mut candidates = vec![path.to_path_buf()];
		if path.is_absolute() {
			return candidates;
		}
		let text = path.to_string_lossy().replace('\\', "/");
		if is_bundled_font_path(&text)
			&& let Some(dir) = &self.bundled_dir
		{
			let inside = text.trim_start_matches("./").trim_start_matches("assets/fonts/");
			candidates.push(dir.join(inside));
		}
		candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(path));
		candidates
	}

	fn custom_face(&self, canonical: &Path) -> Option<Arc<CustomFace>> {
		if let Some(cached) = read_lock(&self.custom_faces).get(canonical) {
			return cached.clone();
		}
		let face = self.load_path_bytes(canonical).and_then(|data| {
			let font = FontRef::from_index(&data, 0).ok()?;
			let attributes = font.attributes();
			let family = localized(&font, StringId::TYPOGRAPHIC_FAMILY_NAME)
				.or_else(|| localized(&font, StringId::FAMILY_NAME))
				.unwrap_or_else(|| font_family_from_legacy_path(&canonical.to_string_lossy()));
			let postscript_name = localized(&font, StringId::POSTSCRIPT_NAME).unwrap_or_default();
			Some(Arc::new(CustomFace {
				path: canonical.to_path_buf(),
				family,
				weight: attributes.weight.value().round().clamp(1.0, 1000.0) as u16,
				italic: attributes.style != skrifa::attribute::Style::Normal,
				postscript_name,
				data: data.clone(),
			}))
		});
		// A concurrent first load may have won: everyone shares the face the catalog keeps.
		write_lock(&self.custom_faces)
			.entry(canonical.to_path_buf())
			.or_insert(face)
			.clone()
	}

	fn font_for_id(&self, id: ID) -> Option<ResolvedFont> {
		let data = self.face_bytes(id)?;
		face_to_resolved(&self.db, id, data, false)
	}

	fn face_data_for(&self, id: ID) -> Option<ResolvedFontData> {
		self.font_for_id(id).map(|font| font.data)
	}

	/// Fallback candidate check ([`can_draw`]).
	fn face_has_glyph(&self, id: ID, ch: char) -> bool {
		self.check_face(id, |font| can_draw(font, ch))
	}

	/// [`Self::face_has_glyph`], and not in color.
	fn face_draws_plain(&self, id: ID, ch: char) -> bool {
		self.check_face(id, |font| can_draw(font, ch) && !draws_in_color(font, ch))
	}

	/// `check` of a face, without caching the font bytes (`fontdb` memory maps file sources for
	/// the duration of the check).
	fn check_face(&self, id: ID, check: impl Fn(&FontRef<'_>) -> bool) -> bool {
		if let Some(data) = read_lock(&self.data_by_id).get(&id).cloned() {
			let index = self.db.face(id).map_or(0, |face| face.index);
			return FontRef::from_index(&data, index).is_ok_and(|font| check(&font));
		}
		self.db
			.with_face_data(id, |data, index| {
				FontRef::from_index(data, index).is_ok_and(|font| check(&font))
			})
			.unwrap_or(false)
	}

	fn face_bytes(&self, id: ID) -> Option<FontBytes> {
		if let Some(data) = read_lock(&self.data_by_id).get(&id) {
			return Some(data.clone());
		}
		let face = self.db.face(id)?;
		let data = match &face.source {
			Source::Binary(bytes) => FontBytes::from_shared(bytes.clone()),
			Source::SharedFile(_, bytes) => FontBytes::from_shared(bytes.clone()),
			Source::File(path) => self.load_path_bytes(path)?,
		};
		// A concurrent first load may have won: everyone shares the bytes the catalog keeps (their
		// address identifies the font in caches, so it must never be a transient copy).
		Some(write_lock(&self.data_by_id).entry(id).or_insert(data).clone())
	}

	/// The (memory mapped) bytes of the font file at `path`, shared by every face in it.
	fn load_path_bytes(&self, path: &Path) -> Option<FontBytes> {
		if let Some(data) = read_lock(&self.data_by_path).get(path) {
			return Some(data.clone());
		}
		let data = match FontBytes::from_file(path) {
			Ok(bytes) => bytes,
			Err(error) => {
				tracing::warn!("Failed to read font {}: {error}", path.display());
				return None;
			}
		};
		// A concurrent first load may have won: everyone shares the bytes the catalog keeps.
		Some(
			write_lock(&self.data_by_path)
				.entry(path.to_path_buf())
				.or_insert(data)
				.clone(),
		)
	}
}

fn face_to_resolved(db: &Database, id: ID, data: FontBytes, is_missing: bool) -> Option<ResolvedFont> {
	let face = db.face(id)?;
	Some(ResolvedFont {
		data: ResolvedFontData {
			key: FontKey::Database(id),
			data,
			face_index: face.index,
		},
		family: face.families.first().map(|(name, _)| name.clone()).unwrap_or_default(),
		weight: face.weight.0,
		italic: face.style != Style::Normal,
		postscript_name: face.post_script_name.clone(),
		is_missing,
	})
}

/// Lower is better: style mismatch dominates, then weight distance (CSS-like direction bias).
/// [`match_score`] of a face whose `wght` axis (if any) spans `weight_range`: a variable face
/// is scored at the weight closest to the request it can draw. Ties go to the variable face.
fn face_score(
	face_weight: u16,
	face_italic: bool,
	weight_range: Option<(u16, u16)>,
	weight: u16,
	italic: bool,
) -> (u32, bool) {
	let drawn = weight_range.map_or(face_weight, |(min, max)| weight.clamp(min, max.max(min)));
	(match_score(drawn, face_italic, weight, italic), weight_range.is_none())
}

fn match_score(face_weight: u16, face_italic: bool, weight: u16, italic: bool) -> u32 {
	let style_penalty = if face_italic == italic { 0 } else { 10_000 };
	let distance = u32::from(face_weight.abs_diff(weight));
	let wrong_direction = if weight >= 400 {
		face_weight < weight
	} else {
		face_weight > weight
	};
	style_penalty + distance * 2 + u32::from(wrong_direction)
}

fn nominal_glyph(font: &FontRef<'_>, ch: char) -> Option<u32> {
	font.charmap()
		.map(ch)
		.map(|glyph| glyph.to_u32())
		.filter(|glyph| *glyph != 0)
}

/// `ch` maps to a glyph the text renderer can draw. In a pure vector font every mapped glyph
/// counts (an empty outline is that glyph's intended rendering, e.g. U+2800 BRAILLE PATTERN
/// BLANK); a font with bitmap or color tables needs a non-empty outline, a color glyph, or a
/// character drawn without ink, since its outlines may be empty placeholders for bitmaps.
fn can_draw(font: &FontRef<'_>, ch: char) -> bool {
	let Some(glyph) = nominal_glyph(font, ch) else {
		return false;
	};
	!font_has_bitmap_or_color_tables(font)
		|| is_inkless(ch)
		|| glyph_has_outline(font, glyph)
		|| ColorGlyphFormat::of(font, glyph).is_some()
}

/// The font draws `chars`, one emoji with its modifiers, selectors and joiners. Emoji fonts often
/// leave the parts of keycaps and flags empty and only draw the ligature, so parts that cannot be
/// drawn on their own are shaped together. None of them may be left over as its empty glyph: half
/// a flag is no flag.
fn draws_emoji(font: &FontRef<'_>, chars: &[char]) -> bool {
	let mut visible = chars.iter().filter(|ch| !is_default_ignorable(**ch));
	if visible.clone().all(|ch| can_draw(font, *ch)) {
		return true;
	}
	if !visible.all(|ch| nominal_glyph(font, *ch).is_some()) {
		return false;
	}
	let mut is_drawn = false;
	for (glyph, index) in shape_glyph_ids(font, chars) {
		if glyph_has_outline(font, glyph) || ColorGlyphFormat::of(font, glyph).is_some() {
			is_drawn = true;
		} else if chars
			.get(index)
			.is_some_and(|ch| !is_default_ignorable(*ch) && nominal_glyph(font, *ch) == Some(glyph))
		{
			return false;
		}
	}
	is_drawn
}

/// The face carries bitmap (`sbix` / `CBDT` / `EBDT`) or color (`COLR` / `SVG `) glyph tables.
fn font_has_bitmap_or_color_tables(font: &FontRef<'_>) -> bool {
	has_color_tables(font) || font.table_data(skrifa::Tag::new(b"EBDT")).is_some()
}

/// The nominal glyph of `ch` has colors of its own.
fn draws_in_color(font: &FontRef<'_>, ch: char) -> bool {
	has_color_tables(font) && nominal_glyph(font, ch).is_some_and(|glyph| ColorGlyphFormat::of(font, glyph).is_some())
}

/// The glyph has at least one outline drawing command (`glyf` / `CFF` / `CFF2`). Bitmap-only
/// glyphs (`sbix`, `CBDT`, `EBDT` without outlines) have none.
fn glyph_has_outline(font: &FontRef<'_>, glyph: u32) -> bool {
	let Some(outline) = font.outline_glyphs().get(GlyphId::new(glyph)) else {
		return false;
	};
	let mut pen = HasContourPen::default();
	outline
		.draw(
			DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
			&mut pen,
		)
		.is_ok()
		&& pen.drawn
}

/// Records whether an outline draws anything.
#[derive(Default)]
struct HasContourPen {
	drawn: bool,
}

impl OutlinePen for HasContourPen {
	fn move_to(&mut self, _: f32, _: f32) {}

	fn line_to(&mut self, _: f32, _: f32) {
		self.drawn = true;
	}

	fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {
		self.drawn = true;
	}

	fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {
		self.drawn = true;
	}

	fn close(&mut self) {}
}

/// Characters drawn without ink: whitespace, controls and default ignorable code points
/// (joiners, bidi controls, variation selectors, tags, …). An empty glyph is their correct
/// rendering, so they never need a drawable outline.
pub(crate) fn is_inkless(ch: char) -> bool {
	ch.is_whitespace()
		|| ch.is_control()
		|| matches!(
			u32::from(ch),
			0x00AD
				| 0x034F | 0x061C
				| 0x2800
				| 0x115F..=0x1160
				| 0x17B4..=0x17B5
				| 0x180B..=0x180F
				| 0x200B..=0x200F
				| 0x202A..=0x202E
				| 0x2060..=0x206F
				| 0x3164 | 0xFE00..=0xFE0F
				| 0xFEFF | 0xFFA0
				| 0xFFF0..=0xFFF8
				| 0x1BCA0..=0x1BCA3
				| 0x1D173..=0x1D17A
				| 0xE0000..=0xE0FFF
		)
}

fn localized(font: &FontRef<'_>, id: StringId) -> Option<String> {
	font.localized_strings(id)
		.english_or_first()
		.map(|name| name.to_string())
		.filter(|name| !name.trim().is_empty())
}

/// Lowercased letters and digits only: `"JetBrains Mono"` == `"JetBrainsMono"` == `"jetbrains-mono"`.
fn normalize_family(name: &str) -> String {
	name.chars()
		.filter(|ch| ch.is_alphanumeric())
		.flat_map(char::to_lowercase)
		.collect()
}

fn source_path(source: &Source) -> Option<&Path> {
	match source {
		Source::Binary(_) => None,
		Source::File(path) | Source::SharedFile(path, _) => Some(path),
	}
}

fn find_bundled_dir() -> Option<PathBuf> {
	let mut candidates = vec![PathBuf::from("assets/fonts")];
	if let Some(exe_dir) = std::env::current_exe()
		.ok()
		.and_then(|exe| exe.parent().map(Path::to_path_buf))
	{
		candidates.push(exe_dir.join("assets/fonts"));
		candidates.push(exe_dir.join("../Resources/assets/fonts"));
	}
	candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts"));
	candidates
		.into_iter()
		.find(|dir| dir.is_dir())
		.and_then(|dir| dir.canonicalize().ok())
}

fn collect_font_files(dir: &Path, files: &mut Vec<PathBuf>) {
	let Ok(entries) = std::fs::read_dir(dir) else {
		return;
	};
	for entry in entries.flatten() {
		let path = entry.path();
		if path.is_dir() {
			collect_font_files(&path, files);
		} else if path
			.extension()
			.and_then(|extension| extension.to_str())
			.is_some_and(|extension| FONT_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()))
		{
			files.push(path);
		}
	}
}

/// Kana, CJK ideographs, CJK punctuation, full-width forms and Hangul.
fn is_cjk(ch: char) -> bool {
	matches!(
		u32::from(ch),
		0x1100..=0x11FF
			| 0x2E80..=0x2FDF
			| 0x3000..=0x30FF
			| 0x3100..=0x31FF
			| 0x3200..=0x33FF
			| 0x3400..=0x4DBF
			| 0x4E00..=0x9FFF
			| 0xAC00..=0xD7AF
			| 0xF900..=0xFAFF
			| 0xFE30..=0xFE4F
			| 0xFF00..=0xFFEF
			| 0x20000..=0x3FFFF
	)
}

fn read_lock<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
	lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_lock<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
	lock.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Groups the family names of each face (catalog name first) by catalog name, sorted case
/// insensitively. Hidden (`.`-prefixed) and blank names are dropped.
fn group_family_names<'a, Names>(faces: impl Iterator<Item = Names>) -> Vec<FontFamilyNames>
where
	Names: Iterator<Item = &'a str>,
{
	let mut groups: HashMap<String, Vec<String>> = HashMap::new();
	for mut names in faces {
		let Some(family) = names.next() else {
			continue;
		};
		if is_hidden_family(family) {
			continue;
		}
		let localized = groups.entry(family.to_string()).or_default();
		for name in names {
			if name != family && !is_hidden_family(name) && !localized.iter().any(|known| known == name) {
				localized.push(name.to_string());
			}
		}
	}
	let mut families: Vec<FontFamilyNames> = groups
		.into_iter()
		.map(|(family, localized)| FontFamilyNames { family, localized })
		.collect();
	families.sort_by(|a, b| {
		a.family
			.to_lowercase()
			.cmp(&b.family.to_lowercase())
			.then_with(|| a.family.cmp(&b.family))
	});
	families
}

fn is_hidden_family(name: &str) -> bool {
	name.starts_with('.') || name.trim().is_empty()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn catalog() -> FontCatalog {
		FontCatalog::with_bundled_only()
	}

	#[test]
	fn family_names_group_localized_names() {
		let faces: [&[&str]; 5] = [
			&["Hiragino Sans", "ヒラギノ角ゴシック"],
			&["Hiragino Sans", "ヒラギノ角ゴシック", "Hiragino Sans"],
			&["arial"],
			&[".SF NS", "Hidden"],
			&["Aoto", ".Private", "あおと"],
		];
		let names = group_family_names(faces.iter().map(|names| names.iter().copied()));
		assert_eq!(
			names,
			vec![
				FontFamilyNames {
					family: "Aoto".to_string(),
					localized: vec!["あおと".to_string()],
				},
				FontFamilyNames {
					family: "arial".to_string(),
					localized: Vec::new(),
				},
				FontFamilyNames {
					family: "Hiragino Sans".to_string(),
					localized: vec!["ヒラギノ角ゴシック".to_string()],
				},
			]
		);
	}

	#[test]
	fn bundled_fonts_are_listed() {
		let catalog = catalog();
		let families = catalog.families();
		for family in ["Rubik", "Inter", "JetBrains Mono"] {
			assert!(families.iter().any(|name| name == family), "{family} in {families:?}");
		}
		let mut sorted = families.clone();
		sorted.dedup();
		assert_eq!(sorted, families);
		assert!(catalog.bundled_dir().is_some());
	}

	#[test]
	fn resolves_bundled_families() {
		let catalog = catalog();
		let rubik = catalog.resolve_font(&FontSpec::default());
		assert_eq!(rubik.family, "Rubik");
		assert!(!rubik.is_missing);
		assert!(rubik.data.has_glyph('A'));
		assert_eq!(&rubik, catalog.default_font());

		let inter = catalog.resolve_font(&FontSpec::new("inter"));
		assert_eq!(inter.family, "Inter");
		assert!(!inter.is_missing);

		let mono = catalog.resolve_font(&FontSpec::new("JetBrainsMono"));
		assert_eq!(mono.family, "JetBrains Mono");
		assert!(!mono.is_missing);
		assert_eq!(
			catalog.canonical_family_name("jetbrains-mono").as_deref(),
			Some("JetBrains Mono")
		);
	}

	#[test]
	fn legacy_bundled_path_maps_to_the_bundled_face() {
		let catalog = catalog();
		let spec = FontSpec {
			custom_path: Some(PathBuf::from("assets/fonts/Rubik/Rubik_regular.ttf")),
			family: "Nonexistent".into(),
			..FontSpec::default()
		};
		let font = catalog.resolve_font(&spec);
		assert!(!font.is_missing);
		assert_eq!(font.family, "Rubik");
		assert_eq!(font.data.key, catalog.default_font().data.key);
	}

	#[test]
	fn custom_font_files_load_outside_the_database() {
		let catalog = catalog();
		let path = std::env::temp_dir().join(format!("nade_typography_custom_{}.ttf", std::process::id()));
		std::fs::write(&path, EMBEDDED_FONTS[2].1).unwrap();
		let font = catalog.resolve_font(&FontSpec {
			custom_path: Some(path.clone()),
			family: "Nonexistent".into(),
			..FontSpec::default()
		});
		let _ = std::fs::remove_file(&path);
		assert!(!font.is_missing);
		assert_eq!(font.family, "JetBrains Mono");
		assert!(matches!(font.data.key, FontKey::File { .. }));
		assert!(font.data.has_glyph('{'));
	}

	#[test]
	fn missing_fonts_fall_back_and_are_flagged() {
		let catalog = catalog();
		let missing = catalog.resolve_font(&FontSpec::new("Definitely Not A Font"));
		assert!(missing.is_missing);
		assert_eq!(missing.family, "Rubik");

		let with_fallback = catalog.resolve_font(&FontSpec {
			fallback_families: vec!["Also Missing".into(), "Inter".into()],
			..FontSpec::new("Definitely Not A Font")
		});
		assert!(with_fallback.is_missing);
		assert_eq!(with_fallback.family, "Inter");

		let missing_path = catalog.resolve_font(&FontSpec {
			custom_path: Some(PathBuf::from("/nonexistent/font.ttf")),
			..FontSpec::new("Inter")
		});
		assert!(!missing_path.is_missing, "the family still resolves");
		assert_eq!(missing_path.family, "Inter");
	}

	#[test]
	fn variants_and_axes() {
		let catalog = catalog();
		let variants = catalog.variants_for_family("Rubik");
		assert!(variants.iter().any(|variant| variant.weight == 400 && !variant.italic));
		assert!(catalog.variants_for_family("Definitely Not A Font").is_empty());
		for family in ["Rubik", "Inter", "JetBrains Mono"] {
			for axis in catalog.variable_axes(&FontSpec::new(family)) {
				assert!(axis.min_value <= axis.default_value && axis.default_value <= axis.max_value);
				assert!(!axis.name.is_empty());
			}
		}
	}

	#[test]
	fn char_resolution_prefers_the_primary_font() {
		let catalog = catalog();
		let primary = FontSpec::default();
		let rubik = catalog.default_font().data.clone();
		assert_eq!(catalog.resolve_for_char('A', &primary), Some(rubik.clone()));
		assert_eq!(catalog.resolve_for_char('é', &primary), Some(rubik.clone()));
		assert_eq!(catalog.resolve_for_char('\n', &primary), Some(rubik));

		// Bundled fonts have no kana: either nothing or a face that really has the glyph.
		let kana = catalog.resolve_for_char('あ', &primary);
		assert!(kana.as_ref().is_none_or(|data| data.has_glyph('あ')));
		assert_eq!(catalog.resolve_for_char('あ', &primary), kana);
	}

	#[test]
	fn japanese_falls_back_to_a_system_font() {
		let catalog = FontCatalog::global();
		let primary = FontSpec::default();
		for ch in ['あ', '漢', 'ア'] {
			match catalog.resolve_for_char(ch, &primary) {
				Some(data) => {
					let glyph = data.glyph_id(ch);
					assert!(glyph.is_some_and(|glyph| glyph != 0), "{ch} resolved to {data:?}");
					assert_ne!(data.key, catalog.default_font().data.key);
				}
				None => tracing::warn!("No system font covers {ch}; skipping (headless environment?)"),
			}
		}
	}

	#[test]
	fn font_bytes_are_shared_and_mapped_only_for_large_system_files() {
		let catalog = catalog();
		// Embedded fonts point straight at the binary.
		let default = &catalog.default_font().data.data;
		assert_eq!(default.as_slice().as_ptr(), EMBEDDED_FONTS[0].1.as_ptr());
		assert_eq!(default.len(), EMBEDDED_FONTS[0].1.len());
		// User font files are heap copies (never mapped: they may be rewritten in place), and
		// every face of a file shares that one copy.
		let path = std::env::temp_dir().join(format!("nade_typography_mapped_{}.ttf", std::process::id()));
		std::fs::write(&path, EMBEDDED_FONTS[1].1).unwrap();
		let spec = FontSpec {
			custom_path: Some(path.clone()),
			..FontSpec::new("Nonexistent")
		};
		let first = catalog.resolve_font(&spec);
		let second = catalog.resolve_font(&spec);
		assert!(!FontBytes::from_file(&path).unwrap().is_mapped());
		let _ = std::fs::remove_file(&path);
		assert!(!first.data.data.is_mapped(), "{:?}", first.data.data);
		assert_eq!(first.data.data.address(), second.data.data.address());
		assert!(first.data.has_glyph('A'));

		// System faces are mapped exactly when large and inside the OS font directories.
		let global = FontCatalog::global();
		for ch in ['あ', 'Ж', '→', '😀'] {
			if let Some(data) = global.resolve_for_char(ch, &FontSpec::new("Definitely Not A Font"))
				&& let FontKey::Database(id) = data.key
				&& let Some(Source::File(path)) = global.database().face(id).map(|face| &face.source)
			{
				let canonical = path.canonicalize().unwrap();
				let expected = is_system_readonly_font_path(&canonical)
					&& std::fs::metadata(&canonical).unwrap().len() >= MIN_MAPPED_FONT_BYTES;
				assert_eq!(data.data.is_mapped(), expected, "{ch}: {data:?} at {}", path.display());
			}
		}
	}

	/// Threads racing on the first load of a font file all get the one copy the catalog keeps
	/// (never a transient copy whose address could be freed and reused).
	#[test]
	fn concurrent_first_loads_share_the_catalog_bytes() {
		let catalog = catalog();
		let path = std::env::temp_dir().join(format!("nade_typography_race_{}.ttf", std::process::id()));
		std::fs::write(&path, EMBEDDED_FONTS[1].1).unwrap();
		let canonical = path.canonicalize().unwrap();
		let threads = 8;
		let barrier = std::sync::Barrier::new(threads);
		let (bytes, faces): (Vec<usize>, Vec<Arc<CustomFace>>) = std::thread::scope(|scope| {
			let handles: Vec<_> = (0..threads)
				.map(|_| {
					scope.spawn(|| {
						barrier.wait();
						let face = catalog.custom_face(&canonical).unwrap();
						(catalog.load_path_bytes(&canonical).unwrap().address(), face)
					})
				})
				.collect();
			handles.into_iter().map(|handle| handle.join().unwrap()).unzip()
		});
		let _ = std::fs::remove_file(&path);
		let stored = read_lock(&catalog.data_by_path)[&canonical].address();
		assert!(bytes.iter().all(|address| *address == stored), "{bytes:?} vs {stored}");
		let kept = read_lock(&catalog.custom_faces)[&canonical].clone().unwrap();
		assert!(faces.iter().all(|face| Arc::ptr_eq(face, &kept)));
		assert!(faces.iter().all(|face| face.data.address() == stored));
	}

	#[test]
	fn system_readonly_font_paths() {
		let home_fonts = std::env::temp_dir().join("Library/Fonts/Custom.ttf");
		assert!(!is_system_readonly_font_path(&home_fonts));
		assert!(!is_system_readonly_font_path(Path::new("relative/Fonts/a.ttf")));
		#[cfg(target_os = "macos")]
		{
			assert!(is_system_readonly_font_path(Path::new(
				"/System/Library/Fonts/Apple Color Emoji.ttc"
			)));
			assert!(is_system_readonly_font_path(Path::new(
				"/System/Library/AssetsV2/com_apple_MobileAsset_Font7/a/AssetData/Font.ttc"
			)));
			assert!(!is_system_readonly_font_path(Path::new("/Library/Fonts/Arial.ttf")));
			assert!(!is_system_readonly_font_path(Path::new(
				"/Users/me/Library/Fonts/A.ttf"
			)));
			assert!(!is_system_readonly_font_path(Path::new(
				"/System/Library/FontsEvil/A.ttf"
			)));
		}
		#[cfg(all(unix, not(target_os = "macos")))]
		{
			assert!(is_system_readonly_font_path(Path::new(
				"/usr/share/fonts/truetype/a.ttf"
			)));
			assert!(is_system_readonly_font_path(Path::new("/usr/local/share/fonts/a.ttf")));
			assert!(!is_system_readonly_font_path(Path::new("/home/me/.fonts/a.ttf")));
			assert!(!is_system_readonly_font_path(Path::new("/usr/share/fontsevil/a.ttf")));
		}
		#[cfg(windows)]
		{
			let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
			assert!(is_system_readonly_font_path(&root.join("Fonts").join("arial.ttf")));
			assert!(!is_system_readonly_font_path(&root.join("FontsEvil").join("arial.ttf")));
		}
	}

	#[test]
	fn drawable_outlines_decide_coverage() {
		let catalog = catalog();
		let rubik = &catalog.default_font().data;
		let font = rubik.font_ref().unwrap();
		let space = nominal_glyph(&font, ' ').unwrap();
		let letter = nominal_glyph(&font, 'A').unwrap();
		assert!(!glyph_has_outline(&font, space), "a space has no contour");
		assert!(glyph_has_outline(&font, letter));
		// Inkless characters only need a glyph; everything else needs a contour.
		assert!(rubik.can_draw(' ') && rubik.can_draw('A'));
		assert!(catalog.primary_can_draw(rubik, ' ') && catalog.primary_can_draw(rubik, 'A'));
		assert!(!rubik.can_draw('あ') && !catalog.primary_can_draw(rubik, 'あ'));
		assert!(is_inkless('\u{200D}') && is_inkless('\u{FE0F}') && is_inkless('\u{3000}'));
		assert!(is_inkless('\u{2800}'), "braille pattern blank");
		assert!(!is_inkless('A') && !is_inkless('😀'));
	}

	#[test]
	fn vector_fonts_draw_every_mapped_glyph() {
		// Bundled fonts are pure vector fonts: a mapped glyph with an empty outline is that
		// glyph's intended rendering, not a missing bitmap.
		let mut blank = 0;
		for (name, bytes) in EMBEDDED_FONTS {
			let font = FontRef::new(bytes).unwrap();
			assert!(!font_has_bitmap_or_color_tables(&font), "{name}");
			for (code_point, glyph) in font.charmap().mappings() {
				let Some(ch) = char::from_u32(code_point) else {
					continue;
				};
				if glyph.to_u32() != 0 && !is_inkless(ch) && !glyph_has_outline(&font, glyph.to_u32()) {
					blank += 1;
					assert!(can_draw(&font, ch), "{name}: U+{code_point:04X}");
				}
			}
		}
		assert!(blank > 0, "a bundled font maps a blank, non-inkless glyph");
	}

	/// The color test font `name` (see `tests/fonts/generate.py`), loaded as a custom font file.
	fn color_font(catalog: &FontCatalog, name: &str) -> ResolvedFontData {
		let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fonts").join(name);
		let font = catalog.resolve_font(&FontSpec {
			custom_path: Some(path),
			..FontSpec::default()
		});
		assert!(!font.is_missing && font.family.starts_with("Nade Test"), "{name}");
		font.data
	}

	#[test]
	fn color_glyphs_are_drawable_without_an_outline() {
		let catalog = catalog();
		for (name, ch, format) in [
			("colr.ttf", 'C', ColorGlyphFormat::Colr),
			("svg.ttf", 'A', ColorGlyphFormat::Svg),
			("sbix.ttf", 'A', ColorGlyphFormat::Sbix),
			("cbdt.ttf", 'A', ColorGlyphFormat::Cbdt),
		] {
			let data = color_font(&catalog, name);
			let font = data.font_ref().unwrap();
			let glyph = nominal_glyph(&font, ch).unwrap();
			assert!(!glyph_has_outline(&font, glyph), "{name}");
			assert_eq!(ColorGlyphFormat::of(&font, glyph), Some(format), "{name}");
			assert!(data.can_draw(ch) && catalog.primary_can_draw(&data, ch), "{name}");
			assert!(!data.can_draw('Z'), "{name}");
		}
		// The plain glyph of a color font is an ordinary outline.
		let data = color_font(&catalog, "colr.ttf");
		let font = data.font_ref().unwrap();
		assert_eq!(ColorGlyphFormat::of(&font, nominal_glyph(&font, 'A').unwrap()), None);
	}

	/// Emoji fonts leave the parts of keycaps and flags empty and only draw their ligatures.
	#[test]
	fn keycaps_and_flags_are_drawn_as_ligatures() {
		let mut catalog = catalog();
		let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fonts/emoji.ttf");
		let as_primary = FontSpec {
			custom_path: Some(path.clone()),
			..FontSpec::default()
		};
		let ids = catalog.db.load_font_source(Source::File(path));
		catalog
			.family_index
			.insert(normalize_family("Nade Test Emoji"), ids.to_vec());
		let as_fallback = FontSpec {
			fallback_families: vec!["Nade Test Emoji".into()],
			..FontSpec::default()
		};
		for spec in [as_primary, as_fallback] {
			for (text, is_covered) in [
				("😀", true),
				("1\u{FE0F}\u{20E3}", true),
				("🇯🇵", true),
				// No ligature, nothing to see.
				("🇯🇽", false),
				// Half a flag.
				("🇯🇼", false),
			] {
				let mut document = crate::model::document::TextDocument::new(text);
				document.default_style.font = spec.clone();
				let layout = crate::layout::layout_text(&document.evaluate(0.0), &catalog);
				assert_eq!(layout.has_missing_font, !is_covered, "{text}");
				if is_covered {
					let glyph = &layout.glyphs[0];
					let format = ColorGlyphFormat::of(&glyph.font_ref().unwrap(), glyph.glyph_id);
					assert_eq!(
						(layout.glyphs.len(), format),
						(1, Some(ColorGlyphFormat::Colr)),
						"{text}"
					);
				}
			}
			// A plain digit stays with the text.
			let one = catalog.resolve_for_char('1', &spec).unwrap();
			assert!(one.can_draw('1') && !catalog.is_emoji_font(&one));
		}
	}

	/// U+FE0E finds a plain glyph before the color fonts among the user's fallbacks. Without it,
	/// the user's choice counts.
	#[test]
	fn text_forms_prefer_plain_fallbacks() {
		let mut catalog = catalog();
		let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fonts/colr.ttf");
		let ids = catalog.db.load_font_source(Source::File(path));
		catalog
			.family_index
			.insert(normalize_family("Nade Test COLR"), ids.to_vec());
		let spec = FontSpec {
			fallback_families: vec!["Nade Test COLR".into()],
			..FontSpec::default()
		};
		assert!(!catalog.resolve_font(&spec).data.has_glyph('❤'));
		for (text, in_color) in [("❤\u{FE0E}", false), ("❤", true)] {
			let mut document = crate::model::document::TextDocument::new(text);
			document.default_style.font = spec.clone();
			let layout = crate::layout::layout_text(&document.evaluate(0.0), &catalog);
			let glyph = &layout.glyphs[0];
			let format = ColorGlyphFormat::of(&glyph.font_ref().unwrap(), glyph.glyph_id);
			assert_eq!((format.is_some(), layout.has_missing_font), (in_color, false), "{text}");
		}
	}

	/// Bitmaps the renderer has no use for do not keep a character from other fonts.
	#[test]
	fn grey_bitmaps_do_not_count_as_color_glyphs() {
		let catalog = catalog();
		let data = color_font(&catalog, "cbdt.ttf");
		assert!(data.has_glyph('B') && !data.can_draw('B'));
		assert!(!catalog.primary_can_draw(&data, 'B'));
	}

	/// Family of the font `text` is set in on this machine, with `fallback` families.
	fn family_of(text: &str, fallback: &[&str]) -> String {
		let catalog = FontCatalog::global();
		let mut document = crate::model::document::TextDocument::new(text);
		document.default_style.font.fallback_families = fallback.iter().map(ToString::to_string).collect();
		let layout = crate::layout::layout_text(&document.evaluate(0.0), catalog);
		let FontKey::Database(id) = &layout.glyphs[0].font_key else {
			panic!("a font file");
		};
		catalog.db.face(*id).unwrap().families[0].0.clone()
	}

	/// Symbols stay text unless they are asked for as emoji, and the other way around.
	#[test]
	fn emoji_and_text_forms_choose_their_fonts() {
		let catalog = FontCatalog::global();
		let Some(emoji) = catalog.resolve_emoji(&['😀'], &[]) else {
			return;
		};
		let FontKey::Database(id) = &emoji.key else {
			panic!("a font file");
		};
		let emoji_family = catalog.db.face(*id).unwrap().families[0].0.clone();
		assert_eq!(family_of("✈\u{FE0F}", &[]), emoji_family);
		if catalog.scan_for_char('✈', false).is_some() {
			assert_ne!(family_of("✈", &[]), emoji_family);
			assert_ne!(family_of("✈\u{FE0E}", &[]), emoji_family);
			// Even if the emoji font is the user's fallback, or the font of the text.
			assert_ne!(family_of("✈\u{FE0E}", &[&emoji_family]), emoji_family);
			let text = catalog.resolve_text_form('✈', &emoji, &[]).unwrap();
			assert!(text.can_draw('✈') && !text.draws_in_color('✈'));
		}
		// A text font's own symbol does not replace a requested emoji ("Inter" is bundled).
		let inter = catalog.resolve_family("Inter", 400, false).unwrap().data;
		assert!(inter.can_draw('❤') && !catalog.is_emoji_font(&inter));
		assert_eq!(family_of("❤\u{FE0F}", &["Inter"]), emoji_family);
		assert_eq!(family_of("❤", &["Inter"]), "Inter");
		assert!(catalog.is_emoji_font(&emoji));
	}

	#[test]
	fn color_font_info_lists_the_entries_of_the_text() {
		use crate::color_font::ColorFontInfo;
		use crate::model::appearance::ColorGlyphStyle;
		let catalog = catalog();
		let mut style = ColorGlyphStyle::default();
		let info = |font: &str, text: &str, style: &ColorGlyphStyle| {
			let mut document = crate::model::document::TextDocument::new(text);
			document.default_style.font.custom_path =
				Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fonts").join(font));
			ColorFontInfo::of(&crate::layout::layout_text(&document.evaluate(0.0), &catalog), style)
		};
		let (red, blue, green) = ([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], [0.0, 1.0, 0.0, 1.0]);
		// Plain glyphs of a color font have no colors.
		assert_eq!(info("colr.ttf", "AA", &style), None);
		let entries = |entries: &[(u16, [f32; 4])]| {
			Some(ColorFontInfo {
				palettes: 2,
				entries: entries.to_vec(),
			})
		};
		assert_eq!(info("colr.ttf", "AH", &style), entries(&[(2, green)]));
		assert_eq!(info("colr.ttf", "GCB", &style), entries(&[(0, red), (1, blue)]));
		assert_eq!(info("svg.ttf", "A", &style), entries(&[(0, red), (1, blue)]));
		assert_eq!(info("cbdt.ttf", "A", &style), Some(ColorFontInfo::default()));
		style.palette = 1.0;
		style.set_override(1, red);
		assert_eq!(info("colr.ttf", "B", &style), entries(&[(0, green), (1, red)]));
	}

	#[test]
	fn palette_colors_blend_and_yield_to_overrides() {
		use crate::color_font::palette_color;
		use crate::model::appearance::ColorGlyphStyle;
		let data = color_font(&catalog(), "colr.ttf");
		let font = data.font_ref().unwrap();
		let color = |palette: f32, entry: u16| {
			let mut style = ColorGlyphStyle {
				palette,
				..ColorGlyphStyle::default()
			};
			style.set_override(2, [0.1, 0.2, 0.3, 0.4]);
			palette_color(&font, &style, entry)
		};
		assert_eq!(color(0.0, 0), Some([1.0, 0.0, 0.0, 1.0]));
		assert_eq!(color(1.0, 0), Some([0.0, 1.0, 0.0, 1.0]));
		assert_eq!(color(0.5, 0), Some([0.5, 0.5, 0.0, 1.0]));
		// Out of range indices stay on the last / first palette.
		assert_eq!(color(9.0, 0), color(1.0, 0));
		assert_eq!(color(f32::NAN, 0), color(0.0, 0));
		assert_eq!(color(1.0, 2), Some([0.1, 0.2, 0.3, 0.4]));
		assert_eq!(color(0.0, 3), None);
	}

	#[test]
	fn emoji_never_resolve_silently_blank() {
		let catalog = FontCatalog::global();
		let emoji_font = catalog.resolve_emoji(&['😀'], &[]);
		for text in ["😀", "🎉", "♥", "❤️", "1️⃣", "👍🏽", "🇯🇵"] {
			let layout =
				crate::layout::layout_text(&crate::model::document::TextDocument::new(text).evaluate(0.0), catalog);
			// Either it is flagged missing, or every glyph can be drawn.
			for glyph in layout.glyphs.iter().filter(|_| !layout.has_missing_font) {
				let font = glyph.font_ref().unwrap();
				assert!(
					glyph_has_outline(&font, glyph.glyph_id) || ColorGlyphFormat::of(&font, glyph.glyph_id).is_some(),
					"{text}: invisible but not flagged missing"
				);
			}
			// An installed color emoji font wins over monochrome symbol fonts; "♥" alone is text.
			if let Some(emoji_font) = &emoji_font
				&& text != "♥"
			{
				assert!(!layout.has_missing_font, "{text}");
				assert!(
					layout.glyphs.iter().all(|glyph| glyph.font_key == emoji_font.key),
					"{text} is not drawn as an emoji"
				);
			}
		}
		// Spaces after an emoji stay those of the text font.
		let layout = crate::layout::layout_text(
			&crate::model::document::TextDocument::new("a 😀 b").evaluate(0.0),
			catalog,
		);
		let space = |glyph: usize| (&layout.glyphs[glyph].font_key, layout.glyphs[glyph].advance);
		assert_eq!(space(1), space(3));
	}

	#[test]
	fn family_normalization() {
		assert_eq!(normalize_family("JetBrains Mono"), "jetbrainsmono");
		assert_eq!(normalize_family("ヒラギノ角ゴ ProN"), "ヒラギノ角ゴpron");
		assert!(is_cjk('あ') && is_cjk('漢') && is_cjk('Ａ') && !is_cjk('A'));
		assert!(match_score(400, false, 400, false) < match_score(700, false, 400, false));
		// A variable face draws the requested weight, so it beats a static face of another
		// weight, and wins ties with a static face of the same weight.
		assert!(face_score(400, false, Some((100, 900)), 700, false) < face_score(400, false, None, 700, false));
		assert!(face_score(400, false, Some((100, 900)), 400, false) < face_score(400, false, None, 400, false));
		// An exact static face beats a variable face that cannot reach the weight.
		assert!(face_score(900, false, None, 900, false) < face_score(400, false, Some((300, 700)), 900, false));
		// Style still comes first.
		assert!(face_score(400, false, None, 400, true) > face_score(400, true, Some((100, 900)), 400, true));
		assert!(match_score(700, false, 600, false) < match_score(500, false, 600, false));
		assert!(match_score(400, true, 400, false) > match_score(900, false, 400, false));
	}
}
