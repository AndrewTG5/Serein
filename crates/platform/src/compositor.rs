//! Compositor-level window hiding for KDE Plasma Wayland, where winit can only minimize.
//!
//! KWin minimizes, but keeps the taskbar entry; its scripting interface can skip the taskbar.

#[cfg(target_os = "linux")]
#[path = "compositor/kwin.rs"]
mod kwin;

/// Commands the running compositor to hide or restore this process's windows.
#[derive(Clone, Debug)]
pub struct Hider {
	#[cfg(target_os = "linux")]
	kwin: kwin::KWin,
}

#[cfg(not(target_os = "linux"))]
impl Hider {
	/// Windows hides through winit, so nothing is detected here.
	pub fn detect() -> Option<Self> {
		Self::detect_with(|| {}, std::time::Duration::from_secs(2))
	}
	pub fn detect_with(
		_wake: impl Fn() + Send + Sync + 'static,
		_connect_budget: std::time::Duration,
	) -> Option<Self> {
		None
	}
	pub fn available(&self) -> bool {
		false
	}
	pub fn take_hide_failed(&self) -> bool {
		false
	}
	pub fn hide(&self) {}
	pub fn show(&self) {}
	pub fn minimize(&self) -> bool {
		false
	}
}

#[cfg(target_os = "linux")]
impl Hider {
	/// Detects KDE Plasma KWin scripting on Wayland. KWin needs a Tokio runtime context.
	pub fn detect() -> Option<Self> {
		Self::detect_with(|| {}, std::time::Duration::from_secs(2))
	}

	/// Detects KDE Plasma KWin scripting with a retry budget and readiness wake callback.
	pub fn detect_with(
		wake: impl Fn() + Send + Sync + 'static,
		connect_budget: std::time::Duration,
	) -> Option<Self> {
		std::env::var_os("WAYLAND_DISPLAY")?;
		let kwin = kwin::KWin::detect_with(wake, connect_budget)?;
		Some(Self { kwin })
	}

	/// False until KWin's scripting interface answered; callers then fall back to minimizing.
	pub fn available(&self) -> bool {
		self.kwin.available()
	}

	/// True once if KWin failed to execute the latest hide command.
	pub fn take_hide_failed(&self) -> bool {
		self.kwin.take_hide_failed()
	}

	/// Moves this process's windows out of sight without focusing a taskbar entry.
	pub fn hide(&self) {
		self.kwin.set(kwin::State::Hidden);
	}

	/// Tray Minimize; returns whether the window also left the taskbar.
	pub fn minimize(&self) -> bool {
		self.kwin.set(kwin::State::Minimized);
		false
	}

	/// Brings this process's windows back to the active desktop.
	pub fn show(&self) {
		self.kwin.set(kwin::State::Shown);
	}
}
