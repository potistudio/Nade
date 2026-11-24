//! Scalar keyframe animation curves.

use serde::{Deserialize, Serialize};

const KEY_TIME_EPSILON: f32 = 0.0001;
const DEFAULT_HANDLE_TIME: f32 = 1.0 / 3.0;

/// Interpolation used from a keyframe to the following keyframe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Interpolation {
	#[default]
	Bezier,
	Linear,
	Hold,
}

/// One side of a Bezier keyframe handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleSide {
	Left,
	Right,
}

/// A scalar keyframe. Handle values are offsets from `(time, value)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
	pub id: u64,
	pub time: f32,
	pub value: f32,
	pub left_handle: [f32; 2],
	pub right_handle: [f32; 2],
	pub interpolation: Interpolation,
}

impl Keyframe {
	fn new(id: u64, time: f32, value: f32) -> Self {
		Self {
			id,
			time,
			value,
			left_handle: [-DEFAULT_HANDLE_TIME, 0.0],
			right_handle: [DEFAULT_HANDLE_TIME, 0.0],
			interpolation: Interpolation::Bezier,
		}
	}

	pub fn handle_position(&self, side: HandleSide) -> [f32; 2] {
		let offset = match side {
			HandleSide::Left => self.left_handle,
			HandleSide::Right => self.right_handle,
		};
		[self.time + offset[0], self.value + offset[1]]
	}
}

/// An ordered collection of scalar keyframes.
///
/// Deserialization sanitizes untrusted data: non-finite keys are dropped, keys are
/// sorted and merged when closer than the key time tolerance, duplicate ids are
/// reassigned and `next_id` always exceeds every key id.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AnimationCurve {
	keys: Vec<Keyframe>,
	next_id: u64,
}

#[derive(Deserialize)]
struct AnimationCurveWire {
	#[serde(default)]
	keys: Vec<Keyframe>,
	#[serde(default)]
	next_id: u64,
}

impl<'de> Deserialize<'de> for AnimationCurve {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		let wire = AnimationCurveWire::deserialize(deserializer)?;
		Ok(Self::sanitized(wire.keys, wire.next_id))
	}
}

impl AnimationCurve {
	/// A curve without keys (usable in statics).
	pub const EMPTY: Self = Self {
		keys: Vec::new(),
		next_id: 0,
	};

	/// Id returned by [`add_key`](Self::add_key) when the key was rejected.
	pub const INVALID_KEY_ID: u64 = u64::MAX;

	pub fn keys(&self) -> &[Keyframe] {
		&self.keys
	}

	pub fn is_empty(&self) -> bool {
		self.keys.is_empty()
	}

	pub fn key(&self, id: u64) -> Option<&Keyframe> {
		self.keys.iter().find(|key| key.id == id)
	}

	/// Adds a key or replaces the value of an existing key at the same time.
	///
	/// Non-finite `time` or `value` leaves the curve untouched and returns
	/// [`INVALID_KEY_ID`](Self::INVALID_KEY_ID), which never names a key.
	pub fn add_key(&mut self, time: f32, value: f32) -> u64 {
		if !time.is_finite() || !value.is_finite() {
			return Self::INVALID_KEY_ID;
		}
		if let Some(key) = self
			.keys
			.iter_mut()
			.find(|key| (key.time - time).abs() <= KEY_TIME_EPSILON)
		{
			key.value = value;
			return key.id;
		}

		let id = self.allocate_id();
		self.keys.push(Keyframe::new(id, time.max(0.0), value));
		self.sort_keys();
		id
	}

	pub fn remove_key(&mut self, id: u64) -> bool {
		let Some(index) = self.keys.iter().position(|key| key.id == id) else {
			return false;
		};
		self.keys.remove(index);
		true
	}

	pub fn set_key(&mut self, id: u64, time: f32, value: f32) -> bool {
		if !time.is_finite() || !value.is_finite() {
			return false;
		}
		let Some(index) = self.keys.iter().position(|key| key.id == id) else {
			return false;
		};

		let min_time = index
			.checked_sub(1)
			.and_then(|previous| self.keys.get(previous))
			.map_or(0.0, |key| key.time + KEY_TIME_EPSILON);
		let max_time = self
			.keys
			.get(index + 1)
			.map_or(f32::INFINITY, |key| key.time - KEY_TIME_EPSILON);
		let key = &mut self.keys[index];
		// Neighbours closer than twice the tolerance invert the bounds; keep the
		// current time rather than panicking like `f32::clamp` would.
		if min_time <= max_time {
			key.time = time.max(min_time).min(max_time);
		}
		key.value = value;
		true
	}

	pub fn set_interpolation(&mut self, id: u64, interpolation: Interpolation) -> bool {
		let Some(key) = self.keys.iter_mut().find(|key| key.id == id) else {
			return false;
		};
		key.interpolation = interpolation;
		true
	}

	/// Moves one Bezier handle while keeping its time inside the adjacent segment.
	pub fn set_handle(&mut self, id: u64, side: HandleSide, time: f32, value: f32) -> bool {
		if !time.is_finite() || !value.is_finite() {
			return false;
		}
		let Some(index) = self.keys.iter().position(|key| key.id == id) else {
			return false;
		};
		let key_time = self.keys[index].time;
		let constrained_time = match side {
			HandleSide::Left => {
				let minimum = index
					.checked_sub(1)
					.and_then(|previous| self.keys.get(previous))
					.map_or(key_time, |key| key.time);
				time.min(key_time).max(minimum.min(key_time))
			}
			HandleSide::Right => {
				let maximum = self.keys.get(index + 1).map_or(key_time, |key| key.time);
				time.max(key_time).min(maximum.max(key_time))
			}
		};
		let offset = [constrained_time - key_time, value - self.keys[index].value];
		match side {
			HandleSide::Left => self.keys[index].left_handle = offset,
			HandleSide::Right => self.keys[index].right_handle = offset,
		}
		true
	}

	pub fn evaluate(&self, base_value: f32, time: f32) -> f32 {
		let Some(first) = self.keys.first() else {
			return base_value;
		};
		if time <= first.time {
			return first.value;
		}
		let Some(last) = self.keys.last() else {
			return base_value;
		};
		if time >= last.time {
			return last.value;
		}

		let next_index = self.keys.partition_point(|key| key.time < time);
		let left = self.keys[next_index - 1];
		let right = self.keys[next_index];
		match left.interpolation {
			Interpolation::Hold => left.value,
			Interpolation::Linear => {
				let amount = (time - left.time) / (right.time - left.time);
				left.value + (right.value - left.value) * amount
			}
			Interpolation::Bezier => evaluate_bezier(left, right, time),
		}
	}

	/// Key sitting on `time` (within the key time tolerance).
	pub fn key_at(&self, time: f32) -> Option<&Keyframe> {
		self.keys.iter().find(|key| (key.time - time).abs() <= KEY_TIME_EPSILON)
	}

	/// Time of the closest key strictly before `time`.
	pub fn previous_key_time(&self, time: f32) -> Option<f32> {
		self.keys
			.iter()
			.rev()
			.find(|key| key.time < time - KEY_TIME_EPSILON)
			.map(|key| key.time)
	}

	/// Time of the closest key strictly after `time`.
	pub fn next_key_time(&self, time: f32) -> Option<f32> {
		self.keys
			.iter()
			.find(|key| key.time > time + KEY_TIME_EPSILON)
			.map(|key| key.time)
	}

	/// Move every key by `delta` seconds (the layer moved in time).
	pub fn shift_times(&mut self, delta: f32) {
		if !delta.is_finite() {
			return;
		}
		for key in &mut self.keys {
			key.time += delta;
		}
	}

	/// After Effects' Easy Ease (F9): flat Bezier handles reaching a third of
	/// the way to the neighbouring keys, so motion eases in and out.
	pub fn easy_ease(&mut self, id: u64) -> bool {
		let Some(index) = self.keys.iter().position(|key| key.id == id) else {
			return false;
		};
		let time = self.keys[index].time;
		let previous = index.checked_sub(1).map(|previous| self.keys[previous].time);
		let next = self.keys.get(index + 1).map(|key| key.time);
		let key = &mut self.keys[index];
		key.interpolation = Interpolation::Bezier;
		key.left_handle = [
			previous.map_or(-DEFAULT_HANDLE_TIME, |previous| (previous - time) / 3.0),
			0.0,
		];
		key.right_handle = [next.map_or(DEFAULT_HANDLE_TIME, |next| (next - time) / 3.0), 0.0];
		true
	}

	pub fn bounds(&self) -> Option<([f32; 2], [f32; 2])> {
		let first = self.keys.first()?;
		let mut min = [first.time, first.value];
		let mut max = min;
		for key in &self.keys {
			min[0] = min[0].min(key.time);
			min[1] = min[1].min(key.value);
			max[0] = max[0].max(key.time);
			max[1] = max[1].max(key.value);
		}
		Some((min, max))
	}

	fn allocate_id(&mut self) -> u64 {
		let candidate = self.next_id;
		let taken = |id: u64| id == Self::INVALID_KEY_ID || self.keys.iter().any(|key| key.id == id);
		let id = if taken(candidate) {
			(0..Self::INVALID_KEY_ID)
				.find(|&id| !taken(id))
				.unwrap_or(Self::INVALID_KEY_ID)
		} else {
			candidate
		};
		self.next_id = self.next_id.max(id.saturating_add(1));
		id
	}

	fn sanitized(keys: Vec<Keyframe>, next_id: u64) -> Self {
		let mut keys: Vec<Keyframe> = keys
			.into_iter()
			.filter(|key| key.time.is_finite() && key.value.is_finite())
			.map(|mut key| {
				if !key.left_handle.iter().all(|value| value.is_finite()) {
					key.left_handle = [-DEFAULT_HANDLE_TIME, 0.0];
				}
				if !key.right_handle.iter().all(|value| value.is_finite()) {
					key.right_handle = [DEFAULT_HANDLE_TIME, 0.0];
				}
				key
			})
			.collect();
		// Stable sort keeps file order for equal times, so "later key wins" below.
		keys.sort_by(|a, b| a.time.total_cmp(&b.time));
		let mut merged: Vec<Keyframe> = Vec::with_capacity(keys.len());
		for key in keys {
			match merged.last_mut() {
				Some(last) if key.time - last.time <= KEY_TIME_EPSILON => *last = key,
				_ => merged.push(key),
			}
		}

		let mut curve = Self {
			keys: Vec::with_capacity(merged.len()),
			next_id,
		};
		let mut seen = std::collections::HashSet::with_capacity(merged.len());
		let mut duplicates = Vec::new();
		for key in merged {
			if key.id != Self::INVALID_KEY_ID && seen.insert(key.id) {
				curve.next_id = curve.next_id.max(key.id.saturating_add(1));
			} else {
				duplicates.push(curve.keys.len());
			}
			curve.keys.push(key);
		}
		// Reassign after every surviving id is known so fresh ids never collide.
		for &index in &duplicates {
			curve.keys[index].id = Self::INVALID_KEY_ID;
		}
		for index in duplicates {
			curve.keys[index].id = curve.allocate_id();
		}
		curve
	}

	fn sort_keys(&mut self) {
		self.keys.sort_by(|a, b| a.time.total_cmp(&b.time));
	}
}

fn evaluate_bezier(left: Keyframe, right: Keyframe, time: f32) -> f32 {
	let p0 = [left.time, left.value];
	let p1 = [
		(left.time + left.right_handle[0]).clamp(left.time, right.time),
		left.value + left.right_handle[1],
	];
	let p2 = [
		(right.time + right.left_handle[0]).clamp(left.time, right.time),
		right.value + right.left_handle[1],
	];
	let p3 = [right.time, right.value];

	let mut low = 0.0;
	let mut high = 1.0;
	for _ in 0..24 {
		let parameter = (low + high) * 0.5;
		if cubic(p0[0], p1[0], p2[0], p3[0], parameter) < time {
			low = parameter;
		} else {
			high = parameter;
		}
	}
	cubic(p0[1], p1[1], p2[1], p3[1], (low + high) * 0.5)
}

fn cubic(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
	let inverse = 1.0 - t;
	inverse.powi(3) * p0 + 3.0 * inverse.powi(2) * t * p1 + 3.0 * inverse * t.powi(2) * p2 + t.powi(3) * p3
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn empty_curve_returns_base_value() {
		assert_eq!(AnimationCurve::default().evaluate(3.0, 1.0), 3.0);
	}

	#[test]
	fn adding_at_same_time_replaces_value() {
		let mut curve = AnimationCurve::default();
		let first_id = curve.add_key(1.0, 2.0);
		let replacement_id = curve.add_key(1.0, 4.0);
		assert_eq!(first_id, replacement_id);
		assert_eq!(curve.keys().len(), 1);
		assert_eq!(curve.evaluate(0.0, 1.0), 4.0);
	}

	#[test]
	fn linear_curve_interpolates_between_keys() {
		let mut curve = AnimationCurve::default();
		let first = curve.add_key(0.0, 10.0);
		curve.add_key(2.0, 20.0);
		curve.set_interpolation(first, Interpolation::Linear);
		assert!((curve.evaluate(0.0, 0.5) - 12.5).abs() < 0.0001);
	}

	#[test]
	fn hold_curve_keeps_previous_value() {
		let mut curve = AnimationCurve::default();
		let first = curve.add_key(0.0, 10.0);
		curve.add_key(2.0, 20.0);
		curve.set_interpolation(first, Interpolation::Hold);
		assert_eq!(curve.evaluate(0.0, 1.5), 10.0);
	}

	#[test]
	fn bezier_curve_reaches_endpoints() {
		let mut curve = AnimationCurve::default();
		curve.add_key(1.0, 4.0);
		curve.add_key(3.0, 8.0);
		assert_eq!(curve.evaluate(0.0, 0.0), 4.0);
		assert_eq!(curve.evaluate(0.0, 4.0), 8.0);
		assert!((curve.evaluate(0.0, 2.0) - 6.0).abs() < 0.001);
	}

	#[test]
	fn key_movement_cannot_cross_neighbor() {
		let mut curve = AnimationCurve::default();
		let first = curve.add_key(1.0, 1.0);
		curve.add_key(2.0, 2.0);
		curve.set_key(first, 3.0, 3.0);
		assert!(curve.key(first).expect("key").time < 2.0);
	}

	#[test]
	fn handle_time_stays_inside_segment() {
		let mut curve = AnimationCurve::default();
		let first = curve.add_key(1.0, 1.0);
		curve.add_key(2.0, 2.0);
		curve.set_handle(first, HandleSide::Right, 8.0, 3.0);
		assert_eq!(
			curve.key(first).expect("key").handle_position(HandleSide::Right)[0],
			2.0
		);
	}

	#[test]
	fn finds_neighbouring_keys() {
		let mut curve = AnimationCurve::default();
		curve.add_key(1.0, 0.0);
		curve.add_key(3.0, 1.0);

		assert!(curve.key_at(1.0).is_some());
		assert!(curve.key_at(2.0).is_none());
		assert_eq!(curve.previous_key_time(3.0), Some(1.0));
		assert_eq!(curve.next_key_time(1.0), Some(3.0));
		assert_eq!(curve.next_key_time(3.0), None);
		assert_eq!(curve.previous_key_time(0.5), None);
	}

	#[test]
	fn easy_ease_flattens_handles_to_a_third() {
		let mut curve = AnimationCurve::default();
		curve.add_key(0.0, 0.0);
		let middle = curve.add_key(3.0, 10.0);
		curve.add_key(4.5, 0.0);
		curve.set_interpolation(middle, Interpolation::Linear);
		assert!(curve.easy_ease(middle));
		let key = curve.key(middle).unwrap();
		assert_eq!(key.interpolation, Interpolation::Bezier);
		assert_eq!(key.left_handle, [-1.0, 0.0]);
		assert_eq!(key.right_handle, [0.5, 0.0]);

		curve.shift_times(1.0);
		assert_eq!(curve.keys()[0].time, 1.0);
		assert_eq!(curve.evaluate(0.0, 4.0), 10.0);
	}

	fn key_json(id: u64, time: f32, value: f32) -> String {
		format!(
			r#"{{"id":{id},"time":{time},"value":{value},"left_handle":[-0.3,0.0],"right_handle":[0.3,0.0],"interpolation":"Bezier"}}"#
		)
	}

	#[test]
	fn deserialize_sorts_unsorted_keys() {
		let json = format!(
			r#"{{"keys":[{},{}],"next_id":2}}"#,
			key_json(0, 2.0, 1.0),
			key_json(1, 1.0, 0.0)
		);
		let curve: AnimationCurve = serde_json::from_str(&json).unwrap();
		let times: Vec<f32> = curve.keys().iter().map(|key| key.time).collect();
		assert_eq!(times, vec![1.0, 2.0]);
		assert_eq!(curve.evaluate(0.0, 0.0), 0.0);
	}

	#[test]
	fn deserialize_merges_close_keys_and_set_key_never_panics() {
		let json = format!(
			r#"{{"keys":[{},{},{}],"next_id":3}}"#,
			key_json(0, 1.0, 1.0),
			key_json(1, 1.00005, 2.0),
			key_json(2, 2.0, 3.0)
		);
		let mut curve: AnimationCurve = serde_json::from_str(&json).unwrap();
		assert_eq!(curve.keys().len(), 2);
		assert_eq!(curve.keys()[0].value, 2.0, "later key wins a merge");
		assert!(
			curve
				.keys()
				.windows(2)
				.all(|pair| pair[1].time - pair[0].time > KEY_TIME_EPSILON)
		);
		for key in curve.keys().to_vec() {
			assert!(curve.set_key(key.id, 5.0, 1.0));
			assert!(curve.set_key(key.id, -5.0, 1.0));
		}
	}

	#[test]
	fn set_key_with_inverted_neighbour_bounds_keeps_time() {
		let mut curve = AnimationCurve {
			keys: vec![
				Keyframe::new(0, 1.0, 0.0),
				Keyframe::new(1, 1.00005, 0.0),
				Keyframe::new(2, 1.0001, 0.0),
			],
			next_id: 3,
		};
		assert!(curve.set_key(1, 9.0, 4.0));
		let key = curve.key(1).unwrap();
		assert_eq!(key.time, 1.00005);
		assert_eq!(key.value, 4.0);
	}

	#[test]
	fn non_finite_edits_are_rejected() {
		let mut curve = AnimationCurve::default();
		assert_eq!(curve.add_key(f32::NAN, 1.0), AnimationCurve::INVALID_KEY_ID);
		assert_eq!(curve.add_key(1.0, f32::INFINITY), AnimationCurve::INVALID_KEY_ID);
		assert!(curve.is_empty());

		let id = curve.add_key(1.0, 1.0);
		assert!(!curve.set_key(id, f32::NAN, 2.0));
		assert!(!curve.set_key(id, 2.0, f32::NAN));
		assert!(!curve.set_handle(id, HandleSide::Right, f32::NAN, 0.0));
		curve.shift_times(f32::NAN);
		let key = curve.key(id).unwrap();
		assert_eq!((key.time, key.value), (1.0, 1.0));
	}

	#[test]
	fn set_handle_never_panics_when_neighbours_overlap() {
		let mut curve = AnimationCurve {
			keys: vec![Keyframe::new(0, 2.0, 0.0), Keyframe::new(1, 1.0, 0.0)],
			next_id: 2,
		};
		assert!(curve.set_handle(0, HandleSide::Right, 5.0, 0.0));
		assert!(curve.set_handle(1, HandleSide::Left, -5.0, 0.0));
	}

	#[test]
	fn deserialize_repairs_duplicate_ids_and_stale_next_id() {
		let json = format!(
			r#"{{"keys":[{},{},{}],"next_id":0}}"#,
			key_json(7, 0.0, 0.0),
			key_json(7, 1.0, 1.0),
			key_json(u64::MAX, 2.0, 2.0)
		);
		let mut curve: AnimationCurve = serde_json::from_str(&json).unwrap();
		let mut ids: Vec<u64> = curve.keys().iter().map(|key| key.id).collect();
		ids.sort_unstable();
		ids.dedup();
		assert_eq!(ids.len(), 3);
		assert!(!ids.contains(&AnimationCurve::INVALID_KEY_ID));
		let fresh = curve.add_key(3.0, 3.0);
		assert!(curve.keys().iter().filter(|key| key.id == fresh).count() == 1);
	}

	#[test]
	fn deserialize_drops_non_finite_keys_and_handles() {
		let mut bad = Keyframe::new(1, 2.0, 0.0);
		bad.left_handle = [f32::NAN, 0.0];
		let curve = AnimationCurve::sanitized(
			vec![
				Keyframe::new(0, f32::NAN, 0.0),
				bad,
				Keyframe::new(2, 3.0, f32::INFINITY),
			],
			u64::MAX,
		);
		assert_eq!(curve.keys().len(), 1);
		assert_eq!(curve.keys()[0].left_handle, [-DEFAULT_HANDLE_TIME, 0.0]);
	}

	#[test]
	fn add_key_survives_saturated_next_id() {
		let mut curve = AnimationCurve::sanitized(vec![Keyframe::new(0, 0.0, 0.0)], u64::MAX);
		let id = curve.add_key(1.0, 1.0);
		assert_ne!(id, AnimationCurve::INVALID_KEY_ID);
		assert_ne!(id, 0);
	}
}
