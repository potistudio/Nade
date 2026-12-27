//! Runs the app without a window, for tests and `NADE_SCREENSHOT`.
//!
//! [`Headless`] stands in for the iced runtime: events go to the widgets and
//! then to [`on_window_event`](super::events::on_window_event), the messages that come out go to
//! [`App::update`], and the tasks and rendered frames that causes are waited
//! for before the next step. Time only passes in [`Headless::advance`].
//!
//! [`App::subscription`] is the one part left out: this does by hand what it
//! listens to, except watching footage folders.

#[cfg(test)]
mod input;
#[cfg(test)]
mod tests;

use std::sync::Once;
use std::time::Duration;

use iced::advanced::renderer::{Headless as _, Style};
use iced::advanced::widget::operation::Outcome;
use iced::event::Status;
use iced::futures::StreamExt;
use iced::futures::stream::{BoxStream, SelectAll};
use iced::theme::Base;
use iced::{Event, Size, Task, mouse, window};
use iced_runtime::user_interface::{Cache, UserInterface};
use iced_runtime::{Action, clipboard, task};
use nade_core::FrameData;

use super::App;
use crate::message::Message;
use crate::services::host::Host;

/// Time between two ticks, as in [`App::subscription`].
const TICK: Duration = Duration::from_millis(16);
/// Wait for work on other threads before giving up on it.
const PATIENCE: Duration = Duration::from_secs(60);
/// Redraws in a row that may each change the app before the rest is left for
/// the next event (a widget reporting something new every time).
const MAX_REDRAWS: usize = 4;
/// Physical pixels per logical one in [`Headless::draw`].
const SCALE: f32 = 2.0;

/// The app and what surrounds it, waiting for the next event.
pub(crate) struct Headless {
	app: App,
	runtime: tokio::runtime::Runtime,
	tasks: SelectAll<BoxStream<'static, Action<Message>>>,
	renderer: iced::Renderer,
	/// Widget state kept between events.
	cache: Cache,
	window: window::Id,
	size: Size,
	cursor: mouse::Cursor,
	clipboard: Clipboard,
	/// The app asked to quit.
	closed: bool,
}

impl Headless {
	/// Starts the app, drawing its interface with `backend` (`tiny-skia` needs
	/// no GPU but leaves the viewer's picture out; `None` takes the best one).
	pub(crate) fn start(backend: Option<&str>) -> Self {
		load_fonts();
		let runtime = tokio::runtime::Builder::new_current_thread()
			.enable_time()
			.build()
			.expect("failed to start the async runtime");
		let renderer = runtime
			.block_on(iced::Renderer::new(
				crate::DEFAULT_FONT,
				iced::Settings::default().default_text_size,
				backend,
			))
			.expect("no renderer for the interface");
		let (app, task) = {
			let _context = runtime.enter();
			App::with_host(Host::headless())
		};

		let mut headless = Self {
			app,
			runtime,
			tasks: SelectAll::new(),
			renderer,
			cache: Cache::default(),
			window: window::Id::unique(),
			size: Size::new(nade_constants::WINDOW_WIDTH, nade_constants::WINDOW_HEIGHT),
			cursor: mouse::Cursor::Unavailable,
			clipboard: Clipboard::default(),
			closed: false,
		};
		headless.spawn(task);
		headless.settle();
		headless
	}

	/// Handles `message` and everything that follows from it.
	pub(crate) fn send(&mut self, message: Message) {
		self.update(message);
		self.settle();
	}

	/// Lets `duration` pass, ticking like a window would.
	pub(crate) fn advance(&mut self, duration: Duration) {
		let end = self.app.host.clock.now() + duration;
		loop {
			let left = end.saturating_duration_since(self.app.host.clock.now());
			if left.is_zero() {
				break;
			}
			self.app.host.clock.advance(left.min(TICK));
			self.tick();
		}
		// パネルのメニューの開閉は実時間で動く
		while self.app.panel_system.is_animating() {
			std::thread::sleep(Duration::from_millis(5));
			self.tick();
		}
	}

	/// Waits until a running export is over.
	pub(crate) fn finish_export(&mut self) {
		while self.app.export.is_some() {
			std::thread::sleep(Duration::from_millis(5));
			self.tick();
		}
	}

	/// Draws the interface as RGBA pixels, with their size.
	pub(crate) fn draw(&mut self) -> (Size<u32>, Vec<u8>) {
		let theme = nade_constants::style::app_theme();
		let base = theme.base();
		let mut interface = UserInterface::build(
			self.app.view(),
			self.size,
			std::mem::take(&mut self.cache),
			&mut self.renderer,
		);
		let style = Style {
			text_color: base.text_color,
		};
		interface.draw(&mut self.renderer, &theme, &style, self.cursor);
		self.cache = interface.into_cache();

		let size = Size::new(
			(self.size.width * SCALE).round() as u32,
			(self.size.height * SCALE).round() as u32,
		);
		(size, self.renderer.screenshot(size, SCALE, base.background_color))
	}

	fn tick(&mut self) {
		if self.app.needs_tick() {
			self.send(Message::Tick);
		}
	}

	fn update(&mut self, message: Message) {
		let task = {
			// タイマーなどは作るときにランタイムを要する
			let _context = self.runtime.enter();
			self.app.update(message)
		};
		self.spawn(task);
	}

	fn spawn(&mut self, task: Task<Message>) {
		if let Some(actions) = task::into_stream(task) {
			self.tasks.push(actions);
		}
	}

	/// Passes `event` to the widgets and their messages to the app. Returns
	/// also whether there were any.
	fn deliver(&mut self, event: Event) -> (Status, bool) {
		let mut messages = Vec::new();
		let mut interface = UserInterface::build(
			self.app.view(),
			self.size,
			std::mem::take(&mut self.cache),
			&mut self.renderer,
		);
		let (_, statuses) = interface.update(
			&[event],
			self.cursor,
			&mut self.renderer,
			&mut self.clipboard,
			&mut messages,
		);
		self.cache = interface.into_cache();

		let changed = !messages.is_empty();
		for message in messages {
			self.update(message);
		}
		(statuses.first().copied().unwrap_or(Status::Ignored), changed)
	}

	/// Waits until nothing is left to do before the next event or tick.
	fn settle(&mut self) {
		for _ in 0..MAX_REDRAWS {
			self.finish_work();
			let redraw = window::Event::RedrawRequested(self.app.host.clock.now());
			if !self.deliver(Event::Window(redraw)).1 {
				break;
			}
		}
		self.finish_work();
	}

	/// Waits for running tasks and requested frames, and for what they cause.
	fn finish_work(&mut self) {
		loop {
			while let Some(action) = self.next_action() {
				self.perform(action);
			}
			if self.app.frames_pending == 0 {
				break;
			}
			let frame = self.next_frame();
			self.update(Message::RenderCompleted(frame));
		}
	}

	fn next_action(&mut self) -> Option<Action<Message>> {
		let next = self.tasks.next();
		self.runtime
			.block_on(async { tokio::time::timeout(PATIENCE, next).await })
			.expect("a task does not finish")
	}

	fn next_frame(&self) -> FrameData {
		let frames = self.app.render_rx.lock().unwrap();
		frames.recv_timeout(PATIENCE).expect("a frame does not finish")
	}

	/// Does what the iced runtime would for a task.
	fn perform(&mut self, action: Action<Message>) {
		match action {
			Action::Output(message) => self.update(message),
			Action::Widget(operation) => {
				let mut interface = UserInterface::build(
					self.app.view(),
					self.size,
					std::mem::take(&mut self.cache),
					&mut self.renderer,
				);
				let mut next = Some(operation);
				while let Some(mut operation) = next.take() {
					interface.operate(&self.renderer, operation.as_mut());
					if let Outcome::Chain(following) = operation.finish() {
						next = Some(following);
					}
				}
				self.cache = interface.into_cache();
			}
			Action::Clipboard(clipboard::Action::Read { channel, .. }) => {
				let _ = channel.send(self.clipboard.0.clone());
			}
			Action::Clipboard(clipboard::Action::Write { contents, .. }) => self.clipboard.0 = Some(contents),
			Action::Window(
				iced_runtime::window::Action::GetLatest(channel) | iced_runtime::window::Action::GetOldest(channel),
			) => {
				let _ = channel.send(Some(self.window));
			}
			Action::Window(iced_runtime::window::Action::GetSize(_, channel)) => {
				let _ = channel.send(self.size);
			}
			Action::Exit => self.closed = true,
			// 動かす・最大化するウィンドウは無い
			_ => {}
		}
	}
}

/// Loads the fonts the interface is laid out with, as `main` does for a window.
fn load_fonts() {
	static LOADED: Once = Once::new();
	LOADED.call_once(|| {
		let mut fonts = iced::advanced::graphics::text::font_system().write().unwrap();
		fonts.load_font(crate::INTER_FONT.into());
		fonts.load_font(crate::JETBRAINS_MONO_FONT.into());
	});
}

/// A clipboard of its own, so the system's is left alone.
#[derive(Default)]
struct Clipboard(Option<String>);

impl iced::advanced::Clipboard for Clipboard {
	fn read(&self, _kind: iced::advanced::clipboard::Kind) -> Option<String> {
		self.0.clone()
	}

	fn write(&mut self, _kind: iced::advanced::clipboard::Kind, contents: String) {
		self.0 = Some(contents);
	}
}
