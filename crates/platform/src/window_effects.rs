//! Native background blur; transparency itself remains owned by winit/eframe.
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use winit::window::Window;

#[cfg(target_os = "linux")]
mod wayland;

/// Whether Windows visual styles are on. With them off (the classic look) native windows are
/// square, so Serein's window should not ask DWM for rounded corners either.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub fn visual_styles() -> bool {
	// SAFETY: IsAppThemed takes no arguments and only reads the process's theme state.
	unsafe { windows::Win32::UI::Controls::IsAppThemed() }.as_bool()
}

#[cfg(target_os = "linux")]
pub struct Blur {
	wayland: Option<wayland::Blur>,
	native_enabled: bool,
	// Keep the native display and surface alive until the protocol objects are dropped.
	window: Arc<Window>,
}

#[cfg(target_os = "linux")]
impl Blur {
	/// Initialize once on the window thread, before rendering starts.
	pub fn new(window: Arc<Window>) -> Self {
		Self {
			wayland: wayland::Blur::new(&window),
			native_enabled: false,
			window,
		}
	}

	/// Linux Wayland: keep the blur inside a rounded window of `[width, height, radius]`
	/// surface-local pixels, or `None` for the whole surface. Applied by the next `set_enabled`.
	pub fn set_rounded_shape(&mut self, shape: Option<[i32; 3]>) {
		if let Some(wayland) = &mut self.wayland {
			wayland.set_shape(shape);
		}
	}

	pub fn set_enabled(&mut self, enabled: bool) {
		let enabled = if let Some(wayland) = &mut self.wayland {
			// Prefer the standard protocol; retain winit's KDE fallback without stacking effects.
			let supported = wayland.set_enabled(enabled);
			enabled && !supported
		} else {
			enabled
		};
		if enabled == self.native_enabled {
			return;
		}
		self.native_enabled = enabled;
		self.window.set_blur(enabled);
	}
}
