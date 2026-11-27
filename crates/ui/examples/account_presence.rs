//! Offline debug check: cargo run --locked -p ui --features demo --example account_presence
fn text(shape: &egui::Shape, output: &mut String) {
	match shape {
		egui::Shape::Text(shape) => {
			output.push_str(&shape.galley.job.text);
			output.push('\n');
		}
		egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| text(shape, output)),
		_ => {}
	}
}

fn main() {
	let ctx = egui::Context::default();
	let mut state = test_support::demo_state();
	let mut view = ui::MessagingUi::default();
	view.language = ui::i18n::Language::English;
	view.reading_preferences.show_members = false;
	view.preview_account_menu(state.generation);
	// Render a synthetic connected account without a host/transport or open profile menu.
	let mut view = ui::MessagingUi::default();
	state.demo = false;
	state.gateway_connected = true;
	for language in [ui::i18n::Language::English, ui::i18n::Language::Czech] {
		view.language = language;
		for (status, key) in [
			(model::PresenceStatus::Online, "status-online"),
			(model::PresenceStatus::Idle, "status-idle"),
			(model::PresenceStatus::DoNotDisturb, "status-dnd"),
			(
				model::PresenceStatus::Invisible,
				"account-menu-status-invisible",
			),
		] {
			view.own_presence.status = status;
			let painted = render(&ctx, &mut view, &mut state);
			assert!(
				painted.lines().any(|line| line == language.text(key)),
				"{painted}"
			);
		}
		view.own_presence.custom_status = "search".into();
		let painted = render(&ctx, &mut view, &mut state);
		assert!(
			painted.lines().any(|line| line == "search"),
			"literal user content: {painted}"
		);
		view.own_presence.custom_status.clear();
	}
	println!("Account presence labels and literal custom status pass (synthetic debug check).");
}

fn render(
	ctx: &egui::Context,
	view: &mut ui::MessagingUi,
	state: &mut client_core::State,
) -> String {
	let mut painted = String::new();
	for _ in 0..3 {
		let output = ctx.run_ui(
			egui::RawInput {
				screen_rect: Some(egui::Rect::from_min_size(
					egui::Pos2::ZERO,
					egui::vec2(1000.0, 760.0),
				)),
				..Default::default()
			},
			|ui| {
				view.show(ui, state);
			},
		);
		painted.clear();
		for shape in &output.shapes {
			text(&shape.shape, &mut painted);
		}
		assert!(output.platform_output.commands.is_empty());
		output.drop_without_applying_deltas();
	}
	painted
}
