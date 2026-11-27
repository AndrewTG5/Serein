//! Desktop light/dark preference for windowing systems that do not report one.
//!
//! Windows delivers the preference through winit, so egui follows it already.
//! Wayland reports nothing, so Linux reads the freedesktop Settings portal and keeps
//! listening for changes.

/// Latest desktop color-scheme preference, updated off the UI thread.
pub struct SystemTheme {
	#[cfg(target_os = "linux")]
	state: std::sync::Arc<std::sync::atomic::AtomicU8>,
	#[cfg(target_os = "linux")]
	task: tokio::task::JoinHandle<()>,
}

#[cfg(not(target_os = "linux"))]
impl SystemTheme {
	/// Windows reports the system theme through winit, so nothing is watched here.
	pub fn watch(
		_runtime: &tokio::runtime::Runtime,
		_wake: impl Fn() + Send + Sync + 'static,
	) -> Self {
		Self {}
	}
	/// `Some(true)` when the desktop prefers dark; `None` while unknown or undetectable.
	pub fn dark(&self) -> Option<bool> {
		None
	}
}

#[cfg(target_os = "linux")]
const UNKNOWN: u8 = 0;
#[cfg(target_os = "linux")]
const DARK: u8 = 1;
#[cfg(target_os = "linux")]
const LIGHT: u8 = 2;
#[cfg(target_os = "linux")]
const PORTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(target_os = "linux")]
impl SystemTheme {
	/// Starts watching the desktop preference and calls `wake` whenever it changes.
	pub fn watch(
		runtime: &tokio::runtime::Runtime,
		wake: impl Fn() + Send + Sync + 'static,
	) -> Self {
		use std::sync::{
			Arc,
			atomic::{AtomicU8, Ordering},
		};
		let state = Arc::new(AtomicU8::new(UNKNOWN));
		let task = runtime.spawn({
			let state = state.clone();
			async move {
				let publish = |dark: bool| {
					let value = if dark { DARK } else { LIGHT };
					if state.swap(value, Ordering::Relaxed) != value {
						wake();
					}
				};
				reconnect_portal(|| portal(&publish)).await;
			}
		});
		Self { state, task }
	}
	/// `Some(true)` when the desktop prefers dark; `None` while unknown or undetectable.
	pub fn dark(&self) -> Option<bool> {
		match self.state.load(std::sync::atomic::Ordering::Relaxed) {
			DARK => Some(true),
			LIGHT => Some(false),
			_ => None,
		}
	}
}

#[cfg(target_os = "linux")]
impl Drop for SystemTheme {
	fn drop(&mut self) {
		self.task.abort();
	}
}

/// Follows `org.freedesktop.appearance color-scheme`. Returns `false` when no portal answered.
#[cfg(target_os = "linux")]
async fn portal(publish: &impl Fn(bool)) -> bool {
	use ashpd::desktop::settings::Settings;
	use tokio::time::timeout;
	let Ok(Ok(settings)) = timeout(PORTAL_TIMEOUT, async {
		let connection = ashpd::zbus::connection::Builder::session()?
			.max_queued(8)
			.build()
			.await?;
		Settings::with_connection(connection).await
	})
	.await
	else {
		return false;
	};
	// Subscribe before reading so a change between the two is not lost.
	let Ok(Ok(changes)) = timeout(PORTAL_TIMEOUT, settings.receive_color_scheme_changed()).await
	else {
		return false;
	};
	follow_theme_changes(
		changes,
		|| async {
			timeout(PORTAL_TIMEOUT, settings.color_scheme())
				.await
				.ok()?
				.ok()
				.map(portal_dark)
		},
		publish,
	)
	.await
}

// A queued signal can predate the initial read. Treat signals as invalidations
// and read the current property rather than publishing possibly stale payloads.
#[cfg(any(target_os = "linux", test))]
async fn follow_theme_changes<S, R, F>(changes: S, mut read: R, publish: &impl Fn(bool)) -> bool
where
	S: futures_util::Stream,
	R: FnMut() -> F,
	F: std::future::Future<Output = Option<bool>>,
{
	use futures_util::StreamExt;
	let Some(current) = read().await else {
		return false;
	};
	publish(current);
	let mut changes = std::pin::pin!(changes);
	while changes.next().await.is_some() {
		let Some(current) = read().await else {
			break;
		};
		publish(current);
	}
	true
}

// One connection and one subscription at a time; reconnect after a closed stream
// or unavailable portal, retaining the latest preference during the bounded delay.
#[cfg(any(target_os = "linux", test))]
async fn reconnect_portal<C, F>(mut connect: C)
where
	C: FnMut() -> F,
	F: std::future::Future<Output = bool>,
{
	loop {
		let _ = connect().await;
		tokio::time::sleep(std::time::Duration::from_secs(3)).await;
	}
}

#[cfg(target_os = "linux")]
fn portal_dark(scheme: ashpd::desktop::settings::ColorScheme) -> bool {
	scheme == ashpd::desktop::settings::ColorScheme::PreferDark
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn queued_signal_cannot_overwrite_the_current_property() {
		let published = std::cell::RefCell::new(Vec::new());
		// A stale dark signal is already queued while the property now says light.
		assert!(
			follow_theme_changes(
				futures_util::stream::iter([true]),
				|| std::future::ready(Some(false)),
				&|current| published.borrow_mut().push(current),
			)
			.await
		);
		assert_eq!(*published.borrow(), [false, false]);
	}

	#[tokio::test]
	async fn closed_portal_stream_reconnects() {
		use std::sync::atomic::{AtomicUsize, Ordering};
		let attempts = AtomicUsize::new(0);
		let third_connection = tokio::sync::Notify::new();
		let watch = reconnect_portal(|| {
			let attempt = attempts.fetch_add(1, Ordering::Relaxed);
			if attempt == 2 {
				third_connection.notify_one();
			}
			async move {
				if attempt == 0 {
					return false;
				}
				follow_theme_changes(
					futures_util::stream::empty::<bool>(),
					|| std::future::ready(Some(false)),
					&|_| {},
				)
				.await
			}
		});
		tokio::time::timeout(std::time::Duration::from_secs(10), async {
			tokio::select! {
				_ = watch => panic!("watcher must keep reconnecting"),
				_ = third_connection.notified() => {},
			}
		})
		.await
		.expect("a closed healthy stream must reconnect");
		assert_eq!(attempts.load(Ordering::Relaxed), 3);
	}
}
