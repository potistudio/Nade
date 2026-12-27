//! The whole app at work, from input to project, picture and files.

use std::path::PathBuf;
use std::time::Duration;

use iced::keyboard::Modifiers;
use iced::keyboard::key::Named;
use iced::mouse::Button;
use nade_core::FrameImage;
use nade_domain::Instance;

use super::Headless;
use super::input::start;
use crate::message::{Message, ShellMessage};
use crate::workspace::Workspace;

/// Names of the layers in the shown composition.
fn layers(headless: &Headless) -> Vec<String> {
	let app = &headless.app;
	let shown = app.active_composition.and_then(|id| app.project.composition(&id));
	shown
		.map(|composition| {
			composition
				.all_objects()
				.map(|layer| layer.name().to_string())
				.collect()
		})
		.unwrap_or_default()
}

/// Name of the layer the Inspector edits.
fn selected(headless: &Headless) -> Option<String> {
	let app = &headless.app;
	let composition = app.project.composition(&app.active_composition?)?;
	composition
		.get(app.selected_instance()?)
		.map(|layer: &Instance| layer.name().to_string())
}

fn time(headless: &Headless) -> f32 {
	headless.app.current_model.preview.time
}

/// RGBA bytes of the preview.
fn preview(headless: &Headless) -> Vec<u8> {
	match &headless
		.app
		.current_model
		.preview
		.frame
		.as_ref()
		.expect("a frame")
		.image
	{
		FrameImage::Pixels(pixels) => pixels.to_vec(),
		FrameImage::Texture(_) => panic!("rendered on a GPU"),
	}
}

/// An empty folder for the files of one test.
fn folder(name: &str) -> PathBuf {
	let folder = std::env::temp_dir().join(format!("nade-headless-{name}-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&folder);
	std::fs::create_dir_all(&folder).unwrap();
	folder
}

#[test]
fn layers_are_selected_edited_and_undone() {
	let (mut headless, _turn) = start();
	let before = layers(&headless);
	assert!(before.contains(&"Badge".to_string()));

	headless.click_text("Badge");
	assert_eq!(selected(&headless).as_deref(), Some("Badge"));

	headless.key(Named::Delete, Modifiers::empty());
	assert!(!layers(&headless).contains(&"Badge".to_string()));
	assert!(headless.find_text("Badge").is_none());

	headless.command("z");
	assert_eq!(layers(&headless), before);
	assert!(headless.find_text("Badge").is_some());
}

#[test]
fn edits_reach_the_preview() {
	let (mut headless, _turn) = start();
	let before = preview(&headless);
	headless.command("y");
	assert_eq!(selected(&headless).as_deref(), Some("Solid"));
	assert_ne!(preview(&headless), before);
	headless.command("z");
	assert_eq!(preview(&headless), before);
}

#[test]
fn playback_follows_the_clock() {
	let (mut headless, _turn) = start();
	headless.key(Named::Space, Modifiers::empty());
	headless.advance(Duration::from_millis(1500));
	assert!((time(&headless) - 1.5).abs() < 1e-3, "{}", time(&headless));

	headless.key(Named::Space, Modifiers::empty());
	headless.advance(Duration::from_millis(500));
	assert!((time(&headless) - 1.5).abs() < 1e-3, "{}", time(&headless));
}

#[test]
fn a_project_is_saved_and_opened_again() {
	let (mut headless, _turn) = start();
	let folder = folder("project");
	headless.click_text("Badge");
	headless.key(Named::Delete, Modifiers::empty());
	let saved = layers(&headless);

	// 拡張子は補われる
	headless.app.host.dialogs.answer(vec![folder.join("Short")]);
	headless.command("s");
	assert_eq!(headless.app.project.name(), "Short");

	headless.command("y");
	assert_ne!(layers(&headless), saved);
	headless.app.host.dialogs.answer(vec![folder.join("Short.nade")]);
	headless.command("o");
	assert_eq!(layers(&headless), saved);

	std::fs::remove_dir_all(folder).unwrap();
}

/// A dialog nobody prepared an answer for counts as cancelled.
#[test]
fn cancelled_dialogs_change_nothing() {
	let (mut headless, _turn) = start();
	let before = layers(&headless);
	for key in ["s", "o", "i", "m"] {
		headless.command(key);
	}
	assert_eq!(layers(&headless), before);
	assert!(headless.app.project.path().is_none());
	assert!(headless.app.export.is_none());
}

#[test]
fn dropped_frames_become_one_asset() {
	let (mut headless, _turn) = start();
	let folder = folder("drop");
	let frames: Vec<_> = (1..=3)
		.map(|frame| folder.join(format!("shot_{frame:04}.png")))
		.collect();
	for frame in &frames {
		image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
			.save(frame)
			.unwrap();
	}
	let before = headless.app.project.assets().len();
	headless.drop_files(frames);
	assert_eq!(headless.app.project.assets().len(), before + 1);
	assert!(headless.app.asset_browser.importing.is_empty());

	std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn right_click_opens_the_context_menu() {
	let (mut headless, _turn) = start();
	let layer = headless.find_text("Badge").unwrap();
	headless.move_to(layer);
	headless.press_button(Button::Right);
	headless.release_button(Button::Right);
	assert!(headless.app.menu.is_some());
	assert_eq!(selected(&headless).as_deref(), Some("Badge"));

	headless.key(Named::Escape, Modifiers::empty());
	assert!(headless.app.menu.is_none());
}

#[test]
fn every_workspace_is_drawn() {
	let (mut headless, _turn) = start();
	let mut pictures = Vec::new();
	for workspace in Workspace::ALL {
		headless.send(Message::Shell(ShellMessage::SelectWorkspace(workspace)));
		let (size, pixels) = headless.draw();
		assert_eq!(pixels.len(), size.width as usize * size.height as usize * 4);
		pictures.push(pixels);
	}
	assert!(pictures[0] != pictures[1] && pictures[1] != pictures[2]);
}

#[test]
fn closing_the_window_quits() {
	let (mut headless, _turn) = start();
	assert!(!headless.closed);
	headless.send(Message::CloseRequested(iced::window::Id::unique()));
	assert!(headless.closed);
}
