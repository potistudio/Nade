mod font;
mod glyph_engine;

#[derive(Default)]
struct FontPlaygroundApp {
	playground_widget: font::FontPlaygroundWidget,
}

impl eframe::App for FontPlaygroundApp {
	fn ui(&mut self, ui: &mut eframe::egui::Ui, _frame: &mut eframe::Frame) {
		// ==== [BEGIN] Custom font ============================================
		let mut fonts = egui::FontDefinitions::default();
		let font_data = egui::FontData::from_static(include_bytes!("../../../assets/fonts/Rubik/Rubik_regular.ttf"));

		fonts.font_data.insert("rubik".to_string(), font_data.into());

		fonts
			.families
			.entry(egui::FontFamily::Proportional)
			.or_default()
			.insert(0, "rubik".to_string());

		ui.ctx().set_fonts(fonts);
		// ==== [END] Custom font ==============================================

		eframe::egui::CentralPanel::default()
			.frame(egui::Frame::default().inner_margin(0))
			.show(ui, |ui| {
				self.playground_widget.ui(ui);
			});
	}
}

fn main() -> eframe::Result<()> {
	let filter = tracing_subscriber::EnvFilter::try_from_default_env()
		.unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug"));
	tracing_subscriber::fmt().with_env_filter(filter).init();

	let options = eframe::NativeOptions { ..Default::default() };

	tracing::debug!("Print localized strings from the font:");
	glyph_engine::print_localized_strings("./assets/fonts/Rubik/Rubik_regular.ttf");

	eframe::run_native(
		"Demo - Font",
		options,
		Box::new(|_cc| Ok(Box::new(FontPlaygroundApp::default()))),
	)?;

	Ok(())
}
