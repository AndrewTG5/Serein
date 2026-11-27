//! Offline check: cargo run --locked -p serein --example scrolling_preferences
use eframe::egui;
use model::ReadingPreferences;

fn main() {
	let store = local_store::LocalStore::open(std::path::Path::new(":memory:")).unwrap();
	for smooth_scrolling in [false, true] {
		for (scroll_speed_percent, trackpad_scroll_speed_percent) in
			[(25, 25), (100, 100), (200, 350), (300, 500)]
		{
			let preferences = ReadingPreferences {
				smooth_scrolling,
				scroll_speed_percent,
				trackpad_scroll_speed_percent,
				..Default::default()
			};
			store.save_reading_preferences(preferences).unwrap();
			assert_eq!(store.reading_preferences().unwrap(), preferences);
			for unit in [egui::MouseWheelUnit::Point, egui::MouseWheelUnit::Line] {
				let ctx = egui::Context::default();
				ui::design::apply(&ctx);
				for frame in 0..2 {
					ctx.run_ui(
						egui::RawInput {
							time: Some(f64::from(frame) / 60.0),
							events: if frame == 0 {
								vec![egui::Event::MouseWheel {
									unit,
									delta: egui::vec2(0.0, -10.0),
									phase: egui::TouchPhase::Move,
									source: egui::MouseWheelSource::Unknown,
									modifiers: egui::Modifiers::NONE,
								}]
							} else {
								vec![]
							},
							..Default::default()
						},
						|ui| {
							ui::scroll::apply_preferences(&ctx, preferences);
							let actual = ui.input(|input| input.smooth_scroll_delta().y);
							if unit == egui::MouseWheelUnit::Point {
								let expected = if frame == 0 {
									-10.0
										* ui::scroll::TRACKPAD_BASE_SCALE
										* (f32::from(trackpad_scroll_speed_percent) / 100.0)
								} else {
									0.0
								};
								assert_eq!(actual, expected);
							} else if !smooth_scrolling {
								let expected = if frame == 0 {
									-1200.0 * (f32::from(scroll_speed_percent) / 100.0)
								} else {
									0.0
								};
								assert_eq!(actual, expected);
							} else if frame == 0 {
								assert!(actual < 0.0);
							}
						},
					)
					.drop_without_applying_deltas();
				}
			}
		}
	}
	for scroll_speed_percent in [0, 24, 301, u16::MAX] {
		assert!(
			store
				.save_reading_preferences(ReadingPreferences {
					scroll_speed_percent,
					..Default::default()
				})
				.is_err()
		);
	}
	for trackpad_scroll_speed_percent in [0, 24, 501, u16::MAX] {
		assert!(
			store
				.save_reading_preferences(ReadingPreferences {
					trackpad_scroll_speed_percent,
					..Default::default()
				})
				.is_err()
		);
	}
	store
		.save_reading_preferences(ReadingPreferences::default())
		.unwrap();
	assert_eq!(
		store.reading_preferences().unwrap(),
		ReadingPreferences::default()
	);
}
