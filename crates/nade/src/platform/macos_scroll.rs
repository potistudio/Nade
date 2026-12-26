//! macOS: observes trackpad scroll phases without consuming native input events.
//!
//! AppKit's local event monitor is the only place that exposes gesture and
//! momentum phases separately; iced's window events only carry scroll deltas.

use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::{Mutex, MutexGuard, PoisonError};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventPhase};
use objc2_foundation::{MainThreadMarker, NSPoint, NSPointInRect, NSRect, NSSize};

type ScrollHandler = RcBlock<dyn Fn(NonNull<NSEvent>) -> *mut NSEvent>;

thread_local! {
	/// Kept alive for the lifetime of the main thread; dropping the monitor
	/// stops event observation.
	static SCROLL_MONITOR: RefCell<Option<(ScrollHandler, Retained<AnyObject>)>> = const { RefCell::new(None) };
}

struct ScrollState {
	direct_gesture_active: bool,
	momentum_input: bool,
	timeline_bounds: NSRect,
	last_scroll_point: NSPoint,
}

impl ScrollState {
	const fn new() -> Self {
		Self {
			direct_gesture_active: false,
			momentum_input: false,
			timeline_bounds: NSRect::ZERO,
			last_scroll_point: NSPoint::ZERO,
		}
	}
}

static SCROLL_STATE: Mutex<ScrollState> = Mutex::new(ScrollState::new());

fn state() -> MutexGuard<'static, ScrollState> {
	SCROLL_STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn set_timeline_scroll_bounds(x: f64, y: f64, width: f64, height: f64) {
	state().timeline_bounds = NSRect::new(NSPoint::new(x, y), NSSize::new(width, height));
}

pub fn scroll_gesture_active() -> bool {
	let state = state();
	state.direct_gesture_active && NSPointInRect(state.last_scroll_point, state.timeline_bounds)
}

pub fn scroll_input_is_momentum() -> bool {
	let state = state();
	state.momentum_input && NSPointInRect(state.last_scroll_point, state.timeline_bounds)
}

/// Installs an application-wide local monitor for scroll wheel events.
///
/// The handler only observes events and returns them untouched. Calling this
/// more than once is a no-op.
#[allow(unsafe_code)]
pub fn install_scroll_observer() {
	SCROLL_MONITOR.with_borrow_mut(|slot| {
		if slot.is_some() {
			return;
		}
		let handler: ScrollHandler = RcBlock::new(|event: NonNull<NSEvent>| {
			// SAFETY: AppKit passes a valid NSEvent for the duration of this call.
			let event_ref = unsafe { event.as_ref() };
			observe(event_ref);
			event.as_ptr()
		});
		// SAFETY: The mask and block signature match the AppKit method; AppKit
		// copies the block for the lifetime of the monitor.
		let monitor =
			unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::ScrollWheel, &handler) };
		if let Some(monitor) = monitor {
			*slot = Some((handler, monitor));
		}
	});
}

fn observe(event: &NSEvent) {
	let Some(mtm) = MainThreadMarker::new() else {
		return;
	};
	let Some(window) = event.window(mtm) else {
		return;
	};
	let Some(view) = window.contentView() else {
		return;
	};
	let mut point = view.convertPoint_fromView(event.locationInWindow(), None);
	let bounds = view.bounds();
	point.x -= bounds.origin.x;
	point.y = if view.isFlipped() {
		point.y - bounds.origin.y
	} else {
		bounds.origin.y + bounds.size.height - point.y
	};
	let momentum_input = event.momentumPhase() != NSEventPhase::None;
	let phase = event.phase();
	let mut state = state();
	state.last_scroll_point = point;
	state.momentum_input = momentum_input;
	if momentum_input {
		state.direct_gesture_active = false;
	} else if phase
		.intersects(NSEventPhase::MayBegin | NSEventPhase::Began | NSEventPhase::Changed | NSEventPhase::Stationary)
	{
		state.direct_gesture_active = true;
	} else if phase.intersects(NSEventPhase::Ended | NSEventPhase::Cancelled) {
		state.direct_gesture_active = false;
	}
}
