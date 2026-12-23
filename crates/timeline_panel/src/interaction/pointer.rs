//! Mouse press / drag / release: playhead, clips, resizing, track reordering and range selection.

use crate::interaction::{DragState, TimelineInteraction, TimelineLayout};
use iced::{Point, Rectangle};
use nade_constants::timeline::*;
use nade_core::TimelineModel;

impl TimelineInteraction {
	/// Is a clip being dragged?
	#[inline]
	pub fn is_dragging_clip(&self) -> bool {
		matches!(
			self.drag_state,
			DragState::Clip { .. }
				| DragState::ClipDuplicating { .. }
				| DragState::ClipResizeLeft { .. }
				| DragState::ClipResizeRight { .. }
		)
	}

	/// Is a clip being duplicated (shift+drag)?
	#[inline]
	pub fn is_duplicating_clip(&self) -> bool {
		matches!(self.drag_state, DragState::ClipDuplicating { .. })
	}

	/// マウスプレス時の処理
	///
	/// プレイヘッドドラッグ開始時は開始時間を返す
	/// Returns (handled, playhead_time, visibility_changed)
	pub(crate) fn handle_mouse_press(
		&mut self,
		model: &mut TimelineModel,
		pos: Point,
		bounds: Rectangle,
	) -> (bool, Option<f32>, bool) {
		let layout = TimelineLayout::from_bounds_absolute(bounds);

		// Check if clicking on the range slider strip
		if layout.range_slider.contains(pos) {
			let total_duration = self.total_timeline_duration(model);
			let padding = 3.0_f32;
			let edge_hit = 8.0_f32;
			let track_left = layout.range_slider.x + padding;
			let track_width = (layout.range_slider.width - padding * 2.0).max(1.0);

			let visible_start = self.visible_start_time();
			let visible_end = self.visible_end_time();

			let handle_l = track_left + (visible_start / total_duration).clamp(0.0, 1.0) * track_width;
			let handle_r =
				(track_left + (visible_end / total_duration).clamp(0.0, 1.0) * track_width).max(handle_l + 4.0);

			self.drag_state = if pos.x < handle_l + edge_hit {
				DragState::RangeSliderLeft {
					start_x: pos.x,
					init_visible_start: visible_start,
					fixed_visible_end: visible_end,
					total_duration,
					slider_width: track_width,
				}
			} else if pos.x > handle_r - edge_hit {
				DragState::RangeSliderRight {
					start_x: pos.x,
					fixed_visible_start: visible_start,
					init_visible_end: visible_end,
					total_duration,
					slider_width: track_width,
				}
			} else {
				DragState::RangeSliderMiddle {
					start_x: pos.x,
					init_visible_start: visible_start,
					total_duration,
					slider_width: track_width,
				}
			};
			return (true, None, false);
		}

		// Check if clicking on track label area for reordering / visibility / solo
		if layout.track_labels.contains(pos) {
			let track_labels_top = layout.track_labels.y;
			let track_index = ((pos.y - track_labels_top - self.scroll_offset.y) / TRACK_HEIGHT).floor() as usize;

			if track_index < model.tracks.len() {
				let track_left = bounds.x;
				let track_y = track_labels_top + (track_index as f32 * TRACK_HEIGHT) + self.scroll_offset.y;
				let handle_right = track_left + TRACK_HANDLE_WIDTH;

				// Check if click is in the reorder handle area (left side)
				if pos.x >= track_left && pos.x <= handle_right {
					tracing::info!("Track reorder started: track_index={}", track_index);
					self.selected_track_index = Some(track_index);
					self.drag_state = DragState::ReorderTrack {
						from_index: track_index,
						current_index: track_index,
					};
					return (true, None, false);
				}

				let visible_btn = track_visible_btn_rect(track_left, track_y);
				if visible_btn.contains(pos) {
					self.selected_track_index.replace(track_index);
					return (true, None, model.toggle_visible(track_index));
				}

				let solo_btn = track_solo_btn_rect(track_left, track_y);
				if solo_btn.contains(pos) {
					self.selected_track_index.replace(track_index);
					return (true, None, model.toggle_solo(track_index));
				}

				self.selected_track_index = Some(track_index);
				return (true, None, false);
			}

			self.selected_track_index = Some(track_index);
			return (true, None, false);
		}

		if layout.ruler.contains(pos) {
			let time = self.x_to_time(pos.x, layout.timeline_left()).max(0.0);
			self.drag_state = DragState::Playhead;
			return (true, Some(time), false);
		}

		if layout.content.contains(pos) {
			if let Some((track_id, clip_id)) = self.find_clip_at(model, pos, bounds) {
				if self.ctrl_pressed {
					// Cmd/Ctrl: 既存の単一選択を selected_clips に吸収してからトグル
					if let Some(existing) = self.selected_clip.take()
						&& !self.selected_clips.contains(&existing)
					{
						self.selected_clips.push(existing);
					}
					let pair = (track_id, clip_id);
					if let Some(idx) = self.selected_clips.iter().position(|&c| c == pair) {
						self.selected_clips.remove(idx);
					} else {
						self.selected_clips.push(pair);
					}
					return (true, None, false);
				}

				// 複数選択に含まれていないクリップをクリック → 単一選択に切り替え
				if !self.selected_clips.contains(&(track_id, clip_id)) {
					self.selected_clip = Some((track_id, clip_id));
					self.selected_clips.clear();
				}
				self.start_clip_drag(model, pos, track_id, clip_id, layout.timeline_left());
				return (true, None, false);
			}

			if !self.ctrl_pressed {
				self.selected_clip = None;
				self.selected_clips.clear();
			}
			self.canvas_origin = bounds.position();
			self.drag_state = DragState::RangeSelect { start: pos };
			return (true, None, false);
		}

		(false, None, false)
	}

	pub(super) fn start_clip_drag(
		&mut self,
		model: &TimelineModel,
		pos: Point,
		track_id: usize,
		clip_id: usize,
		timeline_left: f32,
	) {
		if let Some(clip) = Self::find_clip(model, track_id, clip_id) {
			let x_start = self.time_to_x(clip.start_time, timeline_left);
			let x_end = self.time_to_x(clip.end_time(), timeline_left);

			// Resize handles don't support duplicating
			if pos.x < x_start + RESIZE_HANDLE_WIDTH {
				self.drag_state = DragState::ClipResizeLeft {
					track_id,
					clip_id,
					original_start: clip.start_time,
					original_duration: clip.duration,
				};
			} else if pos.x > x_end - RESIZE_HANDLE_WIDTH {
				self.drag_state = DragState::ClipResizeRight { track_id, clip_id };
			} else if self.shift_pressed {
				// Shift+drag: duplicate mode - store the original clip for ghost rendering
				let time = self.x_to_time(pos.x, timeline_left);
				self.drag_state = DragState::ClipDuplicating {
					track_id,
					original_clip: clip.clone(),
					offset: clip.start_time - time,
				};
			} else {
				let time = self.x_to_time(pos.x, timeline_left);
				self.drag_state = DragState::Clip {
					track_id,
					clip_id,
					offset: clip.start_time - time,
				};
			}
		}
	}

	pub(crate) fn handle_mouse_move(
		&mut self,
		model: &mut TimelineModel,
		pos: Point,
		timeline_left: f32,
		bounds: Rectangle,
	) -> (bool, Option<f32>) {
		self.cursor_abs_x = pos.x;
		self.timeline_left_abs = timeline_left;
		match self.drag_state.clone() {
			DragState::Playhead => {
				let time = self.x_to_time(pos.x, timeline_left).max(0.0);
				(true, Some(time))
			}
			DragState::Clip {
				track_id,
				clip_id,
				offset,
			} => {
				// 複数選択中は全クリップをまとめて移動（衝突スナップ付き）
				if self.selected_clips.len() > 1 {
					let cursor_time = self.x_to_time(pos.x, timeline_left);
					let proposed = (cursor_time + offset).max(0.0);

					let current_start = model
						.tracks
						.get(track_id)
						.and_then(|t| t.clips.iter().find(|c| c.id == clip_id))
						.map(|c| c.start_time)
						.unwrap_or(0.0);

					let raw_delta = proposed - current_start;
					let selected = self.selected_clips.clone();

					// 各選択クリップと同トラックの非選択クリップとの衝突でdeltaを絞り込む
					let mut constrained_delta = raw_delta;
					for &(sel_track, sel_clip_id) in &selected {
						let Some(track) = model.tracks.get(sel_track) else {
							continue;
						};
						let Some(sel) = track.clips.iter().find(|c| c.id == sel_clip_id) else {
							continue;
						};
						let sel_start = sel.start_time;
						let sel_end = sel_start + sel.duration;

						for blocker in track.clips.iter().filter(|c| !selected.contains(&(sel_track, c.id))) {
							let b_start = blocker.start_time;
							let b_end = b_start + blocker.duration;

							if raw_delta > 0.0 {
								// 右移動: sel の右端が blocker と重なりそうなら手前でスナップ
								if sel_end + constrained_delta > b_start && sel_start + constrained_delta < b_end {
									constrained_delta = constrained_delta.min((b_start - sel_end).max(0.0));
								}
							} else if raw_delta < 0.0 {
								// 左移動: sel の左端が blocker と重なりそうなら後ろでスナップ
								if sel_start + constrained_delta < b_end && sel_end + constrained_delta > b_start {
									constrained_delta = constrained_delta.max((b_end - sel_start).min(0.0));
								}
							}
						}
					}

					// 先頭クリップが 0 より前に出ないよう制約
					let min_start: f32 = selected
						.iter()
						.filter_map(|&(t, id)| {
							model
								.tracks
								.get(t)
								.and_then(|tr| tr.clips.iter().find(|c| c.id == id))
								.map(|c| c.start_time)
						})
						.fold(f32::INFINITY, f32::min);
					if constrained_delta < 0.0 {
						constrained_delta = constrained_delta.max(-min_start);
					}

					if constrained_delta != 0.0 {
						for (sel_track, sel_clip) in selected {
							if let Some(track) = model.tracks.get_mut(sel_track)
								&& let Some(clip) = track.clips.iter_mut().find(|c| c.id == sel_clip)
							{
								clip.start_time += constrained_delta;
							}
						}
					}
					return (true, None);
				}

				let cursor_time = self.x_to_time(pos.x, timeline_left);
				let proposed = (cursor_time + offset).max(0.0);

				// Get clip duration
				let clip_duration = model
					.tracks
					.get(track_id)
					.and_then(|t| t.clips.iter().find(|c| c.id == clip_id))
					.map(|c| c.duration)
					.unwrap_or(1.0);

				// Get current start to determine drag direction
				let current_start = model
					.tracks
					.get(track_id)
					.and_then(|t| t.clips.iter().find(|c| c.id == clip_id))
					.map(|c| c.start_time)
					.unwrap_or(0.0);

				let drag_direction = proposed - current_start;

				if self.alt_pressed {
					// まず前フレームで縮めたクリップを元のサイズに戻す
					if let Some((orig_track, orig_id, orig_start, orig_dur)) = self.alt_shrinking_original.take()
						&& let Some(track) = model.tracks.get_mut(orig_track)
						&& let Some(c) = track.clips.iter_mut().find(|c| c.id == orig_id)
					{
						c.start_time = orig_start;
						c.duration = orig_dur;
					}

					let mut shrunk_clip_id: Option<usize> = None;

					if let Some(track) = model.tracks.get_mut(track_id) {
						let mut clips: Vec<_> = track.clips.iter_mut().filter(|c| c.id != clip_id).collect();
						clips.sort_by(|a, b| {
							a.start_time
								.partial_cmp(&b.start_time)
								.unwrap_or(std::cmp::Ordering::Equal)
						});

						// D の右端が C の中にある → C の左端を押し出す (右移動で突入した状態を左戻しでも維持)
						for c in clips.iter_mut() {
							if c.start_time < proposed + clip_duration
								&& c.start_time + c.duration > proposed + clip_duration
							{
								self.alt_shrinking_original = Some((track_id, c.id, c.start_time, c.duration));
								shrunk_clip_id = Some(c.id);
								let old_end = c.start_time + c.duration;
								c.start_time = proposed + clip_duration;
								c.duration = (old_end - c.start_time).max(MIN_CLIP_DURATION);
								break;
							}
						}

						// D の左端が C の中にある → C の右端を切る (右端衝突がない場合のみ)
						if shrunk_clip_id.is_none() {
							for c in clips.iter_mut().rev() {
								if c.start_time < proposed && c.start_time + c.duration > proposed {
									self.alt_shrinking_original = Some((track_id, c.id, c.start_time, c.duration));
									shrunk_clip_id = Some(c.id);
									c.duration = (proposed - c.start_time).max(MIN_CLIP_DURATION);
									break;
								}
							}
						}
					}

					self.alt_shrinking_clip = shrunk_clip_id.map(|cid| (track_id, cid));

					// Move the dragged clip normally
					if let Some(track) = model.tracks.get_mut(track_id)
						&& let Some(clip) = track.clips.iter_mut().find(|c| c.id == clip_id)
					{
						clip.start_time = proposed;
					}
				} else {
					// Alt を離した場合は縮めていたクリップを復元する
					if let Some((orig_track, orig_id, orig_start, orig_dur)) = self.alt_shrinking_original.take()
						&& let Some(track) = model.tracks.get_mut(orig_track)
						&& let Some(c) = track.clips.iter_mut().find(|c| c.id == orig_id)
					{
						c.start_time = orig_start;
						c.duration = orig_dur;
					}
					self.alt_shrinking_clip = None;
					// Normal mode: snap to avoid overlap, don't place if no room
					let mut constrained_time = proposed;
					let mut could_place = true;

					if let Some(track) = model.tracks.get(track_id) {
						// Sort clips by start time to process in order
						let mut clips: Vec<_> = track.clips.iter().filter(|c| c.id != clip_id).collect();
						clips.sort_by(|a, b| {
							a.start_time
								.partial_cmp(&b.start_time)
								.unwrap_or(std::cmp::Ordering::Equal)
						});

						if drag_direction > 0.0 {
							// Moving right: find first clip that overlaps and would block
							for c in clips.iter() {
								if proposed < c.start_time + c.duration && proposed + clip_duration > c.start_time {
									// Cursor crossed past the blocker's right edge → snap after it
									let target_pos = if cursor_time > c.start_time + c.duration {
										c.start_time + c.duration
									} else {
										// Normal: snap before blocker
										c.start_time - clip_duration
									};
									let has_room = target_pos >= 0.0
										&& clips.iter().all(|other| {
											other.id == c.id
												|| target_pos >= other.start_time + other.duration
												|| target_pos + clip_duration <= other.start_time
										});
									if has_room {
										constrained_time = target_pos;
									} else {
										could_place = false;
									}
									break;
								}
							}
						} else if drag_direction < 0.0 {
							// Moving left: find first clip that overlaps
							for c in clips.iter() {
								if proposed < c.start_time + c.duration && proposed + clip_duration > c.start_time {
									// Cursor crossed past the blocker's left edge → snap before it
									let target_pos = if cursor_time < c.start_time {
										c.start_time - clip_duration
									} else {
										// Normal: snap after blocker
										c.start_time + c.duration
									};
									let has_room = target_pos >= 0.0
										&& clips.iter().all(|other| {
											other.id == c.id
												|| target_pos >= other.start_time + other.duration
												|| target_pos + clip_duration <= other.start_time
										});
									if has_room {
										constrained_time = target_pos;
									} else {
										could_place = false;
									}
									break;
								}
							}
						}
					}

					// Apply the constrained position only if valid
					if could_place
						&& let Some(track) = model.tracks.get_mut(track_id)
						&& let Some(clip) = track.clips.iter_mut().find(|c| c.id == clip_id)
					{
						clip.start_time = constrained_time.max(0.0);
					}
				}
				(true, None)
			}
			DragState::ClipResizeLeft {
				track_id,
				clip_id,
				original_start,
				original_duration,
			} => {
				let time = self.x_to_time(pos.x, timeline_left).max(0.0);
				let fixed_end = original_start + original_duration;

				// 左にあるクリップの右端のうち最も大きいもの（左端の下限）
				let left_bound = model
					.tracks
					.get(track_id)
					.map(|t| {
						t.clips
							.iter()
							.filter(|c| c.id != clip_id && c.start_time + c.duration <= fixed_end)
							.map(|c| c.start_time + c.duration)
							.fold(0.0_f32, f32::max)
					})
					.unwrap_or(0.0);

				if let Some(clip) = Self::find_clip_mut(model, track_id, clip_id) {
					let delta = time - original_start;
					let new_duration = (original_duration - delta).max(MIN_CLIP_DURATION);
					let new_start = (fixed_end - new_duration)
						.max(left_bound)
						.min(fixed_end - MIN_CLIP_DURATION);
					clip.start_time = new_start;
					clip.duration = fixed_end - new_start;
				}
				(true, None)
			}
			DragState::ClipResizeRight { track_id, clip_id } => {
				let end_time = self.x_to_time(pos.x, timeline_left);

				// 右にあるクリップの左端のうち最も小さいもの（右端の上限）
				let clip_start = model
					.tracks
					.get(track_id)
					.and_then(|t| t.clips.iter().find(|c| c.id == clip_id))
					.map(|c| c.start_time)
					.unwrap_or(0.0);
				let right_bound = model
					.tracks
					.get(track_id)
					.map(|t| {
						t.clips
							.iter()
							.filter(|c| c.id != clip_id && c.start_time >= clip_start)
							.map(|c| c.start_time)
							.fold(f32::INFINITY, f32::min)
					})
					.unwrap_or(f32::INFINITY);

				if let Some(clip) = Self::find_clip_mut(model, track_id, clip_id) {
					let clamped_end = end_time.min(right_bound);
					clip.duration = (clamped_end - clip.start_time).max(MIN_CLIP_DURATION);
				}
				(true, None)
			}
			DragState::ClipDuplicating {
				track_id,
				original_clip,
				offset,
			} => {
				// During duplicate drag, we add a duplicate clip to model at proposed position
				// The original clip stays where it is, and we drag the duplicate
				let proposed = self.x_to_time(pos.x, timeline_left) + offset;
				let proposed = proposed.max(0.0);

				if let Some(track) = model.tracks.get_mut(track_id) {
					// Check if we already have a pending duplicate clip
					let duplicate_exists = track.clips.iter().any(|c| c.id == original_clip.id + 10000);

					if !duplicate_exists {
						// Create a new clip as duplicate (use id + 10000 to mark as duplicate)
						let mut duplicate = original_clip.clone();
						duplicate.id = original_clip.id + 10000;
						duplicate.start_time = proposed;
						track.clips.push(duplicate);
					} else {
						// Update position of existing duplicate
						if let Some(clip) = track.clips.iter_mut().find(|c| c.id == original_clip.id + 10000) {
							clip.start_time = proposed;
						}
					}
				}
				(true, None)
			}
			DragState::ReorderTrack {
				from_index: _,
				current_index: _,
			} => {
				// Calculate gap index based on mouse Y position
				// Gap 0 = before track 0, Gap 1 = between track 0 and 1, etc.
				let track_labels_top = bounds.y + RANGE_SLIDER_HEIGHT + RULER_HEIGHT;
				let mut relative_y = pos.y - track_labels_top - self.scroll_offset.y;

				// Adjust for preview gap if tracks are shifted
				if let Some((from_idx, to_idx)) = self.get_reorder_indices() {
					let insert_idx = if to_idx < from_idx { to_idx } else { to_idx + 1 };
					let gap_position = (relative_y / TRACK_HEIGHT).floor() as usize;
					if gap_position > insert_idx {
						relative_y += TRACK_HEIGHT; // Compensate for shifted tracks
					}
				}

				let gap_index = ((relative_y + TRACK_HEIGHT * 0.5) / TRACK_HEIGHT).floor() as isize;
				let num_gaps = model.tracks.len() as isize + 1;

				let clamped_gap = gap_index.clamp(0, num_gaps - 1);

				if let DragState::ReorderTrack {
					from_index: _,
					current_index,
				} = &mut self.drag_state
				{
					*current_index = clamped_gap as usize;
				}
				(true, None)
			}
			DragState::RangeSelect { start } => {
				let x1 = start.x.min(pos.x);
				let x2 = start.x.max(pos.x);
				let y1 = start.y.min(pos.y);
				let y2 = start.y.max(pos.y);
				let rect = Rectangle {
					x: x1,
					y: y1,
					width: x2 - x1,
					height: y2 - y1,
				};
				self.selection_rect = Some(rect);
				self.selected_clips = self.find_clips_in_rect(model, rect, bounds);
				(false, None)
			}
			DragState::RangeSliderLeft {
				start_x,
				init_visible_start,
				fixed_visible_end,
				total_duration,
				slider_width,
			} => {
				let dx = pos.x - start_x;
				let new_start = (init_visible_start + dx / slider_width * total_duration).max(0.0);
				let new_start = new_start.min(fixed_visible_end - 0.5);
				let visible_duration = (fixed_visible_end - new_start).max(0.5);
				let content_w = (self.viewport_width - TRACK_LABEL_WIDTH).max(1.0);
				self.time_scale = (content_w / (visible_duration * PIXELS_PER_SECOND)).clamp(MIN_SCALE, MAX_SCALE);
				self.scroll_offset.x = (-new_start * PIXELS_PER_SECOND * self.time_scale).min(0.0);
				(true, None)
			}
			DragState::RangeSliderRight {
				start_x,
				fixed_visible_start,
				init_visible_end,
				total_duration,
				slider_width,
			} => {
				let dx = pos.x - start_x;
				let new_end = (init_visible_end + dx / slider_width * total_duration).max(fixed_visible_start + 0.5);
				let visible_duration = (new_end - fixed_visible_start).max(0.5);
				let content_w = (self.viewport_width - TRACK_LABEL_WIDTH).max(1.0);
				self.time_scale = (content_w / (visible_duration * PIXELS_PER_SECOND)).clamp(MIN_SCALE, MAX_SCALE);
				self.scroll_offset.x = (-fixed_visible_start * PIXELS_PER_SECOND * self.time_scale).min(0.0);
				(true, None)
			}
			DragState::RangeSliderMiddle {
				start_x,
				init_visible_start,
				total_duration,
				slider_width,
			} => {
				let dx = pos.x - start_x;
				let new_start = (init_visible_start + dx / slider_width * total_duration).max(0.0);
				self.scroll_offset.x = (-new_start * PIXELS_PER_SECOND * self.time_scale).min(0.0);
				(true, None)
			}
			DragState::None => {
				self.hovered_clip = self.find_clip_at(model, pos, bounds);
				(false, None)
			}
		}
	}

	/// マウスリリース時の処理
	///
	/// プレイヘッドドラッグ終了時は最終時間を返す
	pub(crate) fn handle_mouse_release(&mut self, _model: &mut TimelineModel) -> (bool, Option<f32>) {
		if let DragState::RangeSelect { .. } = self.drag_state {
			self.selection_rect = None;
			self.drag_state = DragState::None;
			return (false, None);
		}

		if let DragState::ReorderTrack {
			from_index,
			current_index,
		} = self.drag_state
		{
			if from_index != current_index {
				self.pending_reorder = Some((from_index, current_index));
			}
			// Trigger glow animation on the final position
			self.reorder_glow = Some((current_index, 1.0));
			self.drag_state = DragState::None;
			return (true, None);
		}

		// Handle ClipDuplicating -> finalize the duplicate
		if let DragState::ClipDuplicating { .. } = &self.drag_state {
			// The duplicate was already added to model during drag (in handle_mouse_move)
			// Just convert to regular Clip drag state for the final position
			// The duplicate stays, original stays
			self.drag_state = DragState::None;
			return (true, None);
		}

		if !matches!(self.drag_state, DragState::None) {
			self.drag_state = DragState::None;
			self.alt_shrinking_clip = None;
			self.alt_shrinking_original = None; // 復元せず確定
			return (true, None);
		}
		(false, None)
	}

	/// Get the current reorder indices if reordering is in progress
	pub fn get_reorder_indices(&self) -> Option<(usize, usize)> {
		match &self.drag_state {
			DragState::ReorderTrack {
				from_index,
				current_index,
			} if from_index != current_index => Some((*from_index, *current_index)),
			_ => None,
		}
	}

	/// Get pending reorder and clear it
	pub fn take_reorder(&mut self) -> Option<(usize, usize)> {
		self.pending_reorder.take()
	}
}

#[cfg(test)]
mod tests {
	use crate::interaction::{DragState, TimelineInteraction};
	use crate::message::{TimelineCanvasEvent, TimelineMessage, TimelineUpdate};
	use iced::keyboard::Modifiers;
	use iced::{Point, Rectangle};
	use nade_constants::timeline::*;
	use nade_core::{TimelineClip, TimelineModel, TimelineTrack};

	/// Canvas bounds in window coordinates. Wide enough for ~10 s at the default zoom.
	const BOUNDS: Rectangle = Rectangle {
		x: 0.0,
		y: 0.0,
		width: 1200.0,
		height: 400.0,
	};

	/// Window y of the top of the first track lane.
	fn lanes_top() -> f32 {
		BOUNDS.y + RANGE_SLIDER_HEIGHT + RULER_HEIGHT
	}

	/// Window x of `time` at the default zoom and scroll.
	fn x_at(time: f32) -> f32 {
		BOUNDS.x + TRACK_LABEL_WIDTH + time * PIXELS_PER_SECOND
	}

	/// Window point at `time` on the vertical middle of `track`.
	fn at(time: f32, track: usize) -> Point {
		Point::new(x_at(time), lanes_top() + (track as f32 + 0.5) * TRACK_HEIGHT)
	}

	/// Window point on the reorder handle of `track`.
	fn handle_of(track: usize) -> Point {
		Point::new(BOUNDS.x + TRACK_HANDLE_WIDTH * 0.5, at(0.0, track).y)
	}

	/// Builds a model with one track per entry; each clip is `(id, start, duration)`.
	fn model_with(tracks: &[&[(usize, f32, f32)]]) -> TimelineModel {
		let mut model = TimelineModel::new();
		for (index, clips) in tracks.iter().enumerate() {
			let mut track = TimelineTrack::new(&format!("Track {index}"));
			for &(id, start, duration) in *clips {
				track.add_clip(TimelineClip::new(id, &format!("Clip {id}"), start, duration));
			}
			model.add_track(track);
		}
		model
	}

	fn send(state: &mut TimelineInteraction, model: &mut TimelineModel, event: TimelineCanvasEvent) -> TimelineUpdate {
		state.apply_message(model, TimelineMessage::CanvasEvent(event), 0.0)
	}

	fn press(
		state: &mut TimelineInteraction,
		model: &mut TimelineModel,
		position: Point,
		modifiers: Modifiers,
	) -> TimelineUpdate {
		send(
			state,
			model,
			TimelineCanvasEvent::MousePressed {
				position,
				bounds: BOUNDS,
				modifiers,
			},
		)
	}

	fn move_to(state: &mut TimelineInteraction, model: &mut TimelineModel, position: Point) -> TimelineUpdate {
		send(
			state,
			model,
			TimelineCanvasEvent::MouseMoved {
				position,
				bounds: BOUNDS,
			},
		)
	}

	fn release(state: &mut TimelineInteraction, model: &mut TimelineModel) -> TimelineUpdate {
		send(state, model, TimelineCanvasEvent::MouseReleased)
	}

	/// `(start_time, duration)` of a clip.
	fn span(model: &TimelineModel, track: usize, id: usize) -> (f32, f32) {
		let clip = TimelineInteraction::find_clip(model, track, id).expect("clip exists");
		(clip.start_time, clip.duration)
	}

	fn assert_close(actual: f32, expected: f32) {
		assert!((actual - expected).abs() < 1e-4, "expected {expected}, got {actual}");
	}

	fn assert_span(model: &TimelineModel, track: usize, id: usize, start: f32, duration: f32) {
		let (actual_start, actual_duration) = span(model, track, id);
		assert_close(actual_start, start);
		assert_close(actual_duration, duration);
	}

	/// Pressing the body of a clip selects it and drags it by the pointer delta;
	/// releasing ends the drag and reports the clip as modified.
	#[test]
	fn clip_drag_moves_by_pointer_delta_and_ends_on_release() {
		let mut model = model_with(&[&[(0, 1.0, 2.0)]]);
		let mut state = TimelineInteraction::new();

		let pressed = press(&mut state, &mut model, at(2.0, 0), Modifiers::empty());
		assert!(!pressed.clip_modified);
		assert_eq!(state.selected_clip, Some((0, 0)));
		assert!(state.is_dragging_clip());
		assert!(!state.is_duplicating_clip());

		let moved = move_to(&mut state, &mut model, at(3.5, 0));
		assert!(moved.clip_modified);
		assert_span(&model, 0, 0, 2.5, 2.0);

		let released = release(&mut state, &mut model);
		assert!(released.clip_modified);
		assert!(!state.is_dragging_clip());
		assert!(matches!(state.drag_state, DragState::None));

		// After release, pointer motion no longer moves the clip.
		move_to(&mut state, &mut model, at(6.0, 0));
		assert_span(&model, 0, 0, 2.5, 2.0);
	}

	/// A clip dragged past the start of the timeline stops at time zero.
	#[test]
	fn clip_drag_stops_at_time_zero() {
		let mut model = model_with(&[&[(0, 1.0, 2.0)]]);
		let mut state = TimelineInteraction::new();

		press(&mut state, &mut model, at(2.0, 0), Modifiers::empty());
		move_to(&mut state, &mut model, at(0.3, 0));
		assert_span(&model, 0, 0, 0.0, 2.0);
	}

	/// Dragging right into a neighbour snaps the clip flush against the
	/// neighbour's left edge instead of overlapping it.
	#[test]
	fn clip_drag_right_snaps_before_a_blocker() {
		let mut model = model_with(&[&[(0, 0.0, 1.0), (1, 3.0, 1.0)]]);
		let mut state = TimelineInteraction::new();

		press(&mut state, &mut model, at(0.5, 0), Modifiers::empty());
		move_to(&mut state, &mut model, at(3.0, 0));
		assert_span(&model, 0, 0, 2.0, 1.0);
		assert_span(&model, 0, 1, 3.0, 1.0);
	}

	/// Once the cursor crosses the blocker's right edge, the clip jumps past it.
	#[test]
	fn clip_drag_right_jumps_past_a_blocker_the_cursor_crossed() {
		let mut model = model_with(&[&[(0, 0.0, 1.0), (1, 3.0, 1.0)]]);
		let mut state = TimelineInteraction::new();

		press(&mut state, &mut model, at(0.5, 0), Modifiers::empty());
		move_to(&mut state, &mut model, at(4.2, 0));
		assert_span(&model, 0, 0, 4.0, 1.0);
		assert_span(&model, 0, 1, 3.0, 1.0);
	}

	/// Dragging left into a neighbour snaps the clip flush against the
	/// neighbour's right edge.
	#[test]
	fn clip_drag_left_snaps_after_a_blocker() {
		let mut model = model_with(&[&[(0, 0.0, 1.0), (1, 3.0, 1.0)]]);
		let mut state = TimelineInteraction::new();

		press(&mut state, &mut model, at(3.5, 0), Modifiers::empty());
		move_to(&mut state, &mut model, at(1.3, 0));
		assert_span(&model, 0, 1, 1.0, 1.0);
		assert_span(&model, 0, 0, 0.0, 1.0);
	}

	/// When the snap target is itself occupied, the clip keeps its last valid
	/// position rather than overlapping anything.
	#[test]
	fn clip_drag_keeps_position_when_the_snap_target_is_occupied() {
		let mut model = model_with(&[&[(0, 0.0, 1.0), (1, 1.2, 0.4), (2, 2.0, 1.0)]]);
		let mut state = TimelineInteraction::new();

		press(&mut state, &mut model, at(0.5, 0), Modifiers::empty());
		// Proposed start 1.9 hits clip 2; snapping before it (1.0) would overlap clip 1.
		move_to(&mut state, &mut model, at(2.4, 0));
		assert_span(&model, 0, 0, 0.0, 1.0);
		assert_span(&model, 0, 1, 1.2, 0.4);
		assert_span(&model, 0, 2, 2.0, 1.0);
	}

	/// Dragging the left edge trims the start while the end stays fixed, down to
	/// the minimum clip duration.
	#[test]
	fn left_edge_trim_keeps_the_end_fixed() {
		let mut model = model_with(&[&[(0, 1.0, 2.0)]]);
		let mut state = TimelineInteraction::new();

		press(
			&mut state,
			&mut model,
			Point::new(x_at(1.0) + 2.0, at(0.0, 0).y),
			Modifiers::empty(),
		);
		assert!(matches!(state.drag_state, DragState::ClipResizeLeft { .. }));
		assert!(state.is_dragging_clip());

		let moved = move_to(&mut state, &mut model, at(0.5, 0));
		assert!(moved.clip_modified);
		assert_span(&model, 0, 0, 0.5, 2.5);

		move_to(&mut state, &mut model, at(2.95, 0));
		assert_span(&model, 0, 0, 3.0 - MIN_CLIP_DURATION, MIN_CLIP_DURATION);

		assert!(release(&mut state, &mut model).clip_modified);
		assert!(!state.is_dragging_clip());
	}

	/// The left edge cannot be trimmed over the clip to its left.
	#[test]
	fn left_edge_trim_stops_at_the_previous_clip() {
		let mut model = model_with(&[&[(1, 0.0, 0.6), (0, 1.0, 2.0)]]);
		let mut state = TimelineInteraction::new();

		press(
			&mut state,
			&mut model,
			Point::new(x_at(1.0) + 2.0, at(0.0, 0).y),
			Modifiers::empty(),
		);
		move_to(&mut state, &mut model, at(0.2, 0));
		assert_span(&model, 0, 0, 0.6, 2.4);
		assert_span(&model, 0, 1, 0.0, 0.6);
	}

	/// Dragging the right edge changes the duration only, down to the minimum
	/// clip duration.
	#[test]
	fn right_edge_trim_keeps_the_start_fixed() {
		let mut model = model_with(&[&[(0, 1.0, 2.0)]]);
		let mut state = TimelineInteraction::new();

		press(
			&mut state,
			&mut model,
			Point::new(x_at(3.0) - 2.0, at(0.0, 0).y),
			Modifiers::empty(),
		);
		assert!(matches!(state.drag_state, DragState::ClipResizeRight { .. }));

		move_to(&mut state, &mut model, at(4.0, 0));
		assert_span(&model, 0, 0, 1.0, 3.0);

		move_to(&mut state, &mut model, at(0.5, 0));
		assert_span(&model, 0, 0, 1.0, MIN_CLIP_DURATION);

		assert!(release(&mut state, &mut model).clip_modified);
	}

	/// The right edge cannot be trimmed over the clip to its right.
	#[test]
	fn right_edge_trim_stops_at_the_next_clip() {
		let mut model = model_with(&[&[(0, 1.0, 2.0), (1, 3.5, 1.0)]]);
		let mut state = TimelineInteraction::new();

		press(
			&mut state,
			&mut model,
			Point::new(x_at(3.0) - 2.0, at(0.0, 0).y),
			Modifiers::empty(),
		);
		move_to(&mut state, &mut model, at(5.0, 0));
		assert_span(&model, 0, 0, 1.0, 2.5);
		assert_span(&model, 0, 1, 3.5, 1.0);
	}

	/// Shift on a clip edge still trims; duplication only starts from the body.
	#[test]
	fn shift_on_a_clip_edge_trims_instead_of_duplicating() {
		let mut model = model_with(&[&[(0, 1.0, 2.0)]]);
		let mut state = TimelineInteraction::new();

		press(
			&mut state,
			&mut model,
			Point::new(x_at(1.0) + 2.0, at(0.0, 0).y),
			Modifiers::SHIFT,
		);
		assert!(matches!(state.drag_state, DragState::ClipResizeLeft { .. }));
		assert!(!state.is_duplicating_clip());
	}

	/// Shift+drag on a clip body leaves the original in place and drags a single
	/// copy of it; release keeps both. (Copy ids and cross-track moves are
	/// covered by issue #15 and not asserted here.)
	#[test]
	fn shift_drag_duplicates_and_leaves_the_original_in_place() {
		let mut model = model_with(&[&[(0, 1.0, 2.0)]]);
		let mut state = TimelineInteraction::new();

		press(&mut state, &mut model, at(2.0, 0), Modifiers::SHIFT);
		assert!(state.is_duplicating_clip());
		assert!(state.is_dragging_clip());
		assert_eq!(model.tracks[0].clips.len(), 1, "pressing alone does not copy");

		let copy_span = |model: &TimelineModel| {
			let copies: Vec<_> = model.tracks[0].clips.iter().filter(|clip| clip.id != 0).collect();
			assert_eq!(copies.len(), 1, "exactly one copy while dragging");
			(copies[0].start_time, copies[0].duration, copies[0].name.clone())
		};

		assert!(move_to(&mut state, &mut model, at(5.0, 0)).clip_modified);
		assert_span(&model, 0, 0, 1.0, 2.0);
		let (start, duration, name) = copy_span(&model);
		assert_close(start, 4.0);
		assert_close(duration, 2.0);
		assert_eq!(name, "Clip 0");

		// Further motion moves the same copy instead of adding more.
		move_to(&mut state, &mut model, at(6.0, 0));
		assert_span(&model, 0, 0, 1.0, 2.0);
		assert_close(copy_span(&model).0, 5.0);

		assert!(release(&mut state, &mut model).clip_modified);
		assert!(!state.is_duplicating_clip());
		assert!(!state.is_dragging_clip());
		assert_span(&model, 0, 0, 1.0, 2.0);
		assert_close(copy_span(&model).0, 5.0);
	}

	/// With several clips selected, dragging one moves them together and the
	/// group stops as soon as any member would hit an unselected clip.
	#[test]
	fn group_drag_stops_at_the_first_collision() {
		let mut model = model_with(&[&[(0, 0.0, 1.0), (1, 1.2, 0.5), (2, 3.0, 1.0)]]);
		let mut state = TimelineInteraction::new();

		// Rubber-band select clips 0 and 1 from the empty space between 1 and 2.
		press(&mut state, &mut model, at(2.2, 0), Modifiers::empty());
		assert!(matches!(state.drag_state, DragState::RangeSelect { .. }));
		let selecting = move_to(&mut state, &mut model, at(0.5, 0));
		assert!(!selecting.clip_modified);
		assert!(state.selection_rect.is_some());
		assert_eq!(state.selected_clips, vec![(0, 0), (0, 1)]);
		assert!(!release(&mut state, &mut model).clip_modified);
		assert!(state.selection_rect.is_none());
		assert_eq!(state.selected_clips, vec![(0, 0), (0, 1)]);

		// Grabbing a selected clip keeps the group selection.
		press(&mut state, &mut model, at(0.5, 0), Modifiers::empty());
		assert_eq!(state.selected_clips, vec![(0, 0), (0, 1)]);

		// Requested delta is +2.0, but clip 1 reaches clip 2 after +1.3.
		move_to(&mut state, &mut model, at(2.5, 0));
		assert_span(&model, 0, 0, 1.3, 1.0);
		assert_span(&model, 0, 1, 2.5, 0.5);
		assert_span(&model, 0, 2, 3.0, 1.0);

		// Dragging far left stops when the leading clip reaches time zero.
		move_to(&mut state, &mut model, at(-5.0, 0));
		assert_span(&model, 0, 0, 0.0, 1.0);
		assert_span(&model, 0, 1, 1.2, 0.5);

		assert!(release(&mut state, &mut model).clip_modified);
	}

	/// Ctrl/Cmd+click toggles clips in the multi-selection without dragging;
	/// a plain click falls back to a single selection; clicking empty space clears it.
	#[test]
	fn modifier_click_toggles_selection_and_plain_click_replaces_it() {
		let mut model = model_with(&[&[(0, 0.0, 1.0), (1, 2.0, 1.0)]]);
		let mut state = TimelineInteraction::new();

		press(&mut state, &mut model, at(0.5, 0), Modifiers::COMMAND);
		assert!(!state.is_dragging_clip());
		release(&mut state, &mut model);
		assert_eq!(state.selected_clip_ids(), vec![(0, 0)]);

		press(&mut state, &mut model, at(2.5, 0), Modifiers::COMMAND);
		release(&mut state, &mut model);
		assert_eq!(state.selected_clip_ids(), vec![(0, 0), (0, 1)]);

		press(&mut state, &mut model, at(0.5, 0), Modifiers::COMMAND);
		release(&mut state, &mut model);
		assert_eq!(state.selected_clip_ids(), vec![(0, 1)]);

		press(&mut state, &mut model, at(0.5, 0), Modifiers::empty());
		release(&mut state, &mut model);
		assert_eq!(state.selected_clip, Some((0, 0)));
		assert!(state.selected_clips.is_empty());

		press(&mut state, &mut model, at(6.0, 0), Modifiers::empty());
		release(&mut state, &mut model);
		assert!(state.selected_clip_ids().is_empty());
	}

	/// Pressing a track's reorder handle selects the track and starts a reorder;
	/// releasing without moving to another slot requests nothing.
	#[test]
	fn track_reorder_press_and_release_in_place_requests_nothing() {
		let mut model = model_with(&[&[], &[], &[]]);
		let mut state = TimelineInteraction::new();

		let pressed = press(&mut state, &mut model, handle_of(1), Modifiers::empty());
		assert!(!pressed.clip_modified);
		assert_eq!(state.selected_track_index, Some(1));
		assert!(matches!(
			state.drag_state,
			DragState::ReorderTrack {
				from_index: 1,
				current_index: 1
			}
		));
		assert_eq!(state.get_reorder_indices(), None);

		let released = release(&mut state, &mut model);
		assert!(!released.clip_modified);
		assert!(matches!(state.drag_state, DragState::None));
		assert_eq!(state.take_reorder(), None);
	}

	/// Dragging a track to the top requests a move to index 0 on release. The
	/// request is handed over once and the model itself is left to the caller.
	#[test]
	fn track_reorder_to_the_top_is_requested_once_on_release() {
		let mut model = model_with(&[&[], &[], &[]]);
		let mut state = TimelineInteraction::new();

		press(&mut state, &mut model, handle_of(2), Modifiers::empty());
		move_to(
			&mut state,
			&mut model,
			Point::new(5.0, lanes_top() + TRACK_HEIGHT * 0.1),
		);
		assert_eq!(state.get_reorder_indices(), Some((2, 0)));

		// Above the lanes clamps to the first slot.
		move_to(&mut state, &mut model, Point::new(5.0, lanes_top() - 100.0));
		assert_eq!(state.get_reorder_indices(), Some((2, 0)));

		// Nothing is applied while dragging.
		assert_eq!(state.take_reorder(), None);
		let names: Vec<_> = model.tracks.iter().map(|track| track.name.as_str()).collect();
		assert_eq!(names, ["Track 0", "Track 1", "Track 2"]);

		release(&mut state, &mut model);
		assert_eq!(state.get_reorder_indices(), None);
		assert_eq!(state.take_reorder(), Some((2, 0)));
		assert_eq!(state.take_reorder(), None);
	}

	/// Dragging a track down requests a move further down.
	#[test]
	fn track_reorder_downwards_requests_a_later_slot() {
		let mut model = model_with(&[&[], &[], &[]]);
		let mut state = TimelineInteraction::new();

		press(&mut state, &mut model, handle_of(0), Modifiers::empty());
		move_to(
			&mut state,
			&mut model,
			Point::new(5.0, lanes_top() + TRACK_HEIGHT * 2.0),
		);
		release(&mut state, &mut model);
		assert!(matches!(state.take_reorder(), Some((0, to)) if to > 0));
	}

	/// Moving away and back to the original slot before releasing requests nothing.
	#[test]
	fn track_reorder_back_to_the_original_slot_requests_nothing() {
		let mut model = model_with(&[&[], &[], &[]]);
		let mut state = TimelineInteraction::new();

		press(&mut state, &mut model, handle_of(1), Modifiers::empty());
		move_to(
			&mut state,
			&mut model,
			Point::new(5.0, lanes_top() + TRACK_HEIGHT * 2.9),
		);
		assert!(state.get_reorder_indices().is_some());
		move_to(
			&mut state,
			&mut model,
			Point::new(5.0, lanes_top() + TRACK_HEIGHT * 1.2),
		);
		assert_eq!(state.get_reorder_indices(), None);

		release(&mut state, &mut model);
		assert_eq!(state.take_reorder(), None);
	}
}
