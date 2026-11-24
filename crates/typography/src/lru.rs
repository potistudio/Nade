//! A bounded, byte-budgeted LRU shared by the text caches ([`TextLayoutCache`] here, the glyph
//! mask cache of the text renderer), plus the canonical float bits their keys compare by.
//!
//! [`TextLayoutCache`]: crate::TextLayoutCache

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Counters and occupancy of one cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
	pub hits: u64,
	pub misses: u64,
	pub entries: usize,
	/// Approximate heap bytes held by the entries.
	pub bytes: usize,
}

/// Canonical bit pattern of `value`: `-0.0` is `+0.0` and every NaN is the same NaN, so equal bits
/// mean the value behaves identically.
#[inline]
pub fn canonical_bits(value: f32) -> u32 {
	if value.is_nan() {
		0x7fc0_0000
	} else if value == 0.0 {
		0
	} else {
		value.to_bits()
	}
}

const NIL: usize = usize::MAX;

struct Slot<K, V> {
	key: K,
	value: V,
	bytes: usize,
	/// Towards the most recently used end.
	prev: usize,
	/// Towards the least recently used end.
	next: usize,
}

/// O(1) LRU map with an entry limit and a byte budget: a slab of slots in a doubly linked
/// recency list plus a key → slot index.
pub struct Lru<K, V> {
	index: HashMap<K, usize>,
	slots: Vec<Option<Slot<K, V>>>,
	free: Vec<usize>,
	/// Most recently used.
	head: usize,
	/// Least recently used.
	tail: usize,
	bytes: usize,
	max_entries: usize,
	max_bytes: usize,
	hits: u64,
	misses: u64,
}

impl<K: Eq + Hash + Clone, V: Clone> Lru<K, V> {
	pub fn new(max_entries: usize, max_bytes: usize) -> Self {
		Self {
			index: HashMap::new(),
			slots: Vec::new(),
			free: Vec::new(),
			head: NIL,
			tail: NIL,
			bytes: 0,
			max_entries: max_entries.max(1),
			max_bytes,
			hits: 0,
			misses: 0,
		}
	}

	fn slot(&self, index: usize) -> &Slot<K, V> {
		self.slots[index].as_ref().expect("linked LRU slot is occupied")
	}

	fn slot_mut(&mut self, index: usize) -> &mut Slot<K, V> {
		self.slots[index].as_mut().expect("linked LRU slot is occupied")
	}

	fn unlink(&mut self, index: usize) {
		let (prev, next) = {
			let slot = self.slot(index);
			(slot.prev, slot.next)
		};
		match prev {
			NIL => self.head = next,
			prev => self.slot_mut(prev).next = next,
		}
		match next {
			NIL => self.tail = prev,
			next => self.slot_mut(next).prev = prev,
		}
	}

	fn push_front(&mut self, index: usize) {
		let head = self.head;
		{
			let slot = self.slot_mut(index);
			slot.prev = NIL;
			slot.next = head;
		}
		match head {
			NIL => self.tail = index,
			head => self.slot_mut(head).prev = index,
		}
		self.head = index;
	}

	/// The value of `key`, marked most recently used. Counts a hit or a miss.
	pub fn get(&mut self, key: &K) -> Option<V> {
		let Some(&index) = self.index.get(key) else {
			self.misses += 1;
			return None;
		};
		self.hits += 1;
		if self.head != index {
			self.unlink(index);
			self.push_front(index);
		}
		Some(self.slot(index).value.clone())
	}

	/// Inserts (or replaces) `key` as most recently used, then evicts least recently used
	/// entries over the limits. Values bigger than the whole byte budget are not kept.
	pub fn insert(&mut self, key: K, value: V, bytes: usize) {
		if bytes > self.max_bytes {
			return;
		}
		if let Some(&index) = self.index.get(&key) {
			let slot = self.slot_mut(index);
			let old = std::mem::replace(&mut slot.bytes, bytes);
			slot.value = value;
			self.bytes = self.bytes - old + bytes;
			if self.head != index {
				self.unlink(index);
				self.push_front(index);
			}
		} else {
			let slot = Slot {
				key: key.clone(),
				value,
				bytes,
				prev: NIL,
				next: NIL,
			};
			let index = match self.free.pop() {
				Some(index) => {
					self.slots[index] = Some(slot);
					index
				}
				None => {
					self.slots.push(Some(slot));
					self.slots.len() - 1
				}
			};
			self.index.insert(key, index);
			self.bytes += bytes;
			self.push_front(index);
		}
		while (self.index.len() > self.max_entries || self.bytes > self.max_bytes) && self.tail != NIL {
			self.evict_tail();
		}
	}

	fn evict_tail(&mut self) {
		let index = self.tail;
		self.unlink(index);
		let slot = self.slots[index].take().expect("linked LRU slot is occupied");
		self.index.remove(&slot.key);
		self.bytes -= slot.bytes;
		self.free.push(index);
	}

	pub fn clear(&mut self) {
		*self = Self::new(self.max_entries, self.max_bytes);
	}

	pub fn stats(&self) -> CacheStats {
		CacheStats {
			hits: self.hits,
			misses: self.misses,
			entries: self.index.len(),
			bytes: self.bytes,
		}
	}

	/// Byte budget the entries are kept within.
	pub fn max_bytes(&self) -> usize {
		self.max_bytes
	}

	/// Asserts that the recency list, the index and the byte count agree (tests and diagnostics).
	pub fn check_links(&self) {
		let mut count = 0;
		let mut previous = NIL;
		let mut cursor = self.head;
		let mut bytes = 0;
		while cursor != NIL {
			let slot = self.slot(cursor);
			assert_eq!(slot.prev, previous);
			assert_eq!(self.index.get(&slot.key), Some(&cursor));
			bytes += slot.bytes;
			count += 1;
			previous = cursor;
			cursor = slot.next;
		}
		assert_eq!(previous, self.tail);
		assert_eq!(count, self.index.len());
		assert_eq!(bytes, self.bytes);
	}
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
	// A panic while holding the lock leaves the LRU consistent (every mutation completes before
	// anything that can panic), so a poisoned lock is still usable.
	mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn canonical_bits_merge_zeroes_and_nans() {
		assert_eq!(canonical_bits(-0.0), canonical_bits(0.0));
		assert_eq!(canonical_bits(f32::NAN), canonical_bits(-f32::NAN));
		assert_eq!(canonical_bits(f32::from_bits(0x7fc0_1234)), canonical_bits(f32::NAN));
		assert_ne!(canonical_bits(1.0), canonical_bits(-1.0));
	}

	#[test]
	fn lru_evicts_least_recently_used() {
		let mut lru: Lru<u32, u32> = Lru::new(3, 100);
		for key in 0..3 {
			lru.insert(key, key * 10, 10);
		}
		assert_eq!(lru.get(&0), Some(0));
		lru.insert(3, 30, 10);
		lru.check_links();
		assert_eq!(lru.get(&1), None, "1 was least recently used");
		assert_eq!(lru.get(&0), Some(0));
		assert_eq!(lru.get(&3), Some(30));
		// Byte budget: a 70 byte entry pushes out the oldest ones.
		lru.insert(4, 40, 70);
		lru.check_links();
		assert!(lru.stats().bytes <= 100);
		assert_eq!(lru.get(&2), None);
		assert_eq!(lru.get(&4), Some(40));
		// Too big for the whole budget: not kept, nothing evicted for it.
		let before = lru.stats().entries;
		lru.insert(5, 50, 101);
		assert_eq!(lru.stats().entries, before);
		// Replacing keeps the byte count exact.
		lru.insert(4, 41, 20);
		lru.check_links();
		assert_eq!(lru.get(&4), Some(41));
		lru.clear();
		assert_eq!(lru.stats(), CacheStats::default());
		lru.check_links();
	}
}
