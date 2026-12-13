use super::{Event, MenuState, Row};
use ksni::{
	TrayMethods,
	menu::{CheckmarkItem, StandardItem},
};
use std::sync::{
	Arc,
	atomic::{AtomicU8, Ordering},
};
use std::time::Duration;
use tokio::sync::{oneshot, watch};

struct Events {
	bits: AtomicU8,
	// Pending -> ready, or permanently unavailable until this registration is replaced.
	availability: AtomicU8,
	wake: Box<dyn Fn() + Send + Sync>,
	restore: Box<dyn Fn() + Send + Sync>,
}

impl Events {
	fn push(&self, event: Event) {
		if event == Event::Unavailable {
			self.availability.store(2, Ordering::Release);
		}
		// A hidden window may receive no frames, so the UI would never see this event.
		if event.restores() {
			(self.restore)();
		}
		if self.bits.fetch_or(event as u8, Ordering::Relaxed) & event as u8 == 0 {
			(self.wake)();
		}
	}
}

/// One cancellable registration on the application's runtime, never a UI-thread D-Bus call.
pub struct Tray {
	events: Arc<Events>,
	menu: watch::Sender<MenuState>,
	light_background: watch::Sender<bool>,
	_stop: oneshot::Sender<()>,
}

impl Tray {
	/// `restore` runs on the tray worker for events that need a visible window, before `wake`.
	pub fn new(
		wake: impl Fn() + Send + Sync + 'static,
		restore: impl Fn() + Send + Sync + 'static,
	) -> Result<Self, &'static str> {
		Self::new_with_wait(wake, restore, Duration::from_secs(3))
	}

	/// Like [`Self::new`], waiting up to `host_wait` for `StatusNotifierWatcher` to appear.
	pub fn new_with_wait(
		wake: impl Fn() + Send + Sync + 'static,
		restore: impl Fn() + Send + Sync + 'static,
		host_wait: Duration,
	) -> Result<Self, &'static str> {
		let runtime = tokio::runtime::Handle::try_current()
			.map_err(|_| "The tray requires the application runtime.")?;
		let events = Arc::new(Events {
			bits: AtomicU8::new(0),
			availability: AtomicU8::new(0),
			wake: Box::new(wake),
			restore: Box::new(restore),
		});
		let (stop, mut stopped) = oneshot::channel();
		let (menu, mut menus) = watch::channel(MenuState::default());
		let (light_background, mut light_backgrounds) = watch::channel(false);
		let worker_events = events.clone();
		runtime.spawn(async move {
			match wait_for_watcher(&mut stopped, host_wait).await {
				WatcherWait::Ready => {}
				WatcherWait::TimedOut => {
					worker_events.push(Event::Unavailable);
					return;
				}
				WatcherWait::Stopped => return,
			}
			let Ok(icon) = image::load_from_memory_with_format(
				include_bytes!("../../../../assets/brand/serein-tray.png"),
				image::ImageFormat::Png,
			) else {
				worker_events.push(Event::Unavailable);
				return;
			};
			let icon = icon.into_rgba8();
			let (width, height) = (icon.width() as i32, icon.height() as i32);
			// Monochrome mark with no plate: keep only the shape and tint for the panel
			// color scheme; hosts that recolor symbolic icons use `icon_name` instead.
			let alpha: Vec<u8> = icon.pixels().map(|pixel| pixel[3]).collect();
			drop(icon);
			let light = *light_backgrounds.borrow_and_update();
			let pixels = super::tint_argb_pixmap(&alpha, light);
			let icon_name = native_symbolic_icon_installed().then(|| ICON_NAME.to_owned());
			let theme_path = icon_name
				.as_deref()
				.and_then(write_symbolic_icon)
				.unwrap_or_default();
			let item = Item {
				events: worker_events.clone(),
				menu: menus.borrow_and_update().clone(),
				pixels,
				size: [width, height],
				icon_name: icon_name.unwrap_or_default(),
				theme_path,
			};
			let registration = item.disable_dbus_name(true).spawn();
			let result = tokio::select! {
				_ = &mut stopped => return,
				result = tokio::time::timeout(Duration::from_secs(3), registration) => result,
			};
			let Ok(Ok(handle)) = result else {
				worker_events.push(Event::Unavailable);
				return;
			};
			// ksni subscribes to watcher changes after registration. Recheck after
			// subscribing so a host lost during registration cannot leave a phantom tray.
			let host_present = tokio::select! {
				_ = &mut stopped => false,
				result = tokio::time::timeout(Duration::from_secs(3), async {
					let bus = zbus::Connection::session().await?;
					let dbus = zbus::fdo::DBusProxy::new(&bus).await?;
					dbus.name_has_owner("org.kde.StatusNotifierWatcher".try_into().unwrap()).await
				}) => matches!(result, Ok(Ok(true))),
			};
			if !host_present || handle.is_closed() {
				worker_events.push(Event::Unavailable);
				let _ = tokio::time::timeout(Duration::from_secs(2), handle.shutdown()).await;
				return;
			}
			if worker_events
				.availability
				.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
				.is_ok()
			{
				(worker_events.wake)();
			}
			loop {
				tokio::select! {
					_ = &mut stopped => break,
					changed = menus.changed() => {
						if changed.is_err() {
							break;
						}
						let next = menus.borrow_and_update().clone();
						// A closed service keeps waiting for the stop above.
						let _ = handle.update(|item: &mut Item| item.menu = next).await;
					}
					changed = light_backgrounds.changed() => {
						if changed.is_err() {
							break;
						}
						let light = *light_backgrounds.borrow_and_update();
						let next = super::tint_argb_pixmap(&alpha, light);
						let _ = handle.update(|item: &mut Item| item.pixels = next).await;
					}
				}
			}
			let _ = tokio::time::timeout(Duration::from_secs(2), handle.shutdown()).await;
		});
		Ok(Self {
			events,
			menu,
			light_background,
			_stop: stop,
		})
	}
	pub fn is_available(&self) -> bool {
		self.events.availability.load(Ordering::Acquire) == 1
	}

	pub fn set_voice_state(&self, _state: super::VoiceState) {}

	pub fn set_light_background(&self, light: bool) {
		self.light_background.send_if_modified(|shown| {
			let changed = *shown != light;
			if changed {
				*shown = light;
			}
			changed
		});
	}

	pub fn set_menu(&self, menu: &super::Menu<'_>) {
		self.menu.send_if_modified(|shown| {
			let changed = !shown.matches(menu);
			if changed {
				*shown = MenuState::new(menu);
			}
			changed
		});
	}

	pub fn take_event(&self) -> Option<Event> {
		[
			Event::Quit,
			Event::Minimize,
			Event::Unavailable,
			Event::Show,
			Event::ToggleMute,
			Event::ToggleDeafen,
			Event::Disconnect,
		]
		.into_iter()
		.find(|event| {
			self.events
				.bits
				.fetch_and(!(*event as u8), Ordering::Relaxed)
				& *event as u8
				!= 0
		})
	}
}

/// Symbolic icon name; Plasma recolors these to match the panel, so the tray mark follows
/// the shell's own foreground colour like a native icon.
const ICON_NAME: &str = "serein-symbolic";

fn safe_icon_id(id: &str) -> Option<&str> {
	if id.is_empty() || id.len() > 120 || id.contains("..") {
		return None;
	}
	let mut bytes = id.bytes();
	let first = bytes.next()?;
	if !first.is_ascii_alphanumeric() {
		return None;
	}
	if bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')) {
		Some(id)
	} else {
		None
	}
}

fn native_symbolic_icon_installed() -> bool {
	fn data_dirs() -> Vec<std::path::PathBuf> {
		let mut dirs = Vec::new();
		if let Some(path) = std::env::var_os("XDG_DATA_HOME")
			.map(std::path::PathBuf::from)
			.filter(|path| path.is_absolute())
		{
			dirs.push(path);
		} else if let Some(home) = std::env::var_os("HOME")
			.map(std::path::PathBuf::from)
			.filter(|path| path.is_absolute())
		{
			dirs.push(home.join(".local/share"));
		}
		// XDG treats an empty XDG_DATA_DIRS like an unset one.
		match std::env::var_os("XDG_DATA_DIRS").filter(|list| !list.is_empty()) {
			Some(list) => {
				dirs.extend(std::env::split_paths(&list).filter(|path| path.is_absolute()))
			}
			None => {
				dirs.push(std::path::PathBuf::from("/usr/local/share"));
				dirs.push(std::path::PathBuf::from("/usr/share"));
			}
		}
		dirs
	}

	data_dirs().into_iter().any(|dir| {
		let Ok(sizes) = std::fs::read_dir(dir.join("icons/hicolor")) else {
			return false;
		};
		sizes.take(64).flatten().any(|size| {
			let apps = size.path().join("apps");
			["svg", "png"]
				.into_iter()
				.any(|ext| apps.join(format!("{ICON_NAME}.{ext}")).is_file())
		})
	})
}

/// Write the mark as a symbolic SVG into a private runtime directory and return that
/// directory, to be advertised as the item's icon theme path.
fn write_symbolic_icon(icon_name: &str) -> Option<String> {
	use std::os::unix::fs::DirBuilderExt as _;
	let stem = icon_name.strip_suffix("-symbolic")?;
	safe_icon_id(stem)?;
	let base = std::env::var_os("XDG_RUNTIME_DIR")
		.map(std::path::PathBuf::from)
		.filter(|path| path.is_absolute())?;
	let directory = base.join("serein-tray-icons");
	std::fs::DirBuilder::new()
		.recursive(true)
		.mode(0o700)
		.create(&directory)
		.ok()?;
	let svg = recolorable_svg(include_str!("../../../../assets/brand/serein-mark.svg"));
	std::fs::write(directory.join(format!("{icon_name}.svg")), svg).ok()?;
	directory.to_str().map(str::to_owned)
}

/// GTK hosts recolor any `-symbolic` icon. Plasma only rewrites this stylesheet, and paints
/// the fill as authored otherwise, which left a dark mark on a dark panel. The grey is what
/// hosts that recolor nothing show.
fn recolorable_svg(mark: &str) -> String {
	mark.replace(
		"fill=\"#fff\"",
		"fill=\"currentColor\" class=\"ColorScheme-Text\"",
	)
		.replacen(
			"<path",
			"<style id=\"current-color-scheme\" type=\"text/css\">.ColorScheme-Text { color: #bebebe; }</style>\n<path",
			1,
		)
}

struct Item {
	events: Arc<Events>,
	menu: MenuState,
	pixels: Vec<u8>,
	size: [i32; 2],
	icon_name: String,
	theme_path: String,
}

impl ksni::Tray for Item {
	fn id(&self) -> String {
		"serein".into()
	}
	fn title(&self) -> String {
		"Serein".into()
	}
	fn icon_name(&self) -> String {
		// Empty when no host theme icon exists. The pixmap then carries the mark.
		self.icon_name.clone()
	}
	fn icon_theme_path(&self) -> String {
		self.theme_path.clone()
	}
	fn icon_pixmap(&self) -> Vec<ksni::Icon> {
		vec![ksni::Icon {
			width: self.size[0],
			height: self.size[1],
			data: self.pixels.clone(),
		}]
	}
	fn activate(&mut self, _x: i32, _y: i32) {
		self.events.push(Event::Show);
	}
	fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
		self.menu
			.rows()
			.into_iter()
			.map(|row| match row {
				Row::Separator => ksni::MenuItem::Separator,
				Row::Info(text) => StandardItem {
					// A lone underscore would otherwise mark an access key.
					label: text.replace('_', "__"),
					enabled: false,
					..Default::default()
				}
				.into(),
				Row::Action {
					label,
					event,
					checked: Some(checked),
					enabled,
				} => CheckmarkItem {
					label: label.into(),
					enabled,
					checked,
					activate: Box::new(move |item: &mut Self| item.events.push(event)),
					..Default::default()
				}
				.into(),
				Row::Action {
					label,
					event,
					checked: None,
					enabled,
				} => StandardItem {
					label: label.into(),
					enabled,
					activate: Box::new(move |item: &mut Self| item.events.push(event)),
					..Default::default()
				}
				.into(),
			})
			.collect()
	}
	fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
		self.events.push(Event::Unavailable);
		false
	}
}

enum WatcherWait {
	Ready,
	TimedOut,
	Stopped,
}

async fn wait_for_watcher(stopped: &mut oneshot::Receiver<()>, host_wait: Duration) -> WatcherWait {
	const POLL_INTERVAL: Duration = Duration::from_millis(250);
	let deadline = tokio::time::Instant::now() + host_wait;
	loop {
		let check = tokio::select! {
			_ = &mut *stopped => return WatcherWait::Stopped,
			result = tokio::time::timeout(Duration::from_secs(3), async {
				let bus = zbus::Connection::session().await?;
				let dbus = zbus::fdo::DBusProxy::new(&bus).await?;
				dbus.name_has_owner("org.kde.StatusNotifierWatcher".try_into().unwrap()).await
			}) => result,
		};
		if matches!(check, Ok(Ok(true))) {
			return WatcherWait::Ready;
		}
		let now = tokio::time::Instant::now();
		if now >= deadline {
			return WatcherWait::TimedOut;
		}
		let wait = POLL_INTERVAL.min(deadline.saturating_duration_since(now));
		tokio::select! {
			_ = &mut *stopped => return WatcherWait::Stopped,
			() = tokio::time::sleep(wait) => {}
		}
	}
}
