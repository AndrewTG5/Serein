//! Platform hardware H.264 encoder for Windows screen sharing.
//!
//! Media Foundation on Windows; Linux encodes inside its GStreamer pipelines instead. Every
//! backend is optional: callers keep an openh264 encoder for the machines and formats the
//! hardware refuses, and fall back mid-stream when one fails.

#[cfg(target_os = "windows")]
#[path = "video_encode_windows.rs"]
pub(crate) mod windows;

#[cfg(target_os = "windows")]
pub(crate) use windows as hardware;

/// One hardware encoder's output format.
#[derive(Clone, Copy)]
pub(crate) struct Config {
	pub width: u32,
	pub height: u32,
	pub fps: u32,
	pub bit_rate: u32,
	/// Largest encoded access unit the caller's transport accepts.
	pub max_bytes: usize,
	pub profile: Profile,
}

/// H.264 profile requested from the hardware encoder.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Profile {
	Main,
}
