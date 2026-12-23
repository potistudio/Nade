//! Gizmos Demo - Bezier curve editor using Iced canvas
//!
//! Demonstrates interactive bezier handle editing with pan/zoom canvas.

mod gizmos;

use gizmos::GizmosApp;
use iced::Theme;

fn main() -> iced::Result {
	tracing_subscriber::fmt()
		.with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
		.init();

	iced::application(GizmosApp::default, GizmosApp::update, GizmosApp::view)
		.theme(theme)
		.title("Demo - Gizmos")
		.window_size((800.0, 600.0))
		.run()
}

fn theme(_state: &GizmosApp) -> Theme {
	nade_constants::style::app_theme()
}
