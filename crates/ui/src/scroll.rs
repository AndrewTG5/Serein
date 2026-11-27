use crate::design;
use egui::{AsIdSalt, IdSalt, Pos2, Rect, ScrollArea, Shape, Stroke, pos2};

/// Base multiplier normalizing Wayland compositor trackpad points to mouse-wheel scale.
pub const TRACKPAD_BASE_SCALE: f32 = if cfg!(target_os = "linux") { 4.0 } else { 1.0 };

const SCROLL_STATE_KEY: &str = "serein-scroll-state";
const COAST_TAU: f32 = 0.28;
const COAST_MIN_LAUNCH_SPEED: f32 = 160.0;
const COAST_STOP_SPEED: f32 = 20.0;
const COAST_MAX_SPEED: f32 = 18_000.0;
const COAST_STALE_SECS: f64 = 0.08;

#[derive(Clone, Copy)]
struct ScrollState {
	wheel_pending: egui::Vec2,
	trackpad_velocity: egui::Vec2,
	last_trackpad_time: f64,
	coast_velocity: egui::Vec2,
}

impl Default for ScrollState {
	fn default() -> Self {
		Self {
			wheel_pending: egui::Vec2::ZERO,
			trackpad_velocity: egui::Vec2::ZERO,
			last_trackpad_time: f64::NEG_INFINITY,
			coast_velocity: egui::Vec2::ZERO,
		}
	}
}

fn clamp_vec_len(v: egui::Vec2, max: f32) -> egui::Vec2 {
	let len = v.length();
	if len > max && len > 0.0 {
		v * (max / len)
	} else {
		v
	}
}

/// Immediately stops any active trackpad inertial coasting (e.g. when a zoom control consumes the delta).
pub(crate) fn cancel_inertia(ctx: &egui::Context) {
	let id = egui::Id::unique(SCROLL_STATE_KEY);
	ctx.data_mut(|data| {
		if let Some(mut state) = data.get_temp::<ScrollState>(id) {
			state.trackpad_velocity = egui::Vec2::ZERO;
			state.coast_velocity = egui::Vec2::ZERO;
			data.insert_temp(id, state);
		}
	});
}

/// Apply once before rendering the app's scroll areas. Zoom gestures remain unchanged.
///
/// Mouse wheel events (`Line`/`Page`) and Wayland trackpad events (`Point`) are processed
/// separately: mouse wheels use `scroll_speed_percent` with optional smoothing, while trackpads
/// track 1:1 with zero added lag (preserving `Start`/`End` frame deltas) and launch client-side
/// inertial coasting on flick release when `smooth_scrolling` is enabled.
pub fn apply_preferences(ctx: &egui::Context, preferences: model::ReadingPreferences) {
	if !preferences.is_valid() {
		return;
	}
	let options = ctx.options(|options| options.input_options);
	let id = egui::Id::unique(SCROLL_STATE_KEY);
	let mut state = ctx
		.data_mut(|data| data.get_temp::<ScrollState>(id))
		.unwrap_or_default();
	let mut request_repaint = false;

	ctx.input_mut(|input| {
		let now = input.time;
		let dt = input.stable_dt.clamp(1.0 / 240.0, 0.05);
		let page_height = input.viewport_rect().height();

		let mut wheel_raw = egui::Vec2::ZERO;
		let mut trackpad_raw = egui::Vec2::ZERO;
		let mut saw_trackpad_active = false;
		let mut saw_trackpad_end = false;
		let mut saw_trackpad_cancel = false;

		for event in &input.raw.events {
			let egui::Event::MouseWheel {
				unit,
				delta,
				phase,
				modifiers,
				..
			} = event
			else {
				continue;
			};
			if modifiers.matches_any(options.zoom_modifier) {
				continue;
			}
			let mut adjusted = match unit {
				egui::MouseWheelUnit::Point => *delta,
				egui::MouseWheelUnit::Line => options.line_scroll_speed * *delta,
				egui::MouseWheelUnit::Page => page_height * *delta,
			};
			let horizontal = modifiers.matches_any(options.horizontal_scroll_modifier);
			let vertical = modifiers.matches_any(options.vertical_scroll_modifier);
			if horizontal && !vertical {
				adjusted = egui::vec2(adjusted.x + adjusted.y, 0.0);
			} else if !horizontal && vertical {
				adjusted = egui::vec2(0.0, adjusted.x + adjusted.y);
			}

			match unit {
				egui::MouseWheelUnit::Point => match phase {
					egui::TouchPhase::Start | egui::TouchPhase::Move => {
						saw_trackpad_active = true;
						trackpad_raw += adjusted;
					}
					egui::TouchPhase::End => {
						saw_trackpad_end = true;
						trackpad_raw += adjusted;
					}
					egui::TouchPhase::Cancel => {
						saw_trackpad_cancel = true;
					}
				},
				egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page => {
					if matches!(phase, egui::TouchPhase::Start | egui::TouchPhase::Move) {
						wheel_raw += adjusted;
					}
				}
			}
		}

		let wheel_scale = f32::from(preferences.scroll_speed_percent) / 100.0;
		let wheel_scaled = wheel_raw * wheel_scale;
		let wheel_out = if !preferences.smooth_scrolling {
			state.wheel_pending = egui::Vec2::ZERO;
			wheel_scaled
		} else {
			state.wheel_pending += wheel_scaled;
			let t = egui::emath::exponential_smooth_factor(0.90, 0.1, dt);
			let mut out = egui::Vec2::ZERO;
			for d in 0..2 {
				if state.wheel_pending[d].abs() < 1.0 {
					out[d] = state.wheel_pending[d];
					state.wheel_pending[d] = 0.0;
				} else {
					let applied = t * state.wheel_pending[d];
					out[d] = applied;
					state.wheel_pending[d] -= applied;
				}
			}
			if state.wheel_pending != egui::Vec2::ZERO {
				request_repaint = true;
			}
			out
		};

		let trackpad_scale =
			TRACKPAD_BASE_SCALE * (f32::from(preferences.trackpad_scroll_speed_percent) / 100.0);
		let trackpad_scaled = trackpad_raw * trackpad_scale;
		let interrupt = !input.focused
			|| input.pointer.any_pressed()
			|| input.key_pressed(egui::Key::Escape)
			|| wheel_raw != egui::Vec2::ZERO
			|| input.zoom_delta() != 1.0
			|| !preferences.smooth_scrolling
			|| saw_trackpad_cancel;
		if interrupt {
			state.coast_velocity = egui::Vec2::ZERO;
			if saw_trackpad_cancel || !preferences.smooth_scrolling {
				state.trackpad_velocity = egui::Vec2::ZERO;
			}
		}

		let mut trackpad_out = egui::Vec2::ZERO;
		if saw_trackpad_active {
			state.coast_velocity = egui::Vec2::ZERO;
			trackpad_out += trackpad_scaled;
			if trackpad_scaled != egui::Vec2::ZERO {
				let elapsed = now - state.last_trackpad_time;
				let sample_dt = if elapsed > 0.0 && elapsed <= COAST_STALE_SECS {
					(elapsed as f32).clamp(1.0 / 240.0, 0.05)
				} else {
					state.trackpad_velocity = egui::Vec2::ZERO;
					dt
				};
				let instant = clamp_vec_len(trackpad_scaled / sample_dt, COAST_MAX_SPEED);
				state.trackpad_velocity = if state.trackpad_velocity == egui::Vec2::ZERO {
					instant
				} else {
					state.trackpad_velocity * 0.45 + instant * 0.55
				};
				state.last_trackpad_time = now;
			}
		}
		if saw_trackpad_end {
			if !saw_trackpad_active && trackpad_scaled != egui::Vec2::ZERO {
				trackpad_out += trackpad_scaled;
			}
			if preferences.smooth_scrolling
				&& !interrupt
				&& (now - state.last_trackpad_time) <= COAST_STALE_SECS
				&& state.trackpad_velocity.length() >= COAST_MIN_LAUNCH_SPEED
			{
				state.coast_velocity = clamp_vec_len(state.trackpad_velocity, COAST_MAX_SPEED);
				request_repaint = true;
			}
			state.trackpad_velocity = egui::Vec2::ZERO;
		} else if !saw_trackpad_active && state.coast_velocity != egui::Vec2::ZERO {
			let decay = (-dt / COAST_TAU).exp();
			trackpad_out += state.coast_velocity * COAST_TAU * (1.0 - decay);
			state.coast_velocity *= decay;
			if state.coast_velocity.length() < COAST_STOP_SPEED {
				state.coast_velocity = egui::Vec2::ZERO;
			} else {
				request_repaint = true;
			}
		}

		input.smooth_scroll_delta = wheel_out + trackpad_out;
	});

	ctx.data_mut(|data| data.insert_temp(id, state));
	if request_repaint {
		ctx.request_repaint();
	}
}
/// Chromium / Discord default: 3 wheel lines times 40 px. winit reports one notch as `LineDelta` 1.0.
pub const DISCORD_LINE_SCROLL_SPEED: f32 = 120.0;

/// Chromium's middle-click autoscroll shape (`autoscroll_controller.cc`): a dead zone, then
/// the full distance from the origin raised to a power. The dead zone is a gate, not subtracted.
pub const DEAD_ZONE: f32 = 15.0;
const CURVE: f32 = 2.2;
const GAIN: f32 = 0.11;
const CEILING: f32 = 48_000.0;

/// The middle button over one frame, delivered outside egui's pointer state.
///
/// egui starts a text selection on `any_pressed()` while a selectable label is hovered, and
/// keeps extending it while any button is down. Middle counts. The window layer never gives
/// egui the button; it arrives here instead.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Middle {
	/// Position of the frame's first press, if it pressed.
	pub pressed: Option<Pos2>,
	/// Down at the end of the frame.
	pub down: bool,
}

/// Mouse 4 / mouse 5 edge presses for this frame, delivered outside egui's pointer state.
///
/// Label selection uses `any_pressed()`, so these buttons must not enter egui.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct SidePress {
	pub back: bool,
	pub forward: bool,
}

#[derive(Clone, Copy, Default)]
enum Drive {
	#[default]
	Idle,
	Driving {
		aim: Aim,
		hold: Hold,
	},
}

#[derive(Clone, Copy)]
struct Aim {
	origin: Pos2,
	cursor: Pos2,
	target: egui::Id,
}

#[derive(Clone, Copy)]
enum Hold {
	Button { wandered: bool },
	Latched,
}

#[derive(Default)]
pub struct Session {
	drive: Drive,
	middle: Middle,
	frame: Option<u64>,
	bound: bool,
	last_offset: Option<(egui::Id, f32)>,
	ignore_press: bool,
}

/// Scroll speed in points per second for a cursor `offset` points from the drive origin.
/// Signed like `offset`. Dead zone is a gate, not subtracted.
pub fn speed(offset: f32) -> f32 {
	let distance = offset.abs();
	if distance <= DEAD_ZONE {
		return 0.0;
	}
	offset.signum() * (GAIN * distance.powf(CURVE)).min(CEILING)
}

impl Session {
	/// Feed the frame's middle button before any `bind`/`attach`. Never fed means never pressed.
	pub fn middle(&mut self, middle: Middle) {
		self.middle = middle;
	}

	/// True while a drive needs the cursor position, including outside the window.
	pub fn tracking(&self) -> bool {
		matches!(self.drive, Drive::Driving { .. })
	}

	pub fn holding(&self) -> bool {
		!matches!(self.drive, Drive::Idle)
	}

	pub fn bind(&mut self, ui: &egui::Ui, target: egui::Id, area: Rect) -> f32 {
		let frame = ui.ctx().cumulative_frame_nr();
		if self.frame != Some(frame) {
			self.frame = Some(frame);
			self.bound = false;
			self.ignore_press = self.step(ui);
		}
		if !self.ignore_press {
			self.try_start(ui, target, area);
		}
		match self.drive {
			Drive::Driving { aim, .. } if aim.target == target => {
				self.bound = true;
				let dt = ui.input(|input| input.stable_dt).min(0.05);
				-speed(aim.cursor.y - aim.origin.y) * dt
			}
			_ => 0.0,
		}
	}

	pub fn attach(
		&mut self,
		ui: &egui::Ui,
		salt: impl AsIdSalt + Copy,
		builder: ScrollArea,
	) -> ScrollArea {
		let builder = builder.id_salt(salt);
		let target = ui.make_persistent_id(IdSalt::new(salt));
		let area = ui.available_rect_before_wrap().intersect(ui.clip_rect());
		let delta = self.bind(ui, target, area);
		if delta == 0.0 {
			if !self.holding() {
				self.last_offset = None;
			}
			return builder;
		}
		let Some(state) = egui::scroll_area::State::load(ui.ctx(), target) else {
			return builder;
		};
		let next = (state.clamped_offset().y - delta).max(0.0);
		if (next - state.clamped_offset().y).abs() < f32::EPSILON {
			return builder;
		}
		if let Some((id, last)) = self.last_offset
			&& id == target
			&& clamped_away(last, state.clamped_offset().y, next)
		{
			return builder;
		}
		self.last_offset = Some((target, next));
		ui.ctx().request_repaint();
		builder.vertical_scroll_offset(next)
	}

	pub fn paint(&self, ctx: &egui::Context) {
		let origin = match self.drive {
			Drive::Driving { aim, .. } => aim.origin,
			Drive::Idle => return,
		};
		let colors = design::palette_for(ctx);
		let painter = ctx.layer_painter(egui::LayerId::new(
			egui::Order::Foreground,
			egui::Id::unique("serein-autoscroll"),
		));
		painter.circle_filled(origin, 12.0, colors.raised);
		painter.circle_stroke(origin, 12.0, Stroke::new(1.0, colors.muted));
		let tip = 3.6;
		let gap = 1.6;
		painter.add(Shape::convex_polygon(
			vec![
				pos2(origin.x, origin.y - gap - tip),
				pos2(origin.x - tip, origin.y - gap),
				pos2(origin.x + tip, origin.y - gap),
			],
			colors.text,
			Stroke::NONE,
		));
		painter.add(Shape::convex_polygon(
			vec![
				pos2(origin.x, origin.y + gap + tip),
				pos2(origin.x - tip, origin.y + gap),
				pos2(origin.x + tip, origin.y + gap),
			],
			colors.text,
			Stroke::NONE,
		));
		ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
	}

	pub fn clear_if_unbound(&mut self, ctx: &egui::Context) {
		if self.frame != Some(ctx.cumulative_frame_nr()) || !self.bound {
			self.drive = Drive::Idle;
			self.last_offset = None;
		}
	}

	fn step(&mut self, ui: &egui::Ui) -> bool {
		let Drive::Driving { mut aim, hold } = self.drive else {
			return false;
		};
		let middle = std::mem::take(&mut self.middle);
		let (focused, egui_pressed, escape, wheel, hover) = ui.input(|input| {
			(
				input.focused,
				input.pointer.any_pressed(),
				input.key_pressed(egui::Key::Escape),
				input.smooth_scroll_delta() != egui::Vec2::ZERO,
				input.pointer.hover_pos(),
			)
		});
		aim.cursor = hover.unwrap_or(aim.cursor);

		if !focused || escape || wheel || egui_pressed {
			self.idle();
			return egui_pressed;
		}
		match hold {
			Hold::Button { wandered } => {
				let wandered = wandered || (aim.cursor.y - aim.origin.y).abs() > DEAD_ZONE;
				if middle.down {
					self.drive = Drive::Driving {
						aim,
						hold: Hold::Button { wandered },
					};
				} else if wandered {
					self.idle();
				} else {
					self.drive = Drive::Driving {
						aim,
						hold: Hold::Latched,
					};
				}
			}
			Hold::Latched => {
				if middle.pressed.is_some() {
					self.idle();
					return true;
				}
				self.drive = Drive::Driving {
					aim,
					hold: Hold::Latched,
				};
			}
		}
		false
	}

	fn idle(&mut self) {
		self.drive = Drive::Idle;
		self.last_offset = None;
	}

	fn try_start(&mut self, ui: &egui::Ui, target: egui::Id, area: Rect) {
		if !matches!(self.drive, Drive::Idle) {
			return;
		}
		let Some(pos) = self.middle.pressed.filter(|pos| area.contains(*pos)) else {
			return;
		};
		if ui.input(|input| input.pointer.any_down()) {
			return;
		}
		self.drive = Drive::Driving {
			aim: Aim {
				origin: pos,
				cursor: pos,
				target,
			},
			hold: Hold::Button { wandered: false },
		};
		self.bound = true;
	}
}

fn clamped_away(requested: f32, current: f32, next: f32) -> bool {
	(requested - current).abs() > 0.5 && (next - current).signum() == (requested - current).signum()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn wheel_event(
		unit: egui::MouseWheelUnit,
		delta: egui::Vec2,
		phase: egui::TouchPhase,
	) -> egui::Event {
		egui::Event::MouseWheel {
			unit,
			delta,
			phase,
			source: egui::MouseWheelSource::Unknown,
			modifiers: egui::Modifiers::NONE,
		}
	}

	fn step_frame(
		ctx: &egui::Context,
		time: f64,
		preferences: model::ReadingPreferences,
		events: Vec<egui::Event>,
	) -> egui::Vec2 {
		let mut result = egui::Vec2::ZERO;
		ctx.run_ui(
			egui::RawInput {
				time: Some(time),
				events,
				..Default::default()
			},
			|ui| {
				apply_preferences(ui.ctx(), preferences);
				result = ui.input(|input| input.smooth_scroll_delta());
			},
		)
		.drop_without_applying_deltas();
		result
	}

	#[test]
	fn trackpad_and_wheel_scale_independently_and_preserve_start_and_end_deltas() {
		let ctx = egui::Context::default();
		crate::design::apply(&ctx);
		let prefs = model::ReadingPreferences {
			smooth_scrolling: false,
			scroll_speed_percent: 150,
			trackpad_scroll_speed_percent: 200,
			..Default::default()
		};

		// Start phase trackpad delta must not be dropped.
		let start_delta = step_frame(
			&ctx,
			0.0,
			prefs,
			vec![wheel_event(
				egui::MouseWheelUnit::Point,
				egui::vec2(0.0, -10.0),
				egui::TouchPhase::Start,
			)],
		);
		assert_eq!(
			start_delta,
			egui::vec2(0.0, -10.0 * TRACKPAD_BASE_SCALE * 2.0)
		);

		// Move + End in the same frame preserves the Move delta, and mouse Line uses wheel speed.
		let combined = step_frame(
			&ctx,
			1.0 / 60.0,
			prefs,
			vec![
				wheel_event(
					egui::MouseWheelUnit::Point,
					egui::vec2(0.0, -5.0),
					egui::TouchPhase::Move,
				),
				wheel_event(
					egui::MouseWheelUnit::Point,
					egui::Vec2::ZERO,
					egui::TouchPhase::End,
				),
				wheel_event(
					egui::MouseWheelUnit::Line,
					egui::vec2(0.0, -1.0),
					egui::TouchPhase::Move,
				),
			],
		);
		assert_eq!(
			combined,
			egui::vec2(
				0.0,
				-5.0 * TRACKPAD_BASE_SCALE * 2.0 - DISCORD_LINE_SCROLL_SPEED * 1.5
			)
		);
	}

	#[test]
	fn trackpad_flick_launches_coasting_and_cancels_on_interrupts() {
		let ctx = egui::Context::default();
		crate::design::apply(&ctx);
		let prefs = model::ReadingPreferences {
			smooth_scrolling: true,
			trackpad_scroll_speed_percent: 100,
			..Default::default()
		};

		// Two fast downward flick frames while fingers are moving track 1:1.
		let mut t = 0.0;
		for _ in 0..3 {
			t += 1.0 / 60.0;
			let d = step_frame(
				&ctx,
				t,
				prefs,
				vec![wheel_event(
					egui::MouseWheelUnit::Point,
					egui::vec2(0.0, -25.0),
					egui::TouchPhase::Move,
				)],
			);
			assert_eq!(d, egui::vec2(0.0, -25.0 * TRACKPAD_BASE_SCALE));
		}

		// Finger lift triggers coasting on subsequent frames.
		t += 1.0 / 60.0;
		let end_delta = step_frame(
			&ctx,
			t,
			prefs,
			vec![wheel_event(
				egui::MouseWheelUnit::Point,
				egui::Vec2::ZERO,
				egui::TouchPhase::End,
			)],
		);
		assert_eq!(end_delta, egui::Vec2::ZERO);

		t += 1.0 / 60.0;
		let coast_1 = step_frame(&ctx, t, prefs, vec![]);
		assert!(
			coast_1.y < -5.0,
			"expected inertial coasting, got {coast_1:?}"
		);

		t += 1.0 / 60.0;
		let coast_2 = step_frame(&ctx, t, prefs, vec![]);
		assert!(
			coast_2.y < 0.0 && coast_2.y > coast_1.y,
			"expected decaying coast"
		);

		// A mouse click cancels active coasting immediately.
		t += 1.0 / 60.0;
		let clicked = step_frame(
			&ctx,
			t,
			prefs,
			vec![egui::Event::PointerButton {
				pos: egui::pos2(10.0, 10.0),
				button: egui::PointerButton::Primary,
				pressed: true,
				modifiers: egui::Modifiers::NONE,
			}],
		);
		assert_eq!(clicked, egui::Vec2::ZERO);
		assert_eq!(
			step_frame(&ctx, t + 1.0 / 60.0, prefs, vec![]),
			egui::Vec2::ZERO
		);

		// A pause > COAST_STALE_SECS before End does not launch inertia.
		t += 0.2;
		step_frame(
			&ctx,
			t,
			prefs,
			vec![wheel_event(
				egui::MouseWheelUnit::Point,
				egui::vec2(0.0, -25.0),
				egui::TouchPhase::Move,
			)],
		);
		t += COAST_STALE_SECS + 0.05;
		step_frame(
			&ctx,
			t,
			prefs,
			vec![wheel_event(
				egui::MouseWheelUnit::Point,
				egui::Vec2::ZERO,
				egui::TouchPhase::End,
			)],
		);
		assert_eq!(
			step_frame(&ctx, t + 1.0 / 60.0, prefs, vec![]),
			egui::Vec2::ZERO
		);

		// Turning smooth_scrolling off suppresses coasting.
		let no_smooth = model::ReadingPreferences {
			smooth_scrolling: false,
			..prefs
		};
		t += 0.1;
		step_frame(
			&ctx,
			t,
			no_smooth,
			vec![wheel_event(
				egui::MouseWheelUnit::Point,
				egui::vec2(0.0, -25.0),
				egui::TouchPhase::Move,
			)],
		);
		t += 1.0 / 60.0;
		step_frame(
			&ctx,
			t,
			no_smooth,
			vec![wheel_event(
				egui::MouseWheelUnit::Point,
				egui::Vec2::ZERO,
				egui::TouchPhase::End,
			)],
		);
		assert_eq!(
			step_frame(&ctx, t + 1.0 / 60.0, no_smooth, vec![]),
			egui::Vec2::ZERO
		);
	}
}
