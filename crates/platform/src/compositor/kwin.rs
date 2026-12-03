//! KWin hiding through its D-Bus scripting interface. On native Wayland winit can only minimize,
//! which leaves the taskbar entry; a KWin script can also skip the taskbar, pager and switcher.

use std::path::{Path, PathBuf};
use std::sync::{
	Arc,
	atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::sync::watch;

type Error = Box<dyn std::error::Error + Send + Sync>;

const TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_INTERVAL: Duration = Duration::from_millis(250);
static NEXT_WORKER_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
	Shown = 0,
	Hidden = 1,
	Minimized = 2,
}

/// Commands one background worker; the latest requested state wins.
#[derive(Clone, Debug)]
pub struct KWin {
	desired: watch::Sender<State>,
	available: Arc<AtomicBool>,
	hide_failed: Arc<AtomicBool>,
}

impl KWin {
	/// Starts the worker with a connection retry budget and a readiness wakeup callback.
	pub fn detect_with(
		wake: impl Fn() + Send + Sync + 'static,
		connect_budget: Duration,
	) -> Option<Self> {
		let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok()?;
		if !desktop
			.split(':')
			.any(|name| name.eq_ignore_ascii_case("KDE"))
		{
			return None;
		}
		let runtime = tokio::runtime::Handle::try_current().ok()?;
		let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
		let pid = std::process::id();
		let worker_id = NEXT_WORKER_ID.fetch_add(1, Ordering::Relaxed);
		let (desired, changes) = watch::channel(State::Shown);
		let available = Arc::new(AtomicBool::new(false));
		let hide_failed = Arc::new(AtomicBool::new(false));
		runtime.spawn(worker(
			changes,
			available.clone(),
			hide_failed.clone(),
			dir,
			pid,
			worker_id,
			Box::new(wake),
			connect_budget,
		));
		Some(Self {
			desired,
			available,
			hide_failed,
		})
	}

	/// False until KWin's scripting interface answered; callers then fall back to minimizing.
	pub fn available(&self) -> bool {
		self.available.load(Ordering::Acquire)
	}

	/// True once if the most recent hide command failed in KWin.
	pub fn take_hide_failed(&self) -> bool {
		self.hide_failed.swap(false, Ordering::AcqRel)
	}

	pub fn set(&self, state: State) {
		self.hide_failed.store(false, Ordering::Release);
		self.desired.send_replace(state);
	}
}

/// Supports both the KWin 6 (`windowList`, `activeWindow`, `desktops`) and KWin 5 APIs.
fn script(state: State, pid: u32) -> String {
	let matches = format!("w.pid === {pid}");
	let (action, on_added) = match state {
		State::Hidden => (
			"skip(w, true); w.minimized = true; matched = true;",
			format!(
				"if (!matched && kwin6) {{
	const onAdded = (w) => {{
		if ({matches}) {{
			skip(w, true); w.minimized = true;
			workspace.windowAdded.disconnect(onAdded);
		}}
	}};
	workspace.windowAdded.connect(onAdded);
}}"
			),
		),
		State::Minimized => ("skip(w, false); w.minimized = true;", String::new()),
		State::Shown => (
			"skip(w, false); w.minimized = false;
		if (!w.onAllDesktops) {
			if (kwin6) w.desktops = [workspace.currentDesktop];
			else w.desktop = workspace.currentDesktop;
		}
		if (kwin6) workspace.activeWindow = w;
		else workspace.activeClient = w;",
			String::new(),
		),
	};
	format!(
		"const kwin6 = typeof workspace.windowList === \"function\";
function skip(w, value) {{
	w.skipTaskbar = value;
	w.skipPager = value;
	w.skipSwitcher = value;
}}
let matched = false;
for (const w of kwin6 ? workspace.windowList() : workspace.clientList()) {{
	if ({matches}) {{
		{action}
	}}
}}
{on_added}
"
	)
}

fn worker_name(pid: u32, worker_id: u64) -> String {
	format!("serein-tray-{pid}-{worker_id}")
}

fn script_paths(dir: &Path, name: &str) -> [PathBuf; 3] {
	[State::Shown, State::Hidden, State::Minimized]
		.map(|state| dir.join(format!("{name}-{}.js", state as u8)))
}

#[allow(clippy::too_many_arguments)]
async fn worker(
	mut changes: watch::Receiver<State>,
	available: Arc<AtomicBool>,
	hide_failed: Arc<AtomicBool>,
	dir: PathBuf,
	pid: u32,
	worker_id: u64,
	wake: Box<dyn Fn() + Send + Sync>,
	connect_budget: Duration,
) {
	if changes.has_changed().is_err() {
		return;
	}
	let name = worker_name(pid, worker_id);
	let paths = script_paths(&dir, &name);
	let deadline = tokio::time::Instant::now() + connect_budget;
	let connected = loop {
		if changes.has_changed().is_err() {
			return;
		}
		let attempt = tokio::time::timeout(TIMEOUT, async {
			let bus = zbus::Connection::session().await?;
			let scripting =
				zbus::Proxy::new(&bus, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting")
					.await?;
			let _: bool = scripting.call("isScriptLoaded", &(name.as_str(),)).await?;
			Ok::<_, Error>((bus, scripting))
		})
		.await;
		match attempt {
			Ok(Ok(connected)) => break Ok(connected),
			failure => {
				let now = tokio::time::Instant::now();
				if now >= deadline {
					break Err(failure);
				}
				let wait = RETRY_INTERVAL.min(deadline.saturating_duration_since(now));
				tokio::select! {
					changed = changes.changed() => {
						if changed.is_err() {
							return;
						}
						let _ = *changes.borrow_and_update();
					}
					() = tokio::time::sleep(wait) => {}
				}
			}
		}
	};
	if changes.has_changed().is_err() {
		return;
	}
	let (bus, scripting) = match connected {
		Ok(connected) => connected,
		Err(failure) => {
			let reason = match failure {
				Ok(Err(error)) => error.to_string(),
				_ => "timed out".into(),
			};
			eprintln!("KWin scripting unavailable ({reason}); Close will minimize instead.");
			return;
		}
	};
	for (state, path) in [State::Shown, State::Hidden, State::Minimized]
		.into_iter()
		.zip(&paths)
	{
		if let Err(error) = std::fs::write(path, script(state, pid)) {
			eprintln!("KWin scripting unavailable ({error}); Close will minimize instead.");
			return;
		}
	}
	available.store(true, Ordering::Release);
	wake();
	let initial = *changes.borrow_and_update();
	if initial != State::Shown {
		let path = &paths[initial as usize];
		apply_state(
			&bus,
			&scripting,
			&name,
			path,
			initial,
			pid,
			&hide_failed,
			wake.as_ref(),
		)
		.await;
	}
	while changes.changed().await.is_ok() {
		let state = *changes.borrow_and_update();
		let path = &paths[state as usize];
		apply_state(
			&bus,
			&scripting,
			&name,
			path,
			state,
			pid,
			&hide_failed,
			wake.as_ref(),
		)
		.await;
	}
	let _ = tokio::time::timeout(
		TIMEOUT,
		scripting.call::<_, _, bool>("unloadScript", &(name.as_str(),)),
	)
	.await;
	for path in &paths {
		let _ = std::fs::remove_file(path);
	}
}

#[allow(clippy::too_many_arguments)]
async fn apply_state(
	bus: &zbus::Connection,
	scripting: &zbus::Proxy<'_>,
	name: &str,
	path: &Path,
	state: State,
	pid: u32,
	hide_failed: &AtomicBool,
	wake: &(dyn Fn() + Send + Sync),
) {
	if !path.exists()
		&& let Err(error) = std::fs::write(path, script(state, pid))
	{
		eprintln!("KWin window hiding failed: {error}");
		if state == State::Hidden {
			hide_failed.store(true, Ordering::Release);
			wake();
		}
		return;
	}
	match tokio::time::timeout(TIMEOUT, run(bus, scripting, name, path)).await {
		Ok(Ok(())) => {}
		Ok(Err(error)) => {
			eprintln!("KWin window hiding failed: {error}");
			if state == State::Hidden {
				hide_failed.store(true, Ordering::Release);
				wake();
			}
		}
		Err(_) => {
			eprintln!("KWin window hiding failed: timed out");
			if state == State::Hidden {
				hide_failed.store(true, Ordering::Release);
				wake();
			}
		}
	}
}

async fn run(
	bus: &zbus::Connection,
	scripting: &zbus::Proxy<'_>,
	name: &str,
	path: &Path,
) -> Result<(), Error> {
	// KWin reads a script asynchronously after `run`, so the previous one is unloaded only now.
	let _: bool = scripting.call("unloadScript", &(name,)).await?;
	let path = path.to_str().ok_or("script path is not UTF-8")?;
	let id: i32 = scripting.call("loadScript", &(path, name)).await?;
	if id < 0 {
		return Err("KWin rejected the script".into());
	}
	// KWin 6 exports loaded scripts below /Scripting, KWin 5 at the root.
	let mut last = None;
	for object in [format!("/Scripting/Script{id}"), format!("/{id}")] {
		let script =
			zbus::Proxy::new(bus, "org.kde.KWin", object.as_str(), "org.kde.kwin.Script").await?;
		match script.call::<_, _, ()>("run", &()).await {
			Ok(()) => return Ok(()),
			Err(error) => last = Some(error),
		}
	}
	Err(last.map_or_else(|| "script not found".into(), Into::into))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn scripts_match_this_window_only() {
		let pid = script(State::Hidden, 42);
		assert!(pid.contains("w.pid === 42"));
		assert!(pid.contains("skip(w, true); w.minimized = true;"));
		assert!(pid.contains("workspace.windowAdded.connect(onAdded)"));
		assert!(pid.contains("workspace.windowAdded.disconnect(onAdded)"));
		let shown = script(State::Shown, 42);
		assert!(shown.contains("workspace.activeWindow = w"));
		assert!(!shown.contains("windowAdded"));
	}

	#[tokio::test]
	async fn dropped_worker_does_not_touch_scripts_and_worker_paths_do_not_collide() {
		let dir = std::env::temp_dir().join(format!("serein-kwin-test-{}", std::process::id()));
		let _ = std::fs::create_dir_all(&dir);
		let first = script_paths(&dir, &worker_name(42, 1));
		let second = script_paths(&dir, &worker_name(42, 2));
		assert_ne!(first, second);

		// Pre-populate files for worker 1 and ensure a dropped worker 1 exits before touching them.
		for path in &first {
			std::fs::write(path, "keep").unwrap();
		}
		let (desired, changes) = watch::channel(State::Shown);
		drop(desired);
		let available = Arc::new(AtomicBool::new(false));
		let hide_failed = Arc::new(AtomicBool::new(false));
		worker(
			changes,
			available.clone(),
			hide_failed,
			dir.clone(),
			42,
			1,
			Box::new(|| {}),
			Duration::from_millis(50),
		)
		.await;
		assert!(!available.load(Ordering::Acquire));
		for path in &first {
			assert_eq!(std::fs::read_to_string(path).unwrap(), "keep");
			let _ = std::fs::remove_file(path);
		}
		let _ = std::fs::remove_dir(&dir);
	}
}
