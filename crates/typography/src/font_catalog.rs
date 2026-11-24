//! Font discovery, matching, fallback and byte caching.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use fontdb::{Database, ID, Source, Style};
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

pub use crate::model::font::font_family_from_legacy_path;
use crate::model::font::{DEFAULT_FONT_FAMILY, FontSpec, FontTag, is_bundled_font_path};

/// Shared, immutable font file contents.
pub type FontBytes = Arc<Vec<u8>>;

/// Bundled fonts compiled into the binary, keyed by their path inside `assets/fonts`.
/// The first entry is the default font every lookup can fall back to.
const EMBEDDED_FONTS: &[(&str, &[u8])] = &[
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
	scan_cache: RwLock<HashMap<char, Option<ID>>>,
	scan_order: OnceLock<Vec<ID>>,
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
			let data: FontBytes = Arc::new(bytes.to_vec());
			let ids: Vec<ID> = db.load_font_source(Source::Binary(data.clone())).into_iter().collect();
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
					log::warn!("Failed to load bundled font {}: {error}", file.display());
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
		log::debug!(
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
			scan_cache: RwLock::new(HashMap::new()),
			scan_order: OnceLock::new(),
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
		let mut families: Vec<String> = self
			.db
			.faces()
			.filter_map(|face| face.families.first().map(|(name, _)| name.clone()))
			.filter(|name| !name.starts_with('.') && !name.trim().is_empty())
			.collect();
		families.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
		families.dedup();
		families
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
		log::debug!("Font family {:?} not found, falling back", spec.family);
		let fallback = spec
			.fallback_families
			.iter()
			.find_map(|family| self.resolve_family(family, weight, spec.italic))
			.or_else(|| self.resolve_family(DEFAULT_FONT_FAMILY, weight, spec.italic));
		let mut font = fallback.unwrap_or_else(|| self.default_font.clone());
		font.is_missing = true;
		font
	}

	/// A face that has a glyph for `ch`: the primary font, its `fallback_families`, well known
	/// system / bundled families, then any font in the catalog. `None` if nothing covers `ch`.
	/// Control characters always map to the primary font.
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
		if ch.is_control() || primary.has_glyph(ch) {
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
		let preferred = if is_cjk(ch) {
			CJK_FALLBACK_FAMILIES
		} else {
			COMMON_FALLBACK_FAMILIES
		};
		let candidates = fallback_families
			.iter()
			.map(String::as_str)
			.chain(preferred.iter().copied());
		for family in candidates {
			if let Some(id) = self.best_face_id(family, weight, italic)
				&& self.face_has_glyph(id, ch)
			{
				return self.face_data_for(id);
			}
		}
		let id = self.scan_for_char(ch)?;
		self.face_data_for(id)
	}

	/// First face (in a deterministic order) covering `ch`, cached per character.
	fn scan_for_char(&self, ch: char) -> Option<ID> {
		if let Some(cached) = read_lock(&self.scan_cache).get(&ch) {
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
		let found = order.iter().copied().find(|id| self.face_has_glyph(*id, ch));
		write_lock(&self.scan_cache).insert(ch, found);
		found
	}

	fn resolve_family(&self, family: &str, weight: u16, italic: bool) -> Option<ResolvedFont> {
		let id = self.best_face_id(family, weight, italic)?;
		self.font_for_id(id)
	}

	fn best_face_id(&self, family: &str, weight: u16, italic: bool) -> Option<ID> {
		let ids = self.family_index.get(&normalize_family(family))?;
		ids.iter()
			.filter_map(|id| self.db.face(*id))
			.min_by_key(|face| match_score(face.weight.0, face.style != Style::Normal, weight, italic))
			.map(|face| face.id)
	}

	fn resolve_path(&self, path: &Path, weight: u16, italic: bool) -> Option<ResolvedFont> {
		for candidate in self.path_candidates(path) {
			let Ok(canonical) = candidate.canonicalize() else {
				continue;
			};
			if let Some(ids) = self.path_index.get(&canonical) {
				let best = ids
					.iter()
					.filter_map(|id| self.db.face(*id))
					.min_by_key(|face| match_score(face.weight.0, face.style != Style::Normal, weight, italic))
					.map(|face| face.id);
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
		log::debug!("Font file {} not found", path.display());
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
		write_lock(&self.custom_faces).insert(canonical.to_path_buf(), face.clone());
		face
	}

	fn font_for_id(&self, id: ID) -> Option<ResolvedFont> {
		let data = self.face_bytes(id)?;
		face_to_resolved(&self.db, id, data, false)
	}

	fn face_data_for(&self, id: ID) -> Option<ResolvedFontData> {
		self.font_for_id(id).map(|font| font.data)
	}

	/// Glyph check without caching the font bytes (memory maps file sources).
	fn face_has_glyph(&self, id: ID, ch: char) -> bool {
		if let Some(data) = read_lock(&self.data_by_id).get(&id).cloned() {
			let index = self.db.face(id).map_or(0, |face| face.index);
			return FontRef::from_index(&data, index)
				.ok()
				.and_then(|font| nominal_glyph(&font, ch))
				.is_some();
		}
		self.db
			.with_face_data(id, |data, index| {
				FontRef::from_index(data, index)
					.ok()
					.and_then(|font| nominal_glyph(&font, ch))
					.is_some()
			})
			.unwrap_or(false)
	}

	fn face_bytes(&self, id: ID) -> Option<FontBytes> {
		if let Some(data) = read_lock(&self.data_by_id).get(&id) {
			return Some(data.clone());
		}
		let face = self.db.face(id)?;
		let data = match &face.source {
			Source::Binary(bytes) => Arc::new((**bytes).as_ref().to_vec()),
			source => self.load_path_bytes(source_path(source)?)?,
		};
		write_lock(&self.data_by_id).insert(id, data.clone());
		Some(data)
	}

	fn load_path_bytes(&self, path: &Path) -> Option<FontBytes> {
		if let Some(data) = read_lock(&self.data_by_path).get(path) {
			return Some(data.clone());
		}
		let data = match std::fs::read(path) {
			Ok(bytes) => Arc::new(bytes),
			Err(error) => {
				log::warn!("Failed to read font {}: {error}", path.display());
				return None;
			}
		};
		write_lock(&self.data_by_path).insert(path.to_path_buf(), data.clone());
		Some(data)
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

#[cfg(test)]
mod tests {
	use super::*;

	fn catalog() -> FontCatalog {
		FontCatalog::with_bundled_only()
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
				None => log::warn!("No system font covers {ch}; skipping (headless environment?)"),
			}
		}
	}

	#[test]
	fn family_normalization() {
		assert_eq!(normalize_family("JetBrains Mono"), "jetbrainsmono");
		assert_eq!(normalize_family("ヒラギノ角ゴ ProN"), "ヒラギノ角ゴpron");
		assert!(is_cjk('あ') && is_cjk('漢') && is_cjk('Ａ') && !is_cjk('A'));
		assert!(match_score(400, false, 400, false) < match_score(700, false, 400, false));
		assert!(match_score(700, false, 600, false) < match_score(500, false, 600, false));
		assert!(match_score(400, true, 400, false) > match_score(900, false, 400, false));
	}
}
