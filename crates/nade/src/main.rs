//! # Nade - Entry Point

mod app;
#[cfg(debug_assertions)]
mod devtools;
mod history;
mod inline_text;
mod message;
mod panel_content;
mod panels;
mod platform;
mod services;
mod shell;
mod theme;
mod widgets;
mod workspace;

use app::App;
use tracing_subscriber::EnvFilter;

// `Nade` is this crate, named after its binary; the others are the libraries.
#[cfg(debug_assertions)]
const DEFAULT_LOG_FILTER: &str = "Nade=debug,nade=debug,nade_audio=debug,nade_encoder=debug,nade_engine=debug,nade_media=debug,nade_timeline_panel=debug,nade_typography=debug";

#[cfg(not(debug_assertions))]
const DEFAULT_LOG_FILTER: &str = "Nade=info,nade=info,nade_audio=info,nade_encoder=info,nade_engine=info,nade_media=info,nade_timeline_panel=info,nade_typography=info";

const INTER_FONT: &[u8] = include_bytes!("../../../assets/fonts/Inter/Inter_regular.otf");
const JETBRAINS_MONO_FONT: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono/JetBrainsMono-Regular.ttf");
const DEFAULT_FONT: iced::Font = iced::Font::with_name("Inter");

/// Window icon (PNG). Embedded so that the binary does not depend on the
/// build machine's source tree at run time.
const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/icons/x1024.png");

/// Decodes [`APP_ICON_PNG`] into a window icon. Returns `None` and logs a
/// warning when decoding fails.
fn load_app_icon() -> Option<iced::window::Icon> {
	let image = match image::load_from_memory_with_format(APP_ICON_PNG, image::ImageFormat::Png) {
		Ok(image) => image.into_rgba8(),
		Err(error) => {
			tracing::warn!("failed to decode the app icon: {error}");
			return None;
		}
	};
	let (width, height) = image.dimensions();

	iced::window::icon::from_rgba(image.into_raw(), width, height)
		.inspect_err(|error| tracing::warn!("invalid app icon: {error}"))
		.ok()
}

fn main() -> iced::Result {
	// Enable logging with a default filter. (The filter will be switched by build profile.)
	let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER));
	tracing_subscriber::fmt().with_env_filter(filter).init();

	// Save a picture of the interface instead of opening a window.
	#[cfg(debug_assertions)]
	if let Some(capture) = devtools::Capture::from_env() {
		if !capture.run() {
			std::process::exit(1);
		}
		return Ok(());
	}

	// Observe scroll phases without consuming native input events.
	platform::install_scroll_observer();

	let window_settings = iced::window::Settings {
		icon: load_app_icon(),
		size: iced::Size::new(nade_constants::WINDOW_WIDTH, nade_constants::WINDOW_HEIGHT),
		min_size: Some(iced::Size::new(960.0, 600.0)),
		// 透明タイトルバー + フルサイズコンテンツで、ツールバーと地続きの一枚窓にする
		#[cfg(target_os = "macos")]
		platform_specific: iced::window::settings::PlatformSpecific {
			title_hidden: true,
			titlebar_transparent: true,
			fullsize_content_view: true,
		},
		..Default::default()
	};

	iced::application(App::new, App::update, App::view)
		.settings(iced::Settings {
			// Disable vsync to avoid input latency.
			vsync: false,
			..Default::default()
		})
		.subscription(App::subscription)
		.theme(nade_constants::style::app_theme())
		.font(INTER_FONT)
		.font(JETBRAINS_MONO_FONT)
		.default_font(DEFAULT_FONT)
		.title("Nade")
		.window(window_settings)
		// CloseRequested をアプリ側で受け取り、バックグラウンドスレッドを
		// 止めてから iced::exit() する（true だと購読より先に閉じられハングする）
		.exit_on_close_request(false)
		.run()
}
