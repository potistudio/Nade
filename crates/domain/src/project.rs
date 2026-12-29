use nade_core::{AssetId, BitDepth, CompositionId, ImageSequence, NodeId, SampleRate};
use std::collections::HashMap;
use std::path::Path;

use crate::{
	asset::{Asset, AssetType, Footage},
	composition::Composition,
	instance::{Instance, InstanceContent},
	node::Node,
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
	pub fn create_asset_in(&mut self, parent: Option<AssetId>, name: impl Into<String>, kind: AssetType) -> AssetId {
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

	/// Imports an image sequence into the project tree.
	///
	/// The asset is named after the text before the frame number (without
	/// trailing separators), or after its folder when that text is empty.
	pub fn import_sequence(&mut self, sequence: ImageSequence, parent: Option<AssetId>) -> AssetId {
		let name = sequence.base_name();
		let id = self.create_asset_in(parent, name, AssetType::ImageSequence);
		if let Some(asset) = self.asset_mut(id) {
			asset.source_path = Some(sequence.path(sequence.shown_number(0)));
			asset.sequence = Some(sequence);
		}
		id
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

	/// Takes `asset`'s image sequence as its folder holds it now, `found`:
	/// the frames absent there and those rendered past either end (see
	/// [`ImageSequence::grows_into`]), into the asset and every layer playing
	/// it. Nothing changes when the asset reads other footage by now.
	/// Returns whether anything changed. This is what the disk holds, not an
	/// edit: the app gives the undo history the same change (see
	/// [`ProjectSnapshot::set_sequence_on_disk`]).
	pub fn set_sequence_on_disk(&mut self, asset: AssetId, found: &ImageSequence) -> bool {
		let mut changed = false;
		if let Some(target) = self.asset_mut(asset)
			&& let Some(sequence) = &mut target.sequence
			&& sequence != found
			&& sequence.grows_into(found)
		{
			*sequence = found.clone();
			target.source_path = Some(found.path(found.shown_number(0)));
			changed = true;
		}
		for composition in self.compositions.values_mut() {
			changed |= composition.set_sequence_on_disk(asset, found);
		}
		changed
	}

	/// The footage of `asset` was read again from disk (rendered over) and
	/// probed as `footage`: the asset and its layers take its facts (size,
	/// length, passes), where they still read it from the same place.
	/// Returns whether anything changed. Like
	/// [`Self::set_sequence_on_disk`], this is the disk, not an edit (see
	/// [`ProjectSnapshot::reread_footage`]).
	pub fn reread_footage(&mut self, asset: AssetId, footage: &Footage) -> bool {
		let mut changed = false;
		for composition in self.compositions.values_mut() {
			changed |= composition.reread_footage(asset, footage);
		}
		if let Some(target) = self.asset_mut(asset)
			&& let Some(current) = target.footage()
			&& current.same_place(footage)
			&& (current.info != footage.info || current.exr_passes != footage.exr_passes)
		{
			target.media_info = Some(footage.info);
			target.exr_passes = footage.exr_passes.clone();
			changed = true;
		}
		changed
	}

	//==== History =============================================================
	/// Copy of every composition and of what undo covers of each asset.
	pub fn snapshot(&self) -> ProjectSnapshot {
		ProjectSnapshot {
			compositions: self.compositions.clone(),
			assets: self
				.assets
				.iter()
				.map(|asset| {
					(
						asset.id(),
						AssetState {
							name: asset.name.clone(),
							color: asset.color,
							frame_rate: asset.frame_rate,
							footage: asset.footage(),
						},
					)
				})
				.collect(),
		}
	}

	/// Restore the compositions and asset states captured by
	/// [`Project::snapshot`]. Assets added since keep their own settings.
	pub fn restore(&mut self, snapshot: ProjectSnapshot) {
		self.compositions = snapshot.compositions;
		for (id, state) in snapshot.assets {
			let Some(asset) = self.asset_mut(id) else {
				continue;
			};
			asset.name = state.name;
			asset.color = state.color;
			asset.frame_rate = state.frame_rate;
			if let Some(footage) = state.footage {
				asset.source_path = Some(footage.path);
				asset.media_info = Some(footage.info);
				asset.sequence = footage.sequence;
				asset.exr_passes = footage.exr_passes;
			}
		}
	}

	/// Has `asset`'s image sequence play at `fps` frames per second (`None`:
	/// at the rate of the composition each layer is in), and every layer
	/// made from it follow (see [`Composition::set_sequence_rate`]).
	pub fn set_frame_rate(&mut self, asset: AssetId, fps: Option<f32>) {
		let Some(target) = self.asset_mut(asset) else {
			return;
		};
		target.frame_rate = fps;
		for composition in self.compositions.values_mut() {
			let fps = fps.unwrap_or(composition.fps());
			composition.set_sequence_rate(asset, fps);
		}
	}

	/// Points `asset` at other footage (After Effects' Replace Footage):
	/// the asset and every layer made from it read `footage` from now on.
	/// The layers keep their timing (see [`Composition::replace_footage`]).
	pub fn replace_footage(&mut self, asset: AssetId, footage: Footage) {
		if self.asset(asset).is_none() {
			return;
		}
		for composition in self.compositions.values_mut() {
			composition.replace_footage(asset, &footage);
		}
		if let Some(target) = self.asset_mut(asset) {
			target.set_footage(footage);
		}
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
		Ok(Self {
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
		})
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
/// 6: solids may match their composition size (`matches_composition`); older files read with
///    fixed-size solids, and older versions refuse these files instead of drawing such solids
///    at a stale fixed size.
/// 7: image sequence assets and layers (`ImageSequence`, `sequence`); older versions refuse
///    these files instead of failing on the unknown asset and layer kinds.
/// 8: assets list the passes of a multi-layer OpenEXR render (`exr_passes`) and layers may show
///    one of them (`exr_layer`); older versions refuse these files instead of showing the
///    default pass on every such layer.
/// 9: compositions store a view transform, look and exposure (`color_view`); older files read
///    with Standard, and older versions refuse these files instead of showing them untoned.
/// 10: assets may say how their footage is read (`color`: input color space and view); older
///    files read every asset as Auto, and older versions refuse these files instead of showing
///    such footage in the wrong colors.
/// 11: assets may set the rate their image sequence plays at (`frame_rate`) and how their
///    alpha is read (`color.alpha`); older files play sequences at the composition rate and
///    read alpha as Auto, and older versions refuse these files instead of retiming such
///    layers or showing their edges wrong.
/// 12: text layers may set how color glyphs are drawn (`color_glyphs`) and animate their palette;
///    older versions refuse these files instead of silently dropping the palette.
const PROJECT_FORMAT: u32 = 12;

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

/// Editable state of a project at one point in time: its compositions and,
/// for each asset, its name, how its footage is read and which footage it
/// reads.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectSnapshot {
	compositions: HashMap<CompositionId, Composition>,
	assets: Vec<(AssetId, AssetState)>,
}

/// What undo covers of an asset.
#[derive(Debug, Clone, PartialEq)]
struct AssetState {
	name: String,
	color: nade_core::color::InputColor,
	frame_rate: Option<f32>,
	footage: Option<Footage>,
}

impl ProjectSnapshot {
	/// [`Project::set_sequence_on_disk`] for this step, so that undoing to
	/// it does not bring back frames that left the disk, nor lose frames
	/// rendered since. A step whose asset read other footage then keeps its
	/// own.
	pub fn set_sequence_on_disk(&mut self, asset: AssetId, found: &ImageSequence) {
		for composition in self.compositions.values_mut() {
			composition.set_sequence_on_disk(asset, found);
		}
		if let Some(footage) = self
			.assets
			.iter_mut()
			.find(|(id, _)| *id == asset)
			.and_then(|(_, state)| state.footage.as_mut())
			&& footage
				.sequence
				.as_ref()
				.is_some_and(|sequence| sequence.grows_into(found))
		{
			footage.path = found.path(found.shown_number(0));
			footage.sequence = Some(found.clone());
		}
	}

	/// [`Project::reread_footage`] for this step, so that undoing to it does
	/// not bring back facts the footage no longer has.
	pub fn reread_footage(&mut self, asset: AssetId, footage: &Footage) {
		for composition in self.compositions.values_mut() {
			composition.reread_footage(asset, footage);
		}
		if let Some(current) = self
			.assets
			.iter_mut()
			.find(|(id, _)| *id == asset)
			.and_then(|(_, state)| state.footage.as_mut())
			.filter(|current| current.same_place(footage))
		{
			current.info = footage.info;
			current.exr_passes = footage.exr_passes.clone();
		}
	}
}

impl Default for Project {
	fn default() -> Self {
		Self::new("Untitled Project", BitDepth::I8, SampleRate::Hz48000)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::instance::{MediaKind, MediaSource};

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
	fn import_sequence_names_the_asset_after_the_frames() {
		let mut project = Project::default();
		let sequence = |prefix: &str| {
			ImageSequence::from_numbers("/renders/beauty".into(), prefix.into(), ".exr".into(), 4, [1, 2, 4]).unwrap()
		};
		let id = project.import_sequence(sequence("shot_v002_"), None);
		let asset = project.asset(id).unwrap();
		assert_eq!(asset.kind(), AssetType::ImageSequence);
		assert_eq!(asset.name, "shot_v002");
		assert_eq!(
			asset.source_path.as_deref(),
			Some(std::path::Path::new("/renders/beauty/shot_v002_0001.exr"))
		);
		assert_eq!(asset.sequence.as_ref().unwrap().missing, vec![[3, 3]]);

		let unnamed = project.import_sequence(sequence(""), None);
		assert_eq!(project.asset(unnamed).unwrap().name, "beauty");
	}

	#[test]
	fn image_sequences_round_trip() {
		let mut project = Project::default();
		let sequence =
			ImageSequence::from_numbers("/renders".into(), "shot_".into(), ".png".into(), 4, [1, 2, 3, 7]).unwrap();
		let asset = project.import_sequence(sequence.clone(), None);
		project.asset_mut(asset).unwrap().media_info = Some(nade_core::MediaInfo::still(8, 4));
		let comp = project.create_composition("Main", 64, 36, 24.0);
		let mut source = MediaSource::image_sequence(
			asset,
			sequence.path(1),
			nade_core::MediaInfo::still(8, 4),
			sequence.clone(),
			24.0,
		);
		source.exr_layer = Some("Sky.Combined".into());
		project.asset_mut(asset).unwrap().exr_passes = vec!["Beauty.Combined".into(), "Sky.Combined".into()];
		assert_eq!(source.info.duration, Some(7.0 / 24.0));
		let layer = project
			.composition_mut(&comp)
			.unwrap()
			.add_instance_at(NodeId::new(0), "shot", 0.0, 7.0 / 24.0);
		layer.set_content(InstanceContent::Media(source.clone()));
		let layer = layer.id();

		let dir = std::env::temp_dir().join(format!("nade-sequence-project-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("sequence.nade");
		project.save_as(&path).unwrap();
		let reopened = Project::open(&path).unwrap();
		assert_eq!(reopened.asset(asset).unwrap().sequence.as_ref(), Some(&sequence));
		assert_eq!(
			reopened.asset(asset).unwrap().exr_passes,
			["Beauty.Combined", "Sky.Combined"]
		);
		let content = reopened.composition(&comp).unwrap().get(layer).unwrap().content();
		assert_eq!(content.as_media(), Some(&source));
		assert!(content.is_timed_media());
	}

	#[test]
	fn sequence_frames_found_on_disk_reach_every_layer() {
		let mut project = Project::default();
		let sequence =
			ImageSequence::from_numbers("/renders".into(), "shot_".into(), ".png".into(), 4, [1, 2, 7]).unwrap();
		let asset = project.import_sequence(sequence.clone(), None);
		let comp = project.create_composition("Main", 64, 36, 24.0);
		let source = MediaSource::image_sequence(
			asset,
			sequence.path(1),
			nade_core::MediaInfo::still(8, 4),
			sequence.clone(),
			24.0,
		);
		let layer = project
			.composition_mut(&comp)
			.unwrap()
			.add_instance_at(NodeId::new(0), "shot", 0.0, 1.0);
		layer.set_content(InstanceContent::Media(source));
		let layer = layer.id();
		let mut before = project.snapshot();

		let found = ImageSequence {
			missing: vec![[5, 6]],
			..sequence.clone()
		};
		assert!(project.set_sequence_on_disk(asset, &found));
		assert!(!project.set_sequence_on_disk(asset, &found), "nothing new");
		// 別の連番を見た結果は当てない（差し替えの前後で同じアセット）
		let other = ImageSequence {
			directory: "/renders/v002".into(),
			missing: vec![[2, 3]],
			..sequence
		};
		assert!(!project.set_sequence_on_disk(asset, &other));
		let missing = |project: &Project| {
			let content = project.composition(&comp).unwrap().get(layer).unwrap().content();
			content.as_media().unwrap().sequence.as_ref().unwrap().missing.clone()
		};
		assert_eq!(missing(&project), vec![[5, 6]]);
		assert_eq!(
			project.asset(asset).unwrap().sequence.as_ref().unwrap().missing,
			vec![[5, 6]]
		);

		// 取り消し先にも同じ変更を入れておけば、戻しても欠けは戻らない
		before.set_sequence_on_disk(asset, &found);
		before.set_sequence_on_disk(asset, &other);
		project.restore(before);
		assert_eq!(missing(&project), vec![[5, 6]]);
	}

	/// Frames rendered past either end widen the sequence; layers keep
	/// their length and show the same frames where they are.
	#[test]
	fn frames_rendered_past_the_ends_widen_the_sequence() {
		let mut project = Project::default();
		let sequence =
			ImageSequence::from_numbers("/renders".into(), "shot_".into(), ".png".into(), 4, 1..=10).unwrap();
		let asset = project.import_sequence(sequence.clone(), None);
		let comp = project.create_composition("Main", 64, 36, 24.0);
		let source = MediaSource::image_sequence(
			asset,
			sequence.path(1),
			nade_core::MediaInfo::still(8, 4),
			sequence.clone(),
			24.0,
		);
		let layer = project
			.composition_mut(&comp)
			.unwrap()
			.add_instance_at(NodeId::new(0), "shot", 2.0, 10.0 / 24.0);
		layer.set_content(InstanceContent::Media(source));
		let layer = layer.id();
		let mut before = project.snapshot();

		let found = ImageSequence {
			first: 0,
			last: 20,
			missing: vec![[12, 13]],
			..sequence.clone()
		};
		assert!(project.set_sequence_on_disk(asset, &found));
		assert!(!project.set_sequence_on_disk(asset, &found), "nothing new");
		// 狭い範囲を見た結果では縮まない
		let narrower = ImageSequence {
			first: 2,
			..found.clone()
		};
		assert!(!project.set_sequence_on_disk(asset, &narrower));

		let asset_ref = project.asset(asset).unwrap();
		assert_eq!(asset_ref.sequence.as_ref(), Some(&found));
		assert_eq!(asset_ref.source_path.as_deref(), Some(found.path(0).as_path()));
		let check = |project: &Project| {
			let instance = project.composition(&comp).unwrap().get(layer).unwrap();
			let media = instance.content().as_media().unwrap();
			assert_eq!(media.sequence.as_ref(), Some(&found));
			assert_eq!(media.info.duration, Some(21.0 / 24.0));
			// 前に 1 フレーム増えたぶん、イン点が 1 フレーム進んで同じフレームを映す
			assert!((instance.source_offset - 1.0 / 24.0).abs() < 1e-6);
			assert!((instance.duration() - 10.0 / 24.0).abs() < 1e-6, "keeps its length");
			assert_eq!(instance.start_time(), 2.0);
		};
		check(&project);

		before.set_sequence_on_disk(asset, &found);
		project.restore(before);
		check(&project);
		assert_eq!(project.asset(asset).unwrap().sequence.as_ref(), Some(&found));
	}

	/// Shorter footage cuts the layers playing it, and a video file without
	/// a picture plays as sound.
	#[test]
	fn replaced_footage_fits_its_layers() {
		let mut project = Project::default();
		let asset = project.import_media("/footage/clip.mp4", None).unwrap();
		let comp = project.create_composition("Main", 64, 36, 24.0);
		let info = |duration: f32, has_video: bool| nade_core::MediaInfo {
			width: if has_video { 64 } else { 0 },
			height: if has_video { 36 } else { 0 },
			duration: Some(duration),
			fps: has_video.then_some(24.0),
			has_video,
			has_audio: true,
			..Default::default()
		};
		let layer = project
			.composition_mut(&comp)
			.unwrap()
			.add_instance_at(NodeId::new(0), "clip", 0.0, 10.0);
		layer.set_content(InstanceContent::Media(MediaSource {
			asset,
			kind: MediaKind::Video,
			path: "/footage/clip.mp4".into(),
			info: info(10.0, true),
			sequence: None,
			exr_layer: None,
		}));
		layer.source_offset = 3.0;
		let layer = layer.id();
		project.replace_footage(
			asset,
			Footage {
				path: "/footage/voice.mp4".into(),
				info: info(2.0, false),
				sequence: None,
				exr_passes: Vec::new(),
			},
		);
		let instance = project.composition(&comp).unwrap().get(layer).unwrap();
		assert!(
			instance.source_offset + instance.duration() <= 2.0 + 1e-4,
			"within the new footage"
		);
		assert!(instance.duration() > 0.0);
		assert_eq!(instance.content().as_media().unwrap().kind, MediaKind::Audio);
	}

	#[test]
	fn footage_rendered_over_brings_its_new_facts() {
		let mut project = Project::default();
		let asset = project.import_media("/footage/clip.mp4", None).unwrap();
		let comp = project.create_composition("Main", 64, 36, 24.0);
		let info = |width: u32, duration: f32| nade_core::MediaInfo {
			width,
			height: 36,
			duration: Some(duration),
			fps: Some(24.0),
			has_video: true,
			has_audio: false,
			..Default::default()
		};
		project.asset_mut(asset).unwrap().media_info = Some(info(64, 10.0));
		let media = |path: &str| MediaSource {
			asset,
			kind: MediaKind::Video,
			path: path.into(),
			info: info(64, 10.0),
			sequence: None,
			exr_layer: None,
		};
		let composition = project.composition_mut(&comp).unwrap();
		let layer = composition.add_instance_at(NodeId::new(0), "clip", 0.0, 10.0);
		layer.set_content(InstanceContent::Media(media("/footage/clip.mp4")));
		let layer = layer.id();
		// Replace Footage より前の素材を流すレイヤー（取り消しで戻ったもの）
		let older = composition.add_instance_at(NodeId::new(1), "old", 0.0, 10.0);
		older.set_content(InstanceContent::Media(media("/footage/old.mp4")));
		let older = older.id();
		let mut step = project.snapshot();

		let rendered = Footage {
			path: "/footage/clip.mp4".into(),
			info: info(128, 4.0),
			sequence: None,
			exr_passes: Vec::new(),
		};
		assert!(project.reread_footage(asset, &rendered));
		assert!(!project.reread_footage(asset, &rendered), "already known");
		assert_eq!(project.asset(asset).unwrap().media_info.unwrap().width, 128);
		let comp_ref = project.composition(&comp).unwrap();
		let instance = comp_ref.get(layer).unwrap();
		assert_eq!(instance.content().as_media().unwrap().info.width, 128);
		assert!(instance.duration() <= 4.0 + 1e-4, "cut to the shorter render");
		let other = comp_ref.get(older).unwrap();
		assert_eq!(
			other.content().as_media().unwrap().info.width,
			64,
			"other footage stays"
		);

		// 取り消しの先にも同じ事実が当たる
		step.reread_footage(asset, &rendered);
		project.restore(step);
		assert_eq!(project.asset(asset).unwrap().media_info.unwrap().width, 128);
		let instance = project.composition(&comp).unwrap().get(layer).unwrap();
		assert_eq!(instance.content().as_media().unwrap().info.width, 128);
	}

	#[test]
	fn replaced_footage_reaches_every_layer_and_undoes() {
		let mut project = Project::default();
		let old = ImageSequence::from_numbers("/renders/v001".into(), "shot_v001_".into(), ".exr".into(), 4, [1, 10])
			.unwrap();
		let asset = project.import_sequence(old.clone(), None);
		project.asset_mut(asset).unwrap().exr_passes = vec!["Beauty.Combined".into(), "Beauty.Depth".into()];
		let comp = project.create_composition("Main", 64, 36, 24.0);
		let mut source =
			MediaSource::image_sequence(asset, old.path(1), nade_core::MediaInfo::still(8, 4), old.clone(), 24.0);
		source.exr_layer = Some("Beauty.Depth".into());
		let layer = project
			.composition_mut(&comp)
			.unwrap()
			.add_instance_at(NodeId::new(0), "shot", 2.0, 1.0);
		layer.set_content(InstanceContent::Media(source));
		let layer = layer.id();
		let before = project.snapshot();

		let new = ImageSequence::from_numbers("/renders/v002".into(), "shot_v002_".into(), ".exr".into(), 4, [1, 20])
			.unwrap();
		project.replace_footage(
			asset,
			Footage {
				path: new.path(1),
				info: nade_core::MediaInfo::still(16, 8),
				sequence: Some(new.clone()),
				exr_passes: vec!["Beauty.Combined".into()],
			},
		);
		let instance = project.composition(&comp).unwrap().get(layer).unwrap();
		let source = instance.content().as_media().unwrap();
		assert_eq!(source.path, new.path(1));
		assert_eq!(source.sequence.as_ref(), Some(&new));
		assert_eq!([source.info.width, source.info.height], [16, 8]);
		assert_eq!(source.info.fps, Some(24.0), "keeps the rate it plays at");
		assert_eq!(source.info.duration, Some(20.0 / 24.0));
		assert_eq!(source.exr_layer, None, "the new render has no Depth pass");
		assert_eq!(instance.start_time(), 2.0, "keeps its timing");
		assert_eq!(project.asset(asset).unwrap().name, "shot_v002", "follows the footage");

		project.restore(before);
		let asset = project.asset(asset).unwrap();
		assert_eq!(asset.name, "shot_v001");
		assert_eq!(asset.sequence.as_ref(), Some(&old));
		let source = project.composition(&comp).unwrap().get(layer).unwrap().content();
		assert_eq!(source.as_media().unwrap().exr_layer.as_deref(), Some("Beauty.Depth"));
	}

	#[test]
	fn renamed_assets_keep_their_name_on_replace() {
		let mut project = Project::default();
		let asset = project.import_media("/plates/a.png", None).unwrap();
		project.asset_mut(asset).unwrap().name = "Sky".into();
		project.replace_footage(
			asset,
			Footage {
				path: "/plates/b.png".into(),
				info: nade_core::MediaInfo::still(4, 4),
				sequence: None,
				exr_passes: Vec::new(),
			},
		);
		assert_eq!(project.asset(asset).unwrap().name, "Sky");
		assert_eq!(
			project.asset(asset).unwrap().source_path.as_deref(),
			Some(Path::new("/plates/b.png"))
		);
	}

	#[test]
	fn sequences_play_at_their_asset_rate() {
		let mut project = Project::default();
		// 48 フレーム: 48 fps のコンポでは 1 秒
		let sequence = ImageSequence::from_numbers("/renders".into(), "f_".into(), ".png".into(), 4, [1, 48]).unwrap();
		let asset = project.import_sequence(sequence.clone(), None);
		let comp = project.create_composition("Main", 64, 36, 48.0);
		let mut add = |start: f32, offset: f32, duration: f32| {
			let source = MediaSource::image_sequence(
				asset,
				sequence.path(1),
				nade_core::MediaInfo::still(8, 4),
				sequence.clone(),
				48.0,
			);
			let layer = project
				.composition_mut(&comp)
				.unwrap()
				.add_instance_at(NodeId::new(0), "f", start, duration);
			layer.set_content(InstanceContent::Media(source));
			layer.source_offset = offset;
			layer.id()
		};
		let whole = add(1.0, 0.0, 1.0);
		// 12 フレーム目から 24 フレーム分
		let trimmed = add(0.0, 0.25, 0.5);
		let before = project.snapshot();

		project.set_frame_rate(asset, Some(24.0));
		let layer = |project: &Project, id| project.composition(&comp).unwrap().get(id).unwrap().clone();
		let whole_layer = layer(&project, whole);
		assert_eq!(whole_layer.start_time(), 1.0, "keeps where it starts");
		assert!(
			(whole_layer.duration() - 2.0).abs() < 1e-5,
			"still plays to the last frame"
		);
		let source = whole_layer.content().as_media().unwrap();
		assert_eq!(source.info.fps, Some(24.0));
		assert_eq!(source.info.duration, Some(2.0));
		let trimmed_layer = layer(&project, trimmed);
		assert!(
			(trimmed_layer.source_offset - 0.5).abs() < 1e-5,
			"starts on frame 12 still"
		);
		assert!(
			(trimmed_layer.duration() - 1.0).abs() < 1e-5,
			"shows the same 24 frames"
		);

		// コンポのレートへ戻す
		project.set_frame_rate(asset, None);
		assert!((layer(&project, whole).duration() - 1.0).abs() < 1e-5);
		assert_eq!(project.asset(asset).unwrap().frame_rate, None);

		project.set_frame_rate(asset, Some(12.0));
		project.restore(before);
		assert_eq!(project.asset(asset).unwrap().frame_rate, None);
		assert!((layer(&project, whole).duration() - 1.0).abs() < 1e-5);
	}

	/// A sequence slowed down into the next layer on its track moves to a
	/// free track instead of overlapping it.
	#[test]
	fn slowed_sequences_do_not_overlap_the_next_layer() {
		let mut project = Project::default();
		let sequence = ImageSequence::from_numbers("/renders".into(), "f_".into(), ".png".into(), 4, [1, 48]).unwrap();
		let asset = project.import_sequence(sequence.clone(), None);
		let comp = project.create_composition("Main", 64, 36, 48.0);
		let source = MediaSource::image_sequence(
			asset,
			sequence.path(1),
			nade_core::MediaInfo::still(8, 4),
			sequence,
			48.0,
		);
		let composition = project.composition_mut(&comp).unwrap();
		let mut first = Instance::new(InstanceId::new(0), NodeId::new(0), "f", 0.0, 1.0);
		first.set_content(InstanceContent::Media(source));
		let first = composition.insert_instance(first, Some(0));
		let next = composition.insert_instance(
			Instance::new(InstanceId::new(0), NodeId::new(1), "next", 1.0, 1.0),
			Some(0),
		);
		assert_eq!(composition.get(next).unwrap().track_index(), 0);

		project.set_frame_rate(asset, Some(24.0));
		let composition = project.composition(&comp).unwrap();
		let (first, next) = (composition.get(first).unwrap(), composition.get(next).unwrap());
		assert!((first.duration() - 2.0).abs() < 1e-5);
		assert_eq!(next.track_index(), 0, "the other layer stays");
		assert_ne!(first.track_index(), 0, "the longer one moves");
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
