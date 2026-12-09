use nade_core::{AssetId, BitDepth, CompositionId, NodeId, SampleRate};
use std::collections::HashMap;
use std::path::Path;

use crate::{
	asset::{Asset, AssetType},
	composition::Composition,
	instance::{Instance, InstanceContent},
	node::Node,
	solid::{SolidSettings, SolidSource},
};
use nade_core::id::InstanceId;

/// Project is the top-level container that holds all compositions, assets, and nodes in a project.
#[derive(Debug)]
pub struct Project {
	/// Name of the project
	name: String,

	/// File path of the project. None if the project is unsaved.
	path: Option<std::path::PathBuf>,

	bitdepth: BitDepth,

	sample_rate: SampleRate,

	/// Vector of compositions in the project
	compositions: HashMap<CompositionId, Composition>,

	/// Vector of assets in the project
	assets: Vec<Asset>,

	/// Vector of nodes in the project
	nodes: Vec<Node>,

	/// IDs handed to the next created asset, composition and node.
	next_ids: NextIds,
}

/// ID counters of a [`Project`].
///
/// Each counter only grows, so the ID of a removed item is never handed out again.
/// A counter missing from the file reads as 0 and is raised to the largest existing ID + 1
/// on allocation, so counters can be added later without breaking older files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct NextIds {
	asset: usize,
	composition: usize,
	node: usize,
}

impl NextIds {
	/// Takes the next ID from `counter`. The ID is at least `after_existing`
	/// (the largest existing ID + 1), so it never collides with a live item even
	/// when the counter was not stored.
	fn take(counter: &mut usize, after_existing: usize) -> usize {
		let id = (*counter).max(after_existing);
		*counter = id + 1;
		id
	}
}

impl Project {
	//==== Constructor =========================================================
	/// Creates a new project with the given name
	pub fn new(name: impl Into<String>, bitdepth: BitDepth, sample_rate: SampleRate) -> Self {
		Self {
			name: name.into(),
			path: None,
			bitdepth,
			sample_rate,
			compositions: HashMap::new(),
			assets: Vec::new(),
			nodes: Vec::new(),
			next_ids: NextIds::default(),
		}
	}

	//==== Getter ==============================================================
	/// Returns a reference to the name of the project
	pub fn name(&self) -> &str {
		&self.name
	}

	/// Returns a reference to the file path of the project. None if the project is unsaved.
	pub fn path(&self) -> Option<&std::path::PathBuf> {
		self.path.as_ref()
	}

	/// Returns the bit depth of the project
	pub fn bitdepth(&self) -> BitDepth {
		self.bitdepth
	}

	/// Returns the sample rate of the project
	pub fn sample_rate(&self) -> SampleRate {
		self.sample_rate
	}

	/// Returns a reference to the list of compositions in the project
	pub fn compositions(&self) -> Vec<CompositionId> {
		self.compositions.values().map(|comp| comp.id()).collect()
	}

	/// Returns IDs of all assets in the project (flat).
	pub fn assets(&self) -> Vec<AssetId> {
		self.assets.iter().map(|asset| asset.id()).collect()
	}

	/// Iterates over every asset in insertion order (no allocation).
	pub fn iter_assets(&self) -> impl Iterator<Item = &Asset> {
		self.assets.iter()
	}

	/// Returns IDs of root assets (no parent) for the project tree.
	pub fn root_assets(&self) -> Vec<AssetId> {
		self.assets
			.iter()
			.filter(|asset| asset.parent.is_none())
			.map(|asset| asset.id())
			.collect()
	}

	/// Returns a reference to the list of nodes in the project
	pub fn nodes(&self) -> Vec<NodeId> {
		self.nodes.iter().map(|node| node.id()).collect()
	}

	//==== Factory Method ======================================================
	/// Adds a new root asset to the project with the given name and type.
	pub fn create_asset(&mut self, name: impl Into<String>, kind: AssetType) -> AssetId {
		self.create_asset_in(None, name, kind)
	}

	/// Adds a new asset under an optional parent folder.
	///
	/// A `parent` that is not an existing folder (one an undo removed while an import was in
	/// flight) puts the asset at the root instead, so it never ends up outside the tree.
	pub fn create_asset_in(&mut self, parent: Option<AssetId>, name: impl Into<String>, kind: AssetType) -> AssetId {
		let parent = parent.filter(|id| self.asset(*id).is_some_and(|asset| asset.kind() == AssetType::Folder));
		let after_existing = self
			.assets
			.iter()
			.map(|asset| asset.id().value() + 1)
			.max()
			.unwrap_or(0);
		let id = AssetId::new(NextIds::take(&mut self.next_ids.asset, after_existing));
		self.assets.push(Asset::new(id, name.into(), kind, parent));

		if let Some(parent_id) = parent
			&& let Some(parent_asset) = self.assets.iter_mut().find(|asset| asset.id() == parent_id)
		{
			parent_asset.children.push(id);
		}

		id
	}

	/// Creates a folder asset under an optional parent.
	pub fn create_folder(&mut self, name: impl Into<String>, parent: Option<AssetId>) -> AssetId {
		self.create_asset_in(parent, name, AssetType::Folder)
	}

	/// Imports a media file into the project tree.
	///
	/// The asset is named after the file without its extension; the
	/// extension stays a property of [`Asset::source_path`].
	///
	/// Returns `None` when the extension is not a supported media type.
	pub fn import_media(&mut self, path: impl AsRef<Path>, parent: Option<AssetId>) -> Option<AssetId> {
		let path = path.as_ref();
		let kind = AssetType::from_path(path)?;
		let name = path.file_stem()?.to_string_lossy().into_owned();
		let id = self.create_asset_in(parent, name, kind);
		if let Some(asset) = self.asset_mut(id) {
			asset.source_path = Some(path.to_path_buf());
		}
		Some(id)
	}

	/// Root folder new solids go in ([`SOLIDS_FOLDER`]), created when missing.
	pub fn solids_folder(&mut self) -> AssetId {
		let existing = self
			.assets
			.iter()
			.find(|asset| asset.parent.is_none() && asset.kind() == AssetType::Folder && asset.name == SOLIDS_FOLDER)
			.map(Asset::id);
		existing.unwrap_or_else(|| self.create_folder(SOLIDS_FOLDER, None))
	}

	/// Adds a solid asset to the [`SOLIDS_FOLDER`] folder.
	pub fn create_solid(&mut self, name: impl Into<String>, settings: SolidSettings) -> AssetId {
		let folder = self.solids_folder();
		let id = self.create_asset_in(Some(folder), name, AssetType::Solid);
		if let Some(asset) = self.asset_mut(id) {
			asset.solid = Some(settings);
		}
		id
	}

	/// Name for a new solid that no solid asset uses: `"Solid"`, then `"Solid 2"`, `"Solid 3"`, …
	pub fn next_solid_name(&self) -> String {
		let names: std::collections::HashSet<&str> = self
			.assets
			.iter()
			.filter(|asset| asset.kind() == AssetType::Solid)
			.map(|asset| asset.name.as_str())
			.collect();
		std::iter::once("Solid".to_string())
			.chain((2..).map(|number| format!("Solid {number}")))
			.find(|name| !names.contains(name.as_str()))
			.unwrap_or_default()
	}

	/// Settings of solid asset `id`.
	pub fn solid_settings(&self, id: AssetId) -> Option<SolidSettings> {
		self.asset(id).filter(|asset| asset.kind() == AssetType::Solid)?.solid
	}

	/// Layer content that plays solid asset `id`.
	pub fn solid_content(&self, id: AssetId) -> Option<InstanceContent> {
		let settings = self.solid_settings(id)?;
		Some(InstanceContent::Solid(SolidSource::from_asset(id, settings)))
	}

	/// Number of layers, in every composition, that play solid asset `id`.
	pub fn solid_usage(&self, id: AssetId) -> usize {
		self.compositions
			.values()
			.flat_map(Composition::all_objects)
			.filter(|instance| {
				instance
					.content()
					.as_solid()
					.is_some_and(|source| source.asset == Some(id))
			})
			.count()
	}

	/// Changes solid asset `id` and every layer that plays it (After Effects' Solid Settings).
	///
	/// Returns the number of layers that play the solid, or `None` when `id` is not a solid.
	pub fn set_solid_settings(&mut self, id: AssetId, settings: SolidSettings) -> Option<usize> {
		let asset = self.asset_mut(id).filter(|asset| asset.kind() == AssetType::Solid)?;
		asset.solid = Some(settings);
		let mut layers = 0;
		for instance in self.compositions.values_mut().flat_map(Composition::all_objects_mut) {
			if let Some(source) = instance.content_mut().solid_mut()
				&& source.asset == Some(id)
			{
				source.settings = settings;
				layers += 1;
			}
		}
		Some(layers)
	}

	/// Makes every solid layer play a solid asset and draw that asset's settings.
	///
	/// A layer whose asset exists takes the asset's settings, so a copy that drifted (a
	/// hand-edited file) cannot spread to the other layers on its next edit. A layer whose asset
	/// is missing (or is not a solid) loses it; each layer without an asset then gets its own new
	/// solid asset, named after the layer, with the layer's settings, so no two of them start out
	/// linked. Returns how many assets were created.
	pub fn repair_solid_layers(&mut self) -> usize {
		let solids: HashMap<AssetId, SolidSettings> = self
			.assets
			.iter()
			.filter(|asset| asset.kind() == AssetType::Solid)
			.filter_map(|asset| Some((asset.id(), asset.solid?)))
			.collect();
		let mut composition_ids: Vec<CompositionId> = self.compositions.keys().copied().collect();
		composition_ids.sort();

		let mut unbacked = Vec::new();
		for composition_id in composition_ids {
			let Some(composition) = self.compositions.get_mut(&composition_id) else {
				continue;
			};
			for instance in composition.all_objects_mut() {
				let Some(source) = instance.content_mut().solid_mut() else {
					continue;
				};
				match source.asset.and_then(|asset| solids.get(&asset)) {
					Some(settings) => source.settings = *settings,
					None => {
						source.asset = None;
						let settings = source.settings;
						unbacked.push((composition_id, instance.id(), instance.name().to_string(), settings));
					}
				}
			}
		}

		for (composition_id, instance_id, name, settings) in &unbacked {
			let asset = self.create_solid(name.clone(), *settings);
			if let Some(source) = self
				.compositions
				.get_mut(composition_id)
				.and_then(|composition| composition.get_mut(*instance_id))
				.and_then(|instance| instance.content_mut().solid_mut())
			{
				source.asset = Some(asset);
			}
		}
		unbacked.len()
	}

	/// Adds a new composition to the project with the given description and returns its ID
	pub fn create_composition(&mut self, name: impl Into<String>, width: u32, height: u32, fps: f32) -> CompositionId {
		let after_existing = self.compositions.keys().map(|id| id.value() + 1).max().unwrap_or(0);
		let id = CompositionId::new(NextIds::take(&mut self.next_ids.composition, after_existing));
		let composition = Composition::new(id, name, width, height, fps);

		self.compositions.insert(id, composition);

		id
	}

	/// Whether `outer` plays `inner`, directly or through other nested comps
	/// (or is `inner` itself). Nesting `inner` into `outer` would then loop.
	pub fn contains_composition(&self, outer: CompositionId, inner: CompositionId) -> bool {
		let mut stack = vec![outer];
		let mut seen = std::collections::HashSet::new();
		while let Some(id) = stack.pop() {
			if id == inner {
				return true;
			}
			if seen.insert(id)
				&& let Some(composition) = self.composition(&id)
			{
				stack.extend(composition.nested_compositions());
			}
		}
		false
	}

	/// Whether `inner` can be placed as a layer inside `outer`.
	pub fn can_nest(&self, outer: CompositionId, inner: CompositionId) -> bool {
		self.composition(&inner).is_some() && !self.contains_composition(inner, outer)
	}

	/// After Effects' Pre-compose (move all attributes): moves `layers` of
	/// `composition` into a new composition of the same size, frame rate and
	/// length, and replaces them with one layer playing it. Returns the new
	/// composition and the layer that plays it.
	pub fn precompose(
		&mut self,
		composition: CompositionId,
		layers: &[InstanceId],
		name: impl Into<String>,
		time: f32,
	) -> Option<(CompositionId, InstanceId)> {
		let source = self.composition(&composition)?;
		let mut moved: Vec<Instance> = layers.iter().filter_map(|id| source.get(*id)).cloned().collect();
		if moved.is_empty() {
			return None;
		}
		moved.sort_by_key(|instance| (instance.track_index(), instance.id()));
		let (width, height, fps, duration) = (source.width(), source.height(), source.fps(), source.duration());
		let top_track = moved[0].track_index();
		let name = name.into();
		let moved_ids: Vec<InstanceId> = moved.iter().map(Instance::id).collect();

		let nested_id = self.create_composition(name.clone(), width, height, fps);
		let node_id = self.create_node();

		// 外へ残る親子関係は見た目を保ったまま外す
		let source = self.composition_mut(&composition)?;
		for id in source.all_objects().map(Instance::id).collect::<Vec<_>>() {
			let Some(parent) = source.get(id).and_then(|instance| instance.parent) else {
				continue;
			};
			if moved_ids.contains(&id) != moved_ids.contains(&parent) {
				source.set_parent(id, None, time);
			}
		}
		let moved: Vec<Instance> = moved_ids.iter().filter_map(|id| source.get(*id)).cloned().collect();
		for id in &moved_ids {
			source.remove(*id);
		}
		source.insert_track(top_track);
		let mut layer = Instance::new(InstanceId::new(0), node_id, &name, 0.0, duration);
		layer.set_content(InstanceContent::Composition(nested_id));
		let layer_id = source.insert_instance(layer, Some(top_track));
		source.compact_tracks();

		let nested = self.composition_mut(&nested_id)?;
		nested.set_duration(duration);
		let mut id_map = HashMap::new();
		for instance in moved {
			let (old, track) = (instance.id(), instance.track_index());
			let new = nested.insert_instance(instance, Some(track));
			id_map.insert(old, new);
		}
		for new in id_map.values().copied().collect::<Vec<_>>() {
			if let Some(instance) = nested.get_mut(new) {
				instance.parent = instance.parent.and_then(|parent| id_map.get(&parent).copied());
			}
		}
		nested.compact_tracks();
		Some((nested_id, layer_id))
	}

	/// Adds a new node to the project and returns its ID
	pub fn create_node(&mut self) -> NodeId {
		let after_existing = self.nodes.iter().map(|node| node.id().value() + 1).max().unwrap_or(0);
		let id = NodeId::new(NextIds::take(&mut self.next_ids.node, after_existing));
		let node = Node::new(id);

		self.nodes.push(node);

		id
	}

	//==== Find Method =========================================================
	/// Returns a reference to the asset with the given ID
	pub fn asset(&self, id: AssetId) -> Option<&Asset> {
		self.assets.iter().find(|asset| asset.id() == id)
	}

	/// Returns a mutable reference to the asset with the given ID.
	pub fn asset_mut(&mut self, id: AssetId) -> Option<&mut Asset> {
		self.assets.iter_mut().find(|asset| asset.id() == id)
	}

	/// Returns a reference to the composition with the given ID.
	/// None if it does not exist.
	pub fn composition(&self, id: &CompositionId) -> Option<&Composition> {
		self.compositions.values().find(|comp| comp.id() == *id)
	}

	/// Returns a mutable reference to the composition with the given ID
	/// None if it ID does not exist.
	pub fn composition_mut(&mut self, id: &CompositionId) -> Option<&mut Composition> {
		self.compositions.values_mut().find(|comp| comp.id() == *id)
	}

	/// Returns a reference to the node with the given ID.
	/// None if it does not exist.
	pub fn node(&self, id: &NodeId) -> Option<&Node> {
		self.nodes.iter().find(|node| node.id() == *id)
	}

	/// Returns a mutable reference to the node with the given ID.
	/// None if it does not exist.
	pub fn node_mut(&mut self, id: &NodeId) -> Option<&mut Node> {
		self.nodes.iter_mut().find(|node| node.id() == *id)
	}

	//==== History =============================================================
	/// Copy of every composition and asset, used for undo / redo.
	///
	/// Assets are part of it because a solid's settings live in its asset and in the layers that
	/// play it; restoring only one side would leave them out of step.
	pub fn snapshot(&self) -> ProjectSnapshot {
		ProjectSnapshot {
			compositions: self.compositions.clone(),
			assets: self.assets.clone(),
		}
	}

	/// Restore compositions and assets captured by [`Project::snapshot`].
	pub fn restore(&mut self, snapshot: ProjectSnapshot) {
		self.compositions = snapshot.compositions;
		self.assets = snapshot.assets;
	}

	//==== Update Method =======================================================
	/// Writes the project to its file. Fails when the project was never saved.
	pub fn save(&self) -> Result<(), std::io::Error> {
		let path = self
			.path
			.as_ref()
			.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "project has no file yet"))?;
		self.write_to(path)
	}

	/// Saves the project to the given file path and remembers it. The project
	/// takes the file name (without extension) as its name.
	pub fn save_as(&mut self, path: impl Into<std::path::PathBuf>) -> Result<(), std::io::Error> {
		let path = path.into();
		if let Some(stem) = path.file_stem() {
			self.name = stem.to_string_lossy().into_owned();
		}
		self.write_to(&path)?;
		self.path = Some(path);
		Ok(())
	}

	fn write_to(&self, path: &Path) -> Result<(), std::io::Error> {
		let mut compositions: Vec<&Composition> = self.compositions.values().collect();
		compositions.sort_by_key(|comp| comp.id());
		let file = ProjectFileRef {
			format: PROJECT_FORMAT,
			name: &self.name,
			bitdepth: self.bitdepth,
			sample_rate: self.sample_rate,
			compositions,
			assets: &self.assets,
			nodes: self.nodes.len(),
			next_ids: self.next_ids,
		};
		let json = serde_json::to_vec_pretty(&file).map_err(std::io::Error::other)?;
		// 書き込み途中で落ちても元のファイルを壊さないよう、一時ファイルから置き換える
		let temporary = path.with_extension("nade-tmp");
		std::fs::write(&temporary, json)?;
		std::fs::rename(&temporary, path)
	}

	/// Reads a project written by [`Project::save_as`].
	pub fn open(path: impl Into<std::path::PathBuf>) -> Result<Self, std::io::Error> {
		let path = path.into();
		let bytes = std::fs::read(&path)?;
		let file: ProjectFile = serde_json::from_slice(&bytes)
			.map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
		if file.format > PROJECT_FORMAT {
			return Err(std::io::Error::new(
				std::io::ErrorKind::InvalidData,
				format!("project format {} is newer than this version of Nade", file.format),
			));
		}
		if file.nodes > MAX_PROJECT_NODES {
			// 壊れた/悪意あるファイルの巨大なノード数で確保が爆発しないように弾く
			return Err(std::io::Error::new(
				std::io::ErrorKind::InvalidData,
				format!("project node count {} exceeds limit {MAX_PROJECT_NODES}", file.nodes),
			));
		}
		let mut project = Self {
			name: file.name,
			path: Some(path),
			bitdepth: file.bitdepth,
			sample_rate: file.sample_rate,
			compositions: file
				.compositions
				.into_iter()
				.map(|composition| (composition.id(), composition))
				.collect(),
			assets: migrate_assets(file.format, file.assets),
			nodes: (0..file.nodes).map(|index| Node::new(NodeId::new(index))).collect(),
			// 古いファイルには無い。採番時に既存の最大 ID + 1 以上へ補正される
			next_ids: file.next_ids.unwrap_or_default(),
		};
		// 形式 5 以前の平面はレイヤーに直接埋め込まれている。レイヤーごとに平面アセットを作る
		project.repair_solid_layers();
		Ok(project)
	}
}

/// Version of the `.nade` file layout.
///
/// 2: media asset names no longer include the file extension.
/// 3: text layers store a full `TextDocument` (the flat format 2 text still loads).
/// 4: text styles and spans may carry effect stacks (`effects`, `effect_scope`); older files
///    read with empty stacks, and older versions refuse these files instead of silently
///    dropping the text effects.
/// 5: the project and each composition store ID counters (`next_ids`, `next_instance_id`);
///    older files allocate after the largest existing ID, and older versions refuse these
///    files because they would allocate IDs that are already in use.
/// 6: solids are assets (`Solid` asset kind with `solid` settings) and solid layers name theirs
///    (`asset`); opening an older file gives each solid layer its own solid asset, and older
///    versions refuse these files because they cannot read the `Solid` asset kind.
const PROJECT_FORMAT: u32 = 6;

/// Name of the root folder new solids are created in.
pub const SOLIDS_FOLDER: &str = "Solids";

/// Upper bound on the node count a project file may declare (each one is allocated on open).
const MAX_PROJECT_NODES: usize = 1_000_000;

/// Upgrades assets read from an older file layout.
fn migrate_assets(format: u32, mut assets: Vec<Asset>) -> Vec<Asset> {
	if format < 2 {
		for asset in &mut assets {
			// 取り込んだままの名前だけ拡張子を外す（ユーザーが付けた名前はそのまま）
			let Some(path) = &asset.source_path else {
				continue;
			};
			if path.file_name().is_some_and(|file| *file == *asset.name)
				&& let Some(stem) = path.file_stem()
			{
				asset.name = stem.to_string_lossy().into_owned();
			}
		}
	}
	assets
}

#[derive(serde::Serialize)]
struct ProjectFileRef<'a> {
	format: u32,
	name: &'a str,
	bitdepth: BitDepth,
	sample_rate: SampleRate,
	compositions: Vec<&'a Composition>,
	assets: &'a [Asset],
	nodes: usize,
	next_ids: NextIds,
}

#[derive(serde::Deserialize)]
struct ProjectFile {
	format: u32,
	name: String,
	bitdepth: BitDepth,
	sample_rate: SampleRate,
	compositions: Vec<Composition>,
	assets: Vec<Asset>,
	nodes: usize,
	#[serde(default)]
	next_ids: Option<NextIds>,
}

/// Editable state of a project at one point in time.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectSnapshot {
	compositions: HashMap<CompositionId, Composition>,
	assets: Vec<Asset>,
}

impl Default for Project {
	fn default() -> Self {
		Self::new("Untitled Project", BitDepth::I8, SampleRate::Hz48000)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_create_project() {
		let bitdepth_case = BitDepth::I8;
		let sample_rate_case = SampleRate::Hz48000;

		let project = Project::new("Test Project", bitdepth_case, sample_rate_case);

		assert_eq!(project.name, "Test Project");
		assert_eq!(project.bitdepth, bitdepth_case);
		assert_eq!(project.sample_rate, sample_rate_case);
		assert!(project.path.is_none());
		assert!(project.compositions.is_empty());
		assert!(project.assets.is_empty());
		assert!(project.nodes.is_empty());
	}

	#[test]
	fn test_create_asset() {
		let mut project = Project::default();
		let asset_id = project.create_asset("Test Asset", AssetType::Video);

		assert_eq!(asset_id, AssetId::new(0));
		assert_eq!(project.assets.len(), 1);
		project.asset(asset_id).expect("");
		assert_eq!(project.asset(asset_id).unwrap().id(), asset_id);
		assert_eq!(project.asset(asset_id).unwrap().name, "Test Asset");
		assert_eq!(project.asset(asset_id).unwrap().kind(), AssetType::Video);
	}

	#[test]
	fn create_asset_in_builds_hierarchy() {
		let mut project = Project::default();
		let folder = project.create_folder("Assets", None);
		let child = project.create_asset_in(Some(folder), "clip.mov", AssetType::Video);

		assert_eq!(project.root_assets(), vec![folder]);
		assert_eq!(project.asset(folder).unwrap().children, vec![child]);
		assert_eq!(project.asset(child).unwrap().parent, Some(folder));
	}

	#[test]
	fn ids_are_not_reused_after_removal() {
		let mut project = Project::default();
		project.create_asset("A", AssetType::Video);
		let b = project.create_asset("B", AssetType::Video);
		// アセット削除 API はまだ無いので、削除済みの状態を直接作る
		project.assets.retain(|asset| asset.id() != b);
		let c = project.create_asset("C", AssetType::Video);
		assert_ne!(c, b);

		project.create_node();
		let node = project.create_node();
		project.nodes.retain(|item| item.id() != node);
		assert_ne!(project.create_node(), node);

		project.create_composition("A", 16, 16, 30.0);
		let comp = project.create_composition("B", 16, 16, 30.0);
		project.compositions.remove(&comp);
		assert_ne!(project.create_composition("C", 16, 16, 30.0), comp);
	}

	#[test]
	fn ids_survive_undo_of_a_creation() {
		let mut project = Project::default();
		let before = project.snapshot();
		let undone = project.create_composition("Undone", 16, 16, 30.0);
		project.restore(before);

		assert_ne!(project.create_composition("Next", 16, 16, 30.0), undone);
	}

	#[test]
	fn snapshot_restores_compositions() {
		let mut project = Project::default();
		let comp = project.create_composition("Main", 1920, 1080, 30.0);
		let before = project.snapshot();
		let node = project.create_node();
		project.composition_mut(&comp).unwrap().add_instance(node);
		assert_ne!(project.snapshot(), before);

		project.restore(before.clone());
		assert_eq!(project.snapshot(), before);
		assert!(project.composition(&comp).unwrap().is_empty());
	}

	#[test]
	fn save_and_open_round_trip() {
		let dir = std::env::temp_dir().join(format!("nade-project-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("Round Trip.nade");

		let mut project = Project::default();
		let folder = project.create_folder("Assets", None);
		let clip = project.import_media("/tmp/clip.mp4", Some(folder)).unwrap();
		project.asset_mut(clip).unwrap().media_info = Some(nade_core::MediaInfo::still(4, 4));
		let comp = project.create_composition("Main", 1280, 720, 24.0);
		let node = project.create_node();
		{
			let composition = project.composition_mut(&comp).unwrap();
			composition.set_background([0.1, 0.2, 0.3, 1.0]);
			let layer = composition.add_instance_named(node, "Title");
			layer.set_content(crate::InstanceContent::text("Hello"));
			layer
				.animation
				.curve_mut(crate::TransformProperty::Opacity)
				.add_key(1.0, 0.5);
			layer.source_offset = 0.25;
		}
		assert!(project.save().is_err(), "unsaved projects need a path");
		project.save_as(&path).unwrap();
		assert_eq!(project.name(), "Round Trip");

		let opened = Project::open(&path).unwrap();
		assert_eq!(opened.snapshot(), project.snapshot());
		assert_eq!(opened.name(), "Round Trip");
		assert_eq!(opened.next_ids, project.next_ids);
		assert_eq!(opened.path(), Some(&path));
		assert_eq!(opened.asset(clip), project.asset(clip));
		assert_eq!(opened.nodes().len(), 1);
		assert!(Project::open(dir.join("missing.nade")).is_err());
	}

	/// Format 1 stored imported names with their extension; opening strips it
	/// from untouched names only.
	#[test]
	fn opening_rejects_absurd_node_counts() {
		let dir = std::env::temp_dir().join(format!("nade-node-limit-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("Huge.nade");
		Project::default().save_as(&path).unwrap();
		let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
		file["nodes"] = 90_000_000_000_u64.into();
		std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

		let error = Project::open(&path).unwrap_err();
		assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
		assert!(error.to_string().contains("exceeds limit"));
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn opening_format_1_strips_extensions_from_imported_names() {
		let dir = std::env::temp_dir().join(format!("nade-migrate-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("Old.nade");

		let mut project = Project::default();
		let clip = project.import_media("/tmp/clip.mp4", None).unwrap();
		let hero = project.import_media("/tmp/b-roll.mov", None).unwrap();
		project.asset_mut(clip).unwrap().name = "clip.mp4".into();
		project.asset_mut(hero).unwrap().name = "Hero.mov".into();
		project.save_as(&path).unwrap();

		let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
		file["format"] = 1.into();
		std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

		let opened = Project::open(&path).unwrap();
		assert_eq!(opened.asset(clip).unwrap().name, "clip");
		assert_eq!(opened.asset(hero).unwrap().name, "Hero.mov");
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn opening_format_4_allocates_after_the_largest_ids() {
		let dir = std::env::temp_dir().join(format!("nade-counters-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("Counters.nade");

		let mut project = Project::default();
		project.create_asset("A", AssetType::Video);
		let asset = project.create_asset("B", AssetType::Video);
		project.create_composition("A", 16, 16, 30.0);
		let comp = project.create_composition("B", 16, 16, 30.0);
		let node = project.create_node();
		let layer = project.composition_mut(&comp).unwrap().add_instance(node).id();
		project.save_as(&path).unwrap();

		// A format 4 file has no ID counters at all.
		let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
		file["format"] = 4.into();
		file.as_object_mut().unwrap().remove("next_ids");
		for composition in file["compositions"].as_array_mut().unwrap() {
			composition.as_object_mut().unwrap().remove("next_instance_id");
		}
		std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

		let mut opened = Project::open(&path).unwrap();
		assert_eq!(opened.create_asset("C", AssetType::Video).value(), asset.value() + 1);
		assert_eq!(opened.create_composition("C", 16, 16, 30.0).value(), comp.value() + 1);
		assert_eq!(opened.create_node().value(), node.value() + 1);
		let next_layer = opened.composition_mut(&comp).unwrap().add_instance(node).id();
		assert_eq!(next_layer.value(), layer.value() + 1);
		std::fs::remove_dir_all(&dir).unwrap();
	}

	fn solid_layer(project: &mut Project, composition: CompositionId, asset: AssetId) -> InstanceId {
		let node = project.create_node();
		let content = project.solid_content(asset).unwrap();
		let layer = project.composition_mut(&composition).unwrap().add_instance(node);
		layer.set_content(content);
		layer.id()
	}

	fn layer_solid(project: &Project, composition: CompositionId, layer: InstanceId) -> SolidSource {
		*project
			.composition(&composition)
			.and_then(|comp| comp.get(layer))
			.and_then(|layer| layer.content().as_solid())
			.unwrap()
	}

	/// New solids share one root "Solids" folder and take the next free number.
	#[test]
	fn solids_are_assets_in_the_solids_folder() {
		let mut project = Project::default();
		let settings = SolidSettings::new(1920.0, 1080.0, [1.0, 0.0, 0.0, 1.0]);
		assert_eq!(project.next_solid_name(), "Solid");
		let first = project.create_solid(project.next_solid_name(), settings);
		let second = project.create_solid(project.next_solid_name(), settings);

		let folder = project.solids_folder();
		assert_eq!(project.asset(folder).unwrap().name, SOLIDS_FOLDER);
		assert_eq!(project.asset(folder).unwrap().children, [first, second]);
		assert_eq!(project.root_assets(), [folder]);
		assert_eq!(project.asset(second).unwrap().name, "Solid 2");
		assert_eq!(project.next_solid_name(), "Solid 3");
		assert_eq!(project.asset(first).unwrap().kind(), AssetType::Solid);
		assert_eq!(project.solid_settings(first), Some(settings));
		assert!(project.solid_content(folder).is_none(), "folders are not solids");

		project.asset_mut(first).unwrap().name = "Backdrop".into();
		assert_eq!(project.next_solid_name(), "Solid");
	}

	/// Solid Settings change the asset and every layer that plays it, in every composition.
	#[test]
	fn solid_settings_reach_every_layer_of_the_asset() {
		let mut project = Project::default();
		let main = project.create_composition("Main", 1920, 1080, 30.0);
		let other = project.create_composition("Other", 1920, 1080, 30.0);
		let red = project.create_solid("Red", SolidSettings::new(100.0, 100.0, [1.0, 0.0, 0.0, 1.0]));
		let blue = project.create_solid("Blue", SolidSettings::new(100.0, 100.0, [0.0, 0.0, 1.0, 1.0]));
		let a = solid_layer(&mut project, main, red);
		let b = solid_layer(&mut project, other, red);
		let c = solid_layer(&mut project, main, blue);
		assert_eq!(project.solid_usage(red), 2);

		let green = SolidSettings::new(640.0, 360.0, [0.0, 1.0, 0.0, 1.0]);
		assert_eq!(project.set_solid_settings(red, green), Some(2));

		assert_eq!(project.solid_settings(red), Some(green));
		assert_eq!(layer_solid(&project, main, a), SolidSource::from_asset(red, green));
		assert_eq!(layer_solid(&project, other, b), SolidSource::from_asset(red, green));
		assert_eq!(layer_solid(&project, main, c).settings.color, [0.0, 0.0, 1.0, 1.0]);
		let folder = project.solids_folder();
		assert_eq!(project.set_solid_settings(folder, green), None);
	}

	/// Undo brings back a solid's asset settings together with its layers.
	#[test]
	fn snapshots_restore_solid_assets_with_their_layers() {
		let mut project = Project::default();
		let main = project.create_composition("Main", 1920, 1080, 30.0);
		let red = SolidSettings::new(100.0, 100.0, [1.0, 0.0, 0.0, 1.0]);
		let solid = project.create_solid("Red", red);
		let layer = solid_layer(&mut project, main, solid);
		let before = project.snapshot();

		project.set_solid_settings(solid, SolidSettings::new(5.0, 5.0, [0.0; 4]));
		let added = project.create_solid("Added", red);
		project.restore(before);

		assert_eq!(project.solid_settings(solid), Some(red));
		assert_eq!(layer_solid(&project, main, layer).settings, red);
		assert!(project.asset(added).is_none());
	}

	/// Layers without a (valid) asset each get their own, so they do not start out linked.
	#[test]
	fn unbacked_solids_get_their_own_assets() {
		let mut project = Project::default();
		let main = project.create_composition("Main", 1920, 1080, 30.0);
		let video = project.create_asset("Clip", AssetType::Video);
		let node = project.create_node();
		let (first, second, stale) = {
			let comp = project.composition_mut(&main).unwrap();
			let first = comp.add_instance_named(node, "Back");
			first.set_content(InstanceContent::solid(10.0, 10.0, [1.0; 4]));
			let first = first.id();
			let second = comp.add_instance_named(node, "Front");
			second.set_content(InstanceContent::solid(10.0, 10.0, [1.0; 4]));
			let second = second.id();
			let stale = comp.add_instance_named(node, "Stale");
			stale.set_content(InstanceContent::Solid(SolidSource::from_asset(
				video,
				SolidSettings::new(20.0, 20.0, [0.5; 4]),
			)));
			(first, second, stale.id())
		};

		assert_eq!(project.repair_solid_layers(), 3);
		assert_eq!(project.repair_solid_layers(), 0, "a second pass finds nothing");

		let first = layer_solid(&project, main, first);
		let second = layer_solid(&project, main, second);
		let stale = layer_solid(&project, main, stale);
		let assets = [first.asset.unwrap(), second.asset.unwrap(), stale.asset.unwrap()];
		assert_ne!(assets[0], assets[1]);
		assert_ne!(assets[2], video);
		assert_eq!(project.asset(assets[0]).unwrap().name, "Back");
		assert_eq!(project.solid_settings(assets[2]), Some(stale.settings));
		assert_eq!(project.solid_usage(assets[0]), 1);
	}

	/// A layer copy that disagrees with its asset takes the asset's settings.
	#[test]
	fn drifted_solid_layers_take_their_asset_settings() {
		let mut project = Project::default();
		let main = project.create_composition("Main", 1920, 1080, 30.0);
		let red = SolidSettings::new(100.0, 100.0, [1.0, 0.0, 0.0, 1.0]);
		let solid = project.create_solid("Red", red);
		let layer = solid_layer(&mut project, main, solid);
		project
			.composition_mut(&main)
			.and_then(|comp| comp.get_mut(layer))
			.and_then(|layer| layer.content_mut().solid_mut())
			.unwrap()
			.settings
			.color = [0.0, 0.0, 1.0, 1.0];

		assert_eq!(project.repair_solid_layers(), 0);
		assert_eq!(layer_solid(&project, main, layer), SolidSource::from_asset(solid, red));
	}

	/// An import whose folder an undo removed lands at the root.
	#[test]
	fn assets_whose_parent_is_gone_land_at_the_root() {
		let mut project = Project::default();
		let before = project.snapshot();
		let folder = project.create_folder("Footage", None);
		project.restore(before);
		let clip = project.create_asset("clip.mov", AssetType::Video);

		let orphan = project.create_asset_in(Some(folder), "late.mov", AssetType::Video);
		let not_folder = project.create_asset_in(Some(clip), "inside.mov", AssetType::Video);

		assert_eq!(project.asset(orphan).unwrap().parent, None);
		assert_eq!(project.asset(not_folder).unwrap().parent, None);
		assert_eq!(project.root_assets(), [clip, orphan, not_folder]);
	}

	/// A format 5 file stored solids inside the layers; opening it moves them into assets.
	#[test]
	fn opening_format_5_turns_inline_solids_into_assets() {
		let dir = std::env::temp_dir().join(format!("nade-solids-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("Solids.nade");

		let mut project = Project::default();
		let comp = project.create_composition("Main", 1920, 1080, 30.0);
		let node = project.create_node();
		let layer = {
			let layer = project
				.composition_mut(&comp)
				.unwrap()
				.add_instance_named(node, "Backdrop");
			layer.set_content(InstanceContent::solid(320.0, 180.0, [0.25, 0.5, 1.0, 1.0]));
			layer.id()
		};
		project.save_as(&path).unwrap();
		let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
		file["format"] = 5.into();
		let content = &file["compositions"][0]["instances"][0]["content"]["Solid"];
		assert!(
			content.get("asset").is_none(),
			"unbacked solids store no asset: {content}"
		);
		std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

		let opened = Project::open(&path).unwrap();
		let source = layer_solid(&opened, comp, layer);
		let asset = opened.asset(source.asset.expect("adopted")).unwrap();
		assert_eq!(asset.name, "Backdrop");
		assert_eq!(
			asset.solid,
			Some(SolidSettings::new(320.0, 180.0, [0.25, 0.5, 1.0, 1.0]))
		);
		assert_eq!(opened.asset(asset.parent.unwrap()).unwrap().name, SOLIDS_FOLDER);

		// The upgraded project saves and reopens unchanged.
		opened.save().unwrap();
		let reopened = Project::open(&path).unwrap();
		assert_eq!(reopened.snapshot(), opened.snapshot());
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn missing_counters_inside_next_ids_read_as_zero() {
		let ids: NextIds = serde_json::from_str(r#"{"asset": 3}"#).unwrap();
		assert_eq!(
			ids,
			NextIds {
				asset: 3,
				composition: 0,
				node: 0
			}
		);
	}

	#[test]
	fn text_documents_round_trip_through_project_files() {
		let dir = std::env::temp_dir().join(format!("nade-text-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("Text.nade");

		let mut document = nade_typography::TextDocument::new("Hello\n世界");
		document.paragraph.writing_mode = nade_typography::WritingMode::VerticalRl;
		document.paragraph.block_alignment = nade_typography::BlockAlign::FirstBaseline;
		document.default_style.font.weight = 700;
		document.default_style.tracking = 80.0;
		document.appearance.add_stroke(nade_typography::TextStroke::default());
		document.animation.tracking.add_key(0.5, 0.0);
		document.source_text.add_key(1.5, "Bye", Vec::new());
		document.add_animator(nade_typography::TextAnimator::new(0, "Fade"));

		let mut project = Project::default();
		let comp = project.create_composition("Main", 640, 360, 30.0);
		let node = project.create_node();
		let layer = project
			.composition_mut(&comp)
			.unwrap()
			.add_instance_named(node, "Title");
		layer.set_content(crate::InstanceContent::from_text_document(document.clone()));
		let layer = layer.id();
		project.save_as(&path).unwrap();

		let opened = Project::open(&path).unwrap();
		assert_eq!(opened.snapshot(), project.snapshot());
		let content = opened.composition(&comp).unwrap().get(layer).unwrap().content();
		assert_eq!(content.as_text_document(), Some(&document));
		std::fs::remove_dir_all(&dir).unwrap();
	}

	/// Text effects survive a save, and format 3 files (written before them) open without any.
	#[test]
	fn text_effects_round_trip_and_format_3_opens_without_them() {
		let dir = std::env::temp_dir().join(format!("nade-text-effects-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("Effects.nade");

		let mut project = Project::default();
		let comp = project.create_composition("Main", 640, 360, 30.0);
		let node = project.create_node();
		let layer = project
			.composition_mut(&comp)
			.unwrap()
			.add_instance_named(node, "Title");
		let mut document = nade_typography::TextDocument::new("Glow");
		document.default_style.effects.add(crate::EffectKind::Glow);
		document.default_style.effect_scope = nade_typography::TextEffectScope::Glyph;
		layer.set_content(crate::InstanceContent::from_text_document(document.clone()));
		let layer = layer.id();
		project.save_as(&path).unwrap();
		let opened = Project::open(&path).unwrap();
		let content = opened.composition(&comp).unwrap().get(layer).unwrap().content();
		assert_eq!(content.as_text_document(), Some(&document));

		// A format 3 file has no effect fields at all.
		let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
		assert_eq!(file["format"], PROJECT_FORMAT);
		file["format"] = 3.into();
		strip_effects(&mut file);
		std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
		let opened = Project::open(&path).unwrap();
		let content = opened.composition(&comp).unwrap().get(layer).unwrap().content();
		let style = &content.as_text_document().expect("text layer").default_style;
		assert!(style.effects.is_empty());
		assert_eq!(style.effect_scope, nade_typography::TextEffectScope::Span);
		std::fs::remove_dir_all(&dir).unwrap();
	}

	/// Drops every text style's `effects` / `effect_scope`, as format 3 never wrote them.
	fn strip_effects(value: &mut serde_json::Value) {
		match value {
			serde_json::Value::Object(map) => {
				if map.contains_key("font_size") {
					map.remove("effects");
					map.remove("effect_scope");
				}
				map.values_mut().for_each(strip_effects);
			}
			serde_json::Value::Array(items) => items.iter_mut().for_each(strip_effects),
			_ => {}
		}
	}

	/// Format 2 stored text layers as a flat `{ text, font_path, font_size, spacing, fill_color }`.
	#[test]
	fn opening_format_2_migrates_flat_text_layers() {
		let dir = std::env::temp_dir().join(format!("nade-legacy-text-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("Old Text.nade");

		let mut project = Project::default();
		let comp = project.create_composition("Main", 640, 360, 30.0);
		let node = project.create_node();
		let layer = project
			.composition_mut(&comp)
			.unwrap()
			.add_instance_named(node, "Title");
		layer.set_content(crate::InstanceContent::text("placeholder"));
		let layer = layer.id();
		project.save_as(&path).unwrap();

		// Rewrite the saved layer the way format 2 wrote it.
		let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
		file["format"] = 2.into();
		let mut patched = 0;
		patch_text_contents(&mut file, &mut patched);
		assert_eq!(patched, 1, "the saved file holds one text layer");
		std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

		let opened = Project::open(&path).unwrap();
		let content = opened.composition(&comp).unwrap().get(layer).unwrap().content();
		let document = content.as_text_document().expect("text layer");
		assert_eq!(document.text, "Legacy");
		assert_eq!(document.default_style.font.family, "Rubik");
		assert_eq!(document.default_style.font.custom_path, None);
		assert_eq!(document.default_style.font_size, 32.0);
		assert!((document.default_style.tracking_px() - 4.0).abs() < 1e-4);
		assert!((document.default_style.tracking - 125.0).abs() < 1e-3);
		assert_eq!(
			document.appearance.fill,
			nade_typography::FillStyle::Solid([1.0, 0.5, 0.0, 1.0])
		);
		std::fs::remove_dir_all(&dir).unwrap();
	}

	/// Replaces every `{"Text": {...}}` object with the format 2 flat text.
	fn patch_text_contents(value: &mut serde_json::Value, patched: &mut usize) {
		match value {
			serde_json::Value::Object(map) => {
				if let Some(text) = map.get_mut("Text")
					&& text.get("default_style").is_some()
				{
					*text = serde_json::json!({
						"text": "Legacy",
						"font_path": "assets/fonts/Rubik/Rubik_regular.ttf",
						"font_size": 32.0,
						"spacing": 4.0,
						"fill_color": [1.0, 0.5, 0.0, 1.0],
					});
					*patched += 1;
					return;
				}
				for child in map.values_mut() {
					patch_text_contents(child, patched);
				}
			}
			serde_json::Value::Array(items) => {
				for child in items {
					patch_text_contents(child, patched);
				}
			}
			_ => {}
		}
	}

	#[test]
	fn import_media_sets_source_path() {
		let mut project = Project::default();
		let folder = project.create_folder("Assets", None);
		let id = project
			.import_media("/tmp/demo.png", Some(folder))
			.expect("png is supported");

		let asset = project.asset(id).unwrap();
		assert_eq!(asset.kind(), AssetType::Image);
		assert_eq!(asset.name, "demo");
		assert_eq!(
			asset.source_path.as_deref(),
			Some(std::path::Path::new("/tmp/demo.png"))
		);
	}

	#[test]
	fn precompose_moves_layers_into_a_nested_comp() {
		let mut project = Project::default();
		let main = project.create_composition("Main", 640, 360, 30.0);
		let (a, b, c) = {
			let comp = project.composition_mut(&main).unwrap();
			let a = comp.add_instance_named(NodeId::new(0), "A").id();
			let b = comp.add_instance_named(NodeId::new(1), "B").id();
			let c = comp.add_instance_named(NodeId::new(2), "C").id();
			comp.set_parent(c, Some(b), 0.0);
			(a, b, c)
		};

		let (nested, layer) = project.precompose(main, &[b, c], "Pre-comp 1", 0.0).unwrap();
		let comp = project.composition(&main).unwrap();
		assert_eq!(comp.len(), 2);
		assert_eq!(comp.get(a).unwrap().track_index(), 0);
		let layer = comp.get(layer).unwrap();
		assert_eq!(layer.content().as_composition(), Some(nested));
		assert_eq!(layer.track_index(), 1);

		let inner = project.composition(&nested).unwrap();
		assert_eq!((inner.width(), inner.height(), inner.len()), (640, 360, 2));
		let tracks: Vec<usize> = inner.objects_in_draw_order().map(Instance::track_index).collect();
		assert_eq!(tracks, vec![1, 0]);
		// 一緒に移したレイヤー間の親子関係は残る
		let child = inner.all_objects().find(|instance| instance.name() == "C").unwrap();
		let parent = inner.all_objects().find(|instance| instance.name() == "B").unwrap();
		assert_eq!(child.parent, Some(parent.id()));

		assert!(!project.can_nest(nested, main), "main already plays the pre-comp");
		assert!(project.can_nest(main, nested));
	}
}
