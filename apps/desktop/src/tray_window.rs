//! Shared window-close routing for all tray adapters. Exit checks remain in the desktop's rendered UI.
use super::egui;
use std::time::{Duration, Instant};

pub struct State {
	pub hidden: bool,
	/// The tray's Minimize action parked this window through compositor IPC where
	/// minimization does not exist (Hyprland). Media treats it like a taskbar
	/// minimize, not like hiding to the tray.
	pub tray_minimized: bool,
	exiting: bool,
	close_after_show: bool,
	/// The close came from the system (a session logout), so it must not stop at exit checks.
	system_close: bool,
	/// A winit hide was issued to park the window in the tray and has not been
	/// confirmed yet. Compositor IPC hides are trusted; winit visibility and
	/// minimize commands are ignored by some compositors (Hyprland), so their
	/// effect is verified before the close stays cancelled. The check reads
	/// winit's own visibility: egui derives `ViewportInfo::visible` from
	/// minimized/occluded alone, so it never reports an unmapped window.
	hide_pending: bool,
	hide_wait: u8,
	/// Pending `--start-minimized` hide-to-tray transition waiting for tray/KWin readiness.
	start_hidden_deadline: Option<Instant>,
	/// Compositor IPC for Wayland sessions where winit cannot hide (Hyprland, KWin).
	compositor: Option<platform::compositor::Hider>,
	/// Logout notice: a close while the session ends must exit, never hide to the tray.
	session: Option<platform::session::Monitor>,
}

/// Frames a winit hide gets to take effect before it counts as failed.
const HIDE_CONFIRM_FRAMES: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HideOutcome {
	Pending,
	Hidden,
	Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
enum StartHiddenAction {
	Wait,
	HideWindows,
	HideCompositor,
	FallbackRevealMinimized,
	FallbackGiveUp,
}

#[allow(dead_code)]
fn start_hidden_action(
	tray_available: bool,
	tray_expected: bool,
	can_hide: bool,
	compositor_usable: bool,
	expired: bool,
) -> StartHiddenAction {
	if !tray_expected {
		return if can_hide {
			StartHiddenAction::FallbackRevealMinimized
		} else {
			StartHiddenAction::FallbackGiveUp
		};
	}
	if can_hide {
		if tray_available {
			StartHiddenAction::HideWindows
		} else if expired {
			StartHiddenAction::FallbackRevealMinimized
		} else {
			StartHiddenAction::Wait
		}
	} else if tray_available && compositor_usable {
		StartHiddenAction::HideCompositor
	} else if expired {
		StartHiddenAction::FallbackGiveUp
	} else {
		StartHiddenAction::Wait
	}
}

fn hide_outcome(waited: u8, visible: Option<bool>, minimized: Option<bool>) -> HideOutcome {
	if visible == Some(false) || minimized == Some(true) {
		HideOutcome::Hidden
	} else if waited >= HIDE_CONFIRM_FRAMES {
		HideOutcome::Failed
	} else {
		HideOutcome::Pending
	}
}

impl Default for State {
	fn default() -> Self {
		Self::with_compositor(platform::compositor::Hider::detect())
	}
}

impl State {
	fn with_compositor(compositor: Option<platform::compositor::Hider>) -> Self {
		Self {
			hidden: false,
			tray_minimized: false,
			exiting: false,
			close_after_show: false,
			system_close: false,
			hide_pending: false,
			hide_wait: 0,
			start_hidden_deadline: None,
			compositor,
			session: None,
		}
	}

	/// Constructs window state with an autostart-aware compositor connect budget and wakeup.
	#[allow(dead_code)]
	pub fn new(ctx: &egui::Context, autostart: bool) -> Self {
		let wake = ctx.clone();
		let budget = if autostart {
			Duration::from_secs(15)
		} else {
			Duration::from_secs(2)
		};
		Self::with_compositor(platform::compositor::Hider::detect_with(
			move || wake.request_repaint(),
			budget,
		))
	}

	/// Marks a `--start-minimized` launch that should hide into the tray once ready.
	#[allow(dead_code)]
	pub fn begin_start_hidden(&mut self, timeout: Duration) {
		self.start_hidden_deadline = Some(Instant::now() + timeout);
	}

	/// Resolves a pending `--start-minimized` hide-to-tray transition after tray sync.
	#[allow(dead_code)]
	pub fn sync_start_hidden(
		&mut self,
		ctx: &egui::Context,
		tray_available: bool,
		tray_expected: bool,
		can_hide: bool,
	) {
		let Some(deadline) = self.start_hidden_deadline else {
			return;
		};
		let expired = Instant::now() >= deadline;
		match start_hidden_action(
			tray_available,
			tray_expected,
			can_hide,
			usable(&self.compositor).is_some(),
			expired,
		) {
			StartHiddenAction::Wait => {
				ctx.request_repaint_after(Duration::from_millis(250));
			}
			StartHiddenAction::HideWindows => {
				self.hidden = true;
				self.start_hidden_deadline = None;
			}
			StartHiddenAction::HideCompositor => {
				self.hidden = true;
				self.start_hidden_deadline = None;
				if let Some(compositor) = usable(&self.compositor) {
					compositor.hide();
				}
			}
			StartHiddenAction::FallbackRevealMinimized => {
				self.start_hidden_deadline = None;
				ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
				ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
			}
			StartHiddenAction::FallbackGiveUp => {
				self.start_hidden_deadline = None;
			}
		}
	}

	/// Follows the desktop session so logout can exit a window hidden to the tray. Needs a Tokio
	/// runtime context.
	#[allow(dead_code)]
	pub fn watch_session(&mut self, ctx: &egui::Context) {
		let wake = ctx.clone();
		self.session = platform::session::Monitor::start(move || wake.request_repaint());
	}
	/// Restores the window from any thread. Hyprland sends no frames to a parked window, so
	/// events that must show it cannot wait for the UI to run.
	pub fn restorer(&self) -> impl Fn() + Send + Sync + 'static {
		let compositor = self.compositor.clone();
		move || {
			if let Some(compositor) = &compositor {
				compositor.show();
			}
		}
	}
	pub fn show(&mut self, ctx: &egui::Context) {
		self.hidden = false;
		self.tray_minimized = false;
		self.hide_pending = false;
		self.start_hidden_deadline = None;
		if let Some(compositor) = &self.compositor {
			compositor.show();
		}
		ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
		ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
		ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
		ctx.request_repaint();
	}
	/// Tray "minimize": hides through the compositor where minimization is ignored, otherwise
	/// restores the window first so the minimize request lands on a mapped surface.
	#[allow(dead_code)]
	pub fn minimize(&mut self, ctx: &egui::Context) {
		if let Some(compositor) = usable(&self.compositor) {
			// The user asked to minimize, not to hide in the tray: media treats the
			// parked window like a taskbar minimize. KWin minimizes through the
			// window itself, which the viewport already reports.
			let left_taskbar = compositor.minimize();
			self.tray_minimized = left_taskbar;
			self.hidden = left_taskbar;
			ctx.request_repaint();
			return;
		}
		self.show(ctx);
		ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
	}
	pub fn quit(&mut self, ctx: &egui::Context) {
		self.exiting = true;
		self.close_after_show = true;
		self.show(ctx);
	}
	/// Clears a pending quit; the app no longer cancels one, `tools/tray-debug` resets with it.
	#[allow(dead_code)]
	pub fn cancel_quit(&mut self) {
		self.exiting = false;
		self.close_after_show = false;
		self.system_close = false;
	}
	pub fn system_close(&self) -> bool {
		self.system_close
	}
	/// `native_visible` is winit's `Window::is_visible()`: `None` where the backend
	/// cannot report it (Wayland), which is the same platforms `can_hide` is false on.
	pub fn logic(
		&mut self,
		ctx: &egui::Context,
		tray_available: bool,
		can_hide: bool,
		native_visible: Option<bool>,
	) {
		let (close, minimized, focused_now) = ctx.input(|input| {
			(
				input.viewport().close_requested(),
				input.viewport().minimized,
				input.events.contains(&egui::Event::WindowFocused(true)),
			)
		});
		if self
			.compositor
			.as_ref()
			.is_some_and(platform::compositor::Hider::take_hide_failed)
			&& self.hidden
		{
			self.hidden = false;
			self.tray_minimized = false;
			ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
		}
		if self.hidden && !self.hide_pending && (focused_now || native_visible == Some(true)) {
			self.hidden = false;
			self.tray_minimized = false;
		}
		let was_hidden = self.hidden;
		if self.hidden && !tray_available {
			self.show(ctx);
		}
		let ending = self
			.session
			.as_ref()
			.is_some_and(platform::session::Monitor::ending);
		// Like Electron on session end: quit without waiting for the window to be closed.
		if !self.system_close
			&& self
				.session
				.as_ref()
				.is_some_and(platform::session::Monitor::ended)
		{
			self.system_close = true;
			self.exiting = true;
			ctx.send_viewport_cmd(egui::ViewportCommand::Close);
		}
		if self.hide_pending {
			match hide_outcome(self.hide_wait, native_visible, minimized) {
				HideOutcome::Hidden => {
					self.hide_pending = false;
					self.hidden = true;
				}
				// Wayland reports neither visibility nor minimization, so an applied hide
				// and an ignored one look identical there. Without a positive confirmation
				// leave the hide unverified rather than closing a window the user asked to
				// put in the tray.
				HideOutcome::Pending | HideOutcome::Failed if !can_hide => {
					self.hide_pending = false;
				}
				HideOutcome::Pending => {
					self.hide_wait += 1;
					ctx.request_repaint();
				}
				HideOutcome::Failed => {
					// The compositor ignored the hide, so keeping the close cancelled would
					// strand a visible window that cannot be closed. Close for real instead:
					// ViewportCommand::Close raises a close request for a later frame, which
					// the desktop's exit checks still see and can cancel.
					self.hide_pending = false;
					self.exiting = true;
					ctx.send_viewport_cmd(egui::ViewportCommand::Close);
				}
			}
		}
		if !close {
			return;
		}
		let unseen = was_hidden || native_visible == Some(false);
		if tray_available && !self.exiting && !unseen && !ending {
			// Native Wayland cannot hide surfaces through winit, Hyprland ignores minimization
			// and KWin keeps minimized windows in the taskbar, so their IPC hides the window
			// instead. Elsewhere never label a possibly visible window hidden; the compositor
			// may ignore minimization.
			if let Some(compositor) = usable(&self.compositor) {
				self.hidden = true;
				compositor.hide();
			} else {
				self.hide_pending = true;
				self.hide_wait = 0;
				ctx.send_viewport_cmd(if can_hide {
					egui::ViewportCommand::Visible(false)
				} else {
					egui::ViewportCommand::Minimized(true)
				});
			}
		} else {
			// Nobody can close a window they cannot see: a hidden window's close comes from the
			// session ending (Plasma closes every window at logout), so exit instead of blocking it.
			// The portal also reports logout while the window is visible.
			self.system_close |= ending || (!self.exiting && unseen);
			// Registration can finish while the existing exit dialog is open.
			self.exiting = true;
			// A hidden window runs only logic passes, and KWin does not show it again while the
			// session ends, so let this close through instead of waiting for a ui pass.
			if self.system_close {
				return;
			}
			if unseen || self.close_after_show {
				self.close_after_show = true;
				self.show(ctx);
			} else {
				return;
			}
		}
		ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
		ctx.input_mut(|input| {
			let viewport = input.raw.viewport_id;
			if let Some(info) = input.raw.viewports.get_mut(&viewport) {
				info.events
					.retain(|event| *event != egui::ViewportEvent::Close);
			}
		});
	}
	pub fn ui(&mut self, ctx: &egui::Context) {
		if std::mem::take(&mut self.close_after_show) {
			ctx.send_viewport_cmd(egui::ViewportCommand::Close);
		}
	}
}

/// Usable compositor IPC; KWin answers asynchronously and may be denied by a sandbox.
fn usable(
	compositor: &Option<platform::compositor::Hider>,
) -> Option<&platform::compositor::Hider> {
	compositor
		.as_ref()
		.filter(|compositor| compositor.available())
}

#[cfg(test)]
mod tests {
	use super::{HIDE_CONFIRM_FRAMES, HideOutcome, hide_outcome};

	#[test]
	fn hide_confirmed_when_window_disappears_or_minimizes() {
		assert_eq!(
			hide_outcome(0, Some(false), None),
			HideOutcome::Hidden,
			"an unmapped window is hidden"
		);
		assert_eq!(
			hide_outcome(0, Some(true), Some(true)),
			HideOutcome::Hidden,
			"a minimized window is hidden even though it stays mapped"
		);
	}

	#[test]
	fn hide_stays_pending_within_the_frame_budget() {
		assert_eq!(
			hide_outcome(0, Some(true), Some(false)),
			HideOutcome::Pending,
			"the compositor gets frames to apply the hide"
		);
		assert_eq!(
			hide_outcome(HIDE_CONFIRM_FRAMES - 1, Some(true), None),
			HideOutcome::Pending,
			"unknown minimized state does not fail the hide early"
		);
	}

	#[test]
	fn hide_fails_when_window_stays_visible_past_the_budget() {
		assert_eq!(
			hide_outcome(HIDE_CONFIRM_FRAMES, Some(true), Some(false)),
			HideOutcome::Failed,
			"a still visible window means the compositor ignored the hide"
		);
		assert_eq!(
			hide_outcome(HIDE_CONFIRM_FRAMES, Some(true), None),
			HideOutcome::Failed,
			"missing minimized state cannot confirm a hide either"
		);
	}

	#[test]
	fn start_hidden_hides_to_tray_or_falls_back_safely() {
		use super::{StartHiddenAction, State, start_hidden_action};
		use std::time::Duration;

		assert_eq!(
			start_hidden_action(true, true, true, false, false),
			StartHiddenAction::HideWindows
		);
		assert_eq!(
			start_hidden_action(false, true, true, false, false),
			StartHiddenAction::Wait
		);
		assert_eq!(
			start_hidden_action(false, true, true, false, true),
			StartHiddenAction::FallbackRevealMinimized
		);
		assert_eq!(
			start_hidden_action(true, false, true, false, false),
			StartHiddenAction::FallbackRevealMinimized
		);

		assert_eq!(
			start_hidden_action(true, true, false, true, false),
			StartHiddenAction::HideCompositor
		);
		assert_eq!(
			start_hidden_action(true, true, false, false, false),
			StartHiddenAction::Wait
		);
		assert_eq!(
			start_hidden_action(false, true, false, true, false),
			StartHiddenAction::Wait
		);
		assert_eq!(
			start_hidden_action(true, true, false, false, true),
			StartHiddenAction::FallbackGiveUp
		);
		assert_eq!(
			start_hidden_action(true, false, false, true, false),
			StartHiddenAction::FallbackGiveUp
		);

		let ctx = super::egui::Context::default();
		let mut state = State::with_compositor(None);
		state.begin_start_hidden(Duration::from_secs(5));
		assert!(state.start_hidden_deadline.is_some());
		state.show(&ctx);
		assert!(state.start_hidden_deadline.is_none());
		assert!(!state.hidden);
	}

	#[test]
	fn close_after_external_focus_hides_instead_of_exiting_while_hidden_close_still_exits() {
		use super::State;
		use super::egui::{Context, Event, RawInput, ViewportCommand, ViewportEvent, ViewportId};

		let run_close = |state: &mut State, focused_now: bool| {
			let ctx = Context::default();
			let mut raw = RawInput::default();
			if focused_now {
				raw.events.push(Event::WindowFocused(true));
			}
			raw.viewports
				.entry(ViewportId::ROOT)
				.or_default()
				.events
				.push(ViewportEvent::Close);
			let mut output = ctx.run_ui(raw, |ui| {
				state.logic(ui.ctx(), true, false, None);
			});
			output.textures_delta.clear();
			output
		};

		// A window that was marked hidden but then regained focus must still hide on close.
		let mut restored = State::with_compositor(None);
		restored.hidden = true;
		let output = run_close(&mut restored, true);
		let commands = &output.viewport_output[&ViewportId::ROOT].commands;
		assert!(commands.contains(&ViewportCommand::CancelClose));
		assert!(commands.contains(&ViewportCommand::Minimized(true)));
		assert!(!restored.system_close());
		assert!(!restored.exiting);

		// A genuinely hidden window closed without focus (e.g. Plasma logout) still exits.
		let mut hidden = State::with_compositor(None);
		hidden.hidden = true;
		let output = run_close(&mut hidden, false);
		let commands = &output.viewport_output[&ViewportId::ROOT].commands;
		assert!(!commands.contains(&ViewportCommand::CancelClose));
		assert!(hidden.system_close());
		assert!(hidden.exiting);
	}
}
