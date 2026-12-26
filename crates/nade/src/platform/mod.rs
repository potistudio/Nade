#[cfg(target_os = "macos")]
mod macos_scroll;

/// Observes native scroll phases without consuming input events. No-op off macOS.
pub fn install_scroll_observer() {
	#[cfg(target_os = "macos")]
	macos_scroll::install_scroll_observer();
}

pub fn sync_scroll_phase(state: &mut nade_timeline_panel::TimelineInteraction) {
	#[cfg(target_os = "macos")]
	{
		let bounds = state.scroll_bounds().unwrap_or_default();
		macos_scroll::set_timeline_scroll_bounds(
			bounds.x as f64,
			bounds.y as f64,
			bounds.width as f64,
			bounds.height as f64,
		);
		state.set_scroll_gesture_active(macos_scroll::scroll_gesture_active());
		state.set_scroll_input_is_momentum(macos_scroll::scroll_input_is_momentum());
	}
	#[cfg(not(target_os = "macos"))]
	let _ = state;
}
