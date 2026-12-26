//! Undo / redo history of project snapshots.

use std::time::{Duration, Instant};

use nade_core::{CompositionId, InstanceId};
use nade_domain::{Project, ProjectSnapshot};

/// Maximum number of undo steps kept.
const LIMIT: usize = 200;
/// Consecutive edits of one [`CoalesceKey`] closer together than this share an undo step.
pub const COALESCE_WINDOW: Duration = Duration::from_millis(600);

/// What kind of rapid, repeated edit a coalesced checkpoint records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoalesceKind {
	/// Typing / deleting characters (inline, the Properties content editor).
	Typing,
	/// `⌥` + arrow kerning / tracking nudges.
	Kerning,
	/// Typing a layer name.
	Rename,
}

/// Group of edits that merge into one undo step while they follow each other quickly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CoalesceKey {
	pub composition: CompositionId,
	pub instance: InstanceId,
	pub kind: CoalesceKind,
}

/// Linear undo history. The app calls [`History::checkpoint`] whenever an
/// edit gesture is complete; any difference since the previous checkpoint
/// becomes one undo step.
pub struct History {
	undo: Vec<ProjectSnapshot>,
	redo: Vec<ProjectSnapshot>,
	current: ProjectSnapshot,
	/// Group and time of the last coalesced step, while it may still absorb edits.
	coalescing: Option<(CoalesceKey, Instant)>,
}

impl History {
	#[cfg(test)]
	pub fn new(project: &Project) -> Self {
		Self::with_snapshot(project.snapshot())
	}

	/// History whose initial state is `current`.
	pub fn with_snapshot(current: ProjectSnapshot) -> Self {
		Self {
			undo: Vec::new(),
			redo: Vec::new(),
			current,
			coalescing: None,
		}
	}

	/// Record the project as a new step if it changed. Returns `true` when a
	/// step was recorded.
	pub fn checkpoint(&mut self, project: &Project) -> bool {
		let now = project.snapshot();
		if now == self.current {
			return false;
		}
		self.push_step(now);
		self.coalescing = None;
		true
	}

	/// [`Self::checkpoint`] for a rapid, repeated edit (typing, kerning nudges, renaming): when
	/// the previous step was the same `key` less than [`COALESCE_WINDOW`] before `now`, the change
	/// joins that step instead of adding one. Any other step, an undo / redo, a pause or
	/// [`Self::break_coalescing`] starts a fresh one. A burst that returns to the state before it
	/// (typing, then deleting it again) drops its step. Returns `true` when a new step was
	/// recorded.
	pub fn checkpoint_coalesced(&mut self, project: &Project, key: CoalesceKey, now: Instant) -> bool {
		let snapshot = project.snapshot();
		if snapshot == self.current {
			return false;
		}
		let joins = self.coalescing.is_some_and(|(last, at)| {
			last == key && now.saturating_duration_since(at) < COALESCE_WINDOW && !self.undo.is_empty()
		});
		self.coalescing = Some((key, now));
		if joins {
			// 直前のステップに含める: 取り消し先（undo の先頭）はそのまま、現在の状態だけ進める
			self.redo.clear();
			if self.undo.last() == Some(&snapshot) {
				// 打って消して元に戻った: 何もしない取り消しステップは残さない
				self.undo.pop();
				self.coalescing = None;
			}
			self.current = snapshot;
			return false;
		}
		self.push_step(snapshot);
		true
	}

	/// The next coalesced edit starts its own step (caret moved elsewhere, layer or selection
	/// changed, editing ended).
	pub fn break_coalescing(&mut self) {
		self.coalescing = None;
	}

	fn push_step(&mut self, now: ProjectSnapshot) {
		self.undo.push(std::mem::replace(&mut self.current, now));
		if self.undo.len() > LIMIT {
			self.undo.remove(0);
		}
		self.redo.clear();
	}

	/// Gives the current state and every undo and redo step the same
	/// change: one that is not an edit (frames that appeared on disk), so
	/// stepping back or forth neither undoes it nor records it as a step.
	pub fn apply_to_steps(&mut self, mut change: impl FnMut(&mut ProjectSnapshot)) {
		change(&mut self.current);
		self.undo.iter_mut().chain(self.redo.iter_mut()).for_each(change);
	}

	/// Takes the restored project as the current state: assets added after
	/// the step keep their settings through a restore, so the step alone
	/// would not match the project and the next checkpoint would record it
	/// again.
	fn settle(&mut self, project: &Project) {
		self.current = project.snapshot();
	}

	/// Step back. Returns `false` when there is nothing to undo.
	pub fn undo(&mut self, project: &mut Project) -> bool {
		self.checkpoint(project);
		self.coalescing = None;
		let Some(previous) = self.undo.pop() else {
			return false;
		};
		self.redo.push(std::mem::replace(&mut self.current, previous.clone()));
		project.restore(previous);
		self.settle(project);
		true
	}

	/// Step forward. Returns `false` when there is nothing to redo.
	pub fn redo(&mut self, project: &mut Project) -> bool {
		self.coalescing = None;
		if self.checkpoint(project) {
			// 新しい編集があればやり直し履歴は無効
			return false;
		}
		let Some(next) = self.redo.pop() else {
			return false;
		};
		self.undo.push(std::mem::replace(&mut self.current, next.clone()));
		project.restore(next);
		self.settle(project);
		true
	}

	/// Forget everything (e.g. after opening another project).
	pub fn reset(&mut self, project: &Project) {
		*self = Self::with_snapshot(project.snapshot());
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_core::NodeId;

	#[test]
	fn changes_applied_to_every_step_survive_undo_and_redo() {
		let mut project = Project::default();
		let sequence =
			nade_core::ImageSequence::from_numbers("/renders".into(), "f_".into(), ".png".into(), 3, [1, 4]).unwrap();
		let asset = project.import_sequence(sequence.clone(), None);
		let comp = project.create_composition("Main", 64, 36, 24.0);
		let layer = project
			.composition_mut(&comp)
			.unwrap()
			.add_instance_at(NodeId::new(0), "f", 0.0, 1.0);
		layer.set_content(nade_domain::InstanceContent::Media(
			nade_domain::MediaSource::image_sequence(
				asset,
				sequence.path(1),
				nade_core::MediaInfo::still(4, 4),
				sequence,
				24.0,
			),
		));
		let layer = layer.id();
		let mut history = History::new(&project);
		project.composition_mut(&comp).unwrap().add_instance(NodeId::new(1));
		assert!(history.checkpoint(&project));

		// レンダーし直して 2・3 が描き上がった（編集ではない）
		let found = nade_core::ImageSequence {
			missing: Vec::new(),
			..project.asset(asset).unwrap().sequence.clone().unwrap()
		};
		assert!(project.set_sequence_missing(asset, &found));
		history.apply_to_steps(|step| step.set_sequence_missing(asset, &found));
		assert!(!history.checkpoint(&project), "not an undo step");
		let missing = |project: &Project| {
			let content = project.composition(&comp).unwrap().get(layer).unwrap().content();
			content.as_media().unwrap().sequence.as_ref().unwrap().missing.clone()
		};
		assert!(history.undo(&mut project));
		assert!(missing(&project).is_empty());
		assert!(history.redo(&mut project));
		assert!(missing(&project).is_empty());
	}

	/// An asset imported after an edit survives undoing that edit, and the
	/// steps before it stay reachable.
	#[test]
	fn undo_walks_past_an_import() {
		let mut project = Project::default();
		let comp = project.create_composition("Main", 640, 360, 30.0);
		let mut history = History::new(&project);
		project.composition_mut(&comp).unwrap().add_instance(NodeId::new(0));
		assert!(history.checkpoint(&project));
		let plate = project.import_media("/footage/plate.png", None).unwrap();
		assert!(history.checkpoint(&project));
		project.composition_mut(&comp).unwrap().add_instance(NodeId::new(1));
		assert!(history.checkpoint(&project));

		assert!(history.undo(&mut project));
		assert_eq!(project.composition(&comp).unwrap().len(), 1);
		assert!(history.undo(&mut project), "the import's step");
		assert!(history.undo(&mut project), "the edit before the import");
		assert!(project.composition(&comp).unwrap().is_empty());
		assert!(project.asset(plate).is_some(), "the asset stays");
		assert!(!history.undo(&mut project));
		assert!(history.redo(&mut project));
		assert!(history.redo(&mut project));
		assert!(history.redo(&mut project));
		assert_eq!(project.composition(&comp).unwrap().len(), 2);
	}

	#[test]
	fn undo_and_redo_walk_the_steps() {
		let mut project = Project::default();
		let comp = project.create_composition("Main", 640, 360, 30.0);
		let mut history = History::new(&project);

		project.composition_mut(&comp).unwrap().add_instance(NodeId::new(0));
		assert!(history.checkpoint(&project));
		assert!(!history.checkpoint(&project), "no change, no step");
		project.composition_mut(&comp).unwrap().add_instance(NodeId::new(1));

		assert!(history.undo(&mut project), "uncommitted edits are undone first");
		assert_eq!(project.composition(&comp).unwrap().len(), 1);
		assert!(history.undo(&mut project));
		assert!(project.composition(&comp).unwrap().is_empty());
		assert!(!history.undo(&mut project));

		assert!(history.redo(&mut project));
		assert!(history.redo(&mut project));
		assert_eq!(project.composition(&comp).unwrap().len(), 2);
		assert!(!history.redo(&mut project));
	}

	fn typing_key(project: &mut Project) -> (CompositionId, CoalesceKey) {
		let comp = project.create_composition("Main", 640, 360, 30.0);
		let key = CoalesceKey {
			composition: comp,
			instance: InstanceId::new(0),
			kind: CoalesceKind::Typing,
		};
		(comp, key)
	}

	fn set_duration(project: &mut Project, comp: CompositionId, duration: f32) {
		project.composition_mut(&comp).unwrap().set_duration(duration);
	}

	#[test]
	fn rapid_typing_coalesces_into_one_step() {
		let mut project = Project::default();
		let (comp, key) = typing_key(&mut project);
		let mut history = History::new(&project);
		let start = Instant::now();
		let original = project.composition(&comp).unwrap().duration();

		for (index, duration) in [11.0, 12.0, 13.0, 14.0].into_iter().enumerate() {
			set_duration(&mut project, comp, duration);
			let now = start + Duration::from_millis(200 * index as u64);
			let recorded = history.checkpoint_coalesced(&project, key, now);
			assert_eq!(recorded, index == 0, "only the first keystroke records a step");
		}
		// Unchanged checkpoints in between (caret blinks, ticks) keep the group open.
		assert!(!history.checkpoint(&project));

		assert!(history.undo(&mut project));
		assert_eq!(project.composition(&comp).unwrap().duration(), original);
		assert!(!history.undo(&mut project), "one undo step for the whole burst");
		assert!(history.redo(&mut project));
		assert_eq!(project.composition(&comp).unwrap().duration(), 14.0);
	}

	#[test]
	fn pauses_other_edits_and_groups_break_coalescing() {
		let mut project = Project::default();
		let (comp, key) = typing_key(&mut project);
		let mut history = History::new(&project);
		let start = Instant::now();
		let original = project.composition(&comp).unwrap().duration();

		set_duration(&mut project, comp, 11.0);
		assert!(history.checkpoint_coalesced(&project, key, start));
		// A pause.
		set_duration(&mut project, comp, 12.0);
		assert!(history.checkpoint_coalesced(&project, key, start + COALESCE_WINDOW * 2));
		// Another group (kerning on the same layer).
		let kerning = CoalesceKey {
			kind: CoalesceKind::Kerning,
			..key
		};
		set_duration(&mut project, comp, 13.0);
		assert!(history.checkpoint_coalesced(&project, kerning, start + COALESCE_WINDOW * 2));
		// A plain edit (newline, paste, anything else) is its own step and ends the group.
		set_duration(&mut project, comp, 14.0);
		assert!(history.checkpoint(&project));
		set_duration(&mut project, comp, 15.0);
		assert!(history.checkpoint_coalesced(&project, kerning, start + COALESCE_WINDOW * 2));
		// An explicit break (selection change).
		history.break_coalescing();
		set_duration(&mut project, comp, 16.0);
		assert!(history.checkpoint_coalesced(&project, kerning, start + COALESCE_WINDOW * 2));
		// Undo ends the group as well.
		assert!(history.undo(&mut project));
		set_duration(&mut project, comp, 17.0);
		assert!(history.checkpoint_coalesced(&project, kerning, start + COALESCE_WINDOW * 2));

		let mut steps = 0;
		while history.undo(&mut project) {
			steps += 1;
		}
		assert_eq!(steps, 6);
		assert_eq!(project.composition(&comp).unwrap().duration(), original);
	}

	/// Typing and deleting back to the state before the burst leaves no empty undo step.
	#[test]
	fn a_burst_back_to_its_start_leaves_no_step() {
		let mut project = Project::default();
		let comp = project.create_composition("Main", 640, 360, 30.0);
		set_duration(&mut project, comp, 10.0);
		let key = CoalesceKey {
			composition: comp,
			instance: InstanceId::new(0),
			kind: CoalesceKind::Typing,
		};
		// One earlier, unrelated step stays.
		let mut history = History::new(&project);
		set_duration(&mut project, comp, 20.0);
		assert!(history.checkpoint(&project));
		let start = Instant::now();

		for (index, duration) in [21.0, 22.0, 21.0, 20.0].into_iter().enumerate() {
			set_duration(&mut project, comp, duration);
			let now = start + Duration::from_millis(100 * index as u64);
			assert_eq!(history.checkpoint_coalesced(&project, key, now), index == 0);
		}
		assert_eq!(history.undo.len(), 1, "the no-op burst left no step");
		assert!(history.redo.is_empty());

		// Typing again starts a fresh step, even inside the window.
		set_duration(&mut project, comp, 23.0);
		assert!(history.checkpoint_coalesced(&project, key, start + Duration::from_millis(450)));
		assert!(history.undo(&mut project));
		assert_eq!(project.composition(&comp).unwrap().duration(), 20.0);
		assert!(history.undo(&mut project));
		assert_eq!(project.composition(&comp).unwrap().duration(), 10.0);
		assert!(!history.undo(&mut project));
	}

	#[test]
	fn new_edits_clear_redo() {
		let mut project = Project::default();
		let comp = project.create_composition("Main", 640, 360, 30.0);
		let mut history = History::new(&project);
		project.composition_mut(&comp).unwrap().add_instance(NodeId::new(0));
		history.checkpoint(&project);
		history.undo(&mut project);

		project.composition_mut(&comp).unwrap().set_duration(3.0);
		assert!(!history.redo(&mut project));
		assert_eq!(project.composition(&comp).unwrap().duration(), 3.0);
	}
}
