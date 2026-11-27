//! One running client per user session. A second launch asks the running client to show its
//! window and exits, instead of starting another tray-resident instance.

use std::sync::{
	Arc,
	atomic::{AtomicBool, Ordering},
};

#[cfg(all(
	any(target_os = "windows", target_os = "linux"),
	not(feature = "development-data")
))]
const NAME: &str = "cz.viceverse.serein";
#[cfg(all(
	any(target_os = "windows", target_os = "linux"),
	feature = "development-data"
))]
const NAME: &str = "cz.viceverse.serein.development";

pub enum Launch {
	Primary(Instance),
	/// Another instance owns this session and was asked to show itself.
	Forwarded,
}

/// Owns this session's instance claim; pending show requests are read by the UI.
#[derive(Default)]
pub struct Instance {
	requested: Arc<AtomicBool>,
	#[cfg(target_os = "windows")]
	event: Option<win::Event>,
	#[cfg(target_os = "linux")]
	listener: Option<std::os::unix::net::UnixListener>,
	#[cfg(target_os = "linux")]
	socket: Option<linux::Socket>,
}

/// Claims this session. A failed claim never blocks startup; it only allows duplicates.
pub fn claim() -> Launch {
	#[cfg(target_os = "windows")]
	return match win::claim() {
		Some(event) => Launch::Primary(Instance {
			event,
			..Instance::default()
		}),
		None => Launch::Forwarded,
	};
	#[cfg(target_os = "linux")]
	return match linux::path().map(|path| linux::claim(&path)) {
		Some(Some(Some((listener, socket)))) => Launch::Primary(Instance {
			listener: Some(listener),
			socket: Some(socket),
			..Instance::default()
		}),
		Some(None) => Launch::Forwarded,
		Some(Some(None)) | None => Launch::Primary(Instance::default()),
	};
	#[cfg(not(any(target_os = "windows", target_os = "linux")))]
	Launch::Primary(Instance::default())
}

impl Instance {
	/// Starts answering later launches. `restore` runs off the UI thread before `wake`, for
	/// compositors that send no frames to a hidden window.
	pub fn listen(
		&mut self,
		_window: Arc<winit::window::Window>,
		restore: impl Fn() + Send + Sync + 'static,
		wake: impl Fn() + Send + Sync + 'static,
	) {
		let requested = self.requested.clone();
		let request = move || {
			restore();
			requested.store(true, Ordering::Release);
			wake();
		};
		#[cfg(target_os = "windows")]
		if let Some(event) = self.event.take() {
			event.listen(request);
		}
		#[cfg(target_os = "linux")]
		if let Some(listener) = self.listener.take() {
			linux::listen(listener, request);
		}
		#[cfg(not(any(target_os = "windows", target_os = "linux")))]
		let _ = request;
	}

	/// Whether another launch asked to show the window since the last call.
	pub fn take_show_request(&self) -> bool {
		self.requested.swap(false, Ordering::AcqRel)
	}

	/// Gives up the claim when shutdown begins. A shutdown that then hangs, such as a media
	/// driver's exit handler, would otherwise keep accepting and swallowing later launches.
	pub fn release(&mut self) {
		#[cfg(target_os = "linux")]
		if let Some(socket) = self.socket.take() {
			socket.remove();
		}
	}
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod win {
	use windows::{
		Win32::{
			Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0},
			System::Threading::{
				CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent,
				WaitForSingleObject,
			},
			UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow},
		},
		core::HSTRING,
	};

	/// A named auto-reset event in this logon session; it disappears with its last handle.
	pub struct Event(HANDLE);
	// SAFETY: kernel event handles may be waited on and closed from any thread.
	unsafe impl Send for Event {}

	fn name() -> HSTRING {
		HSTRING::from(format!("Local\\{}.show", super::NAME))
	}

	/// `None` when another instance owns the event and was signalled.
	pub fn claim() -> Option<Option<Event>> {
		let name = name();
		// SAFETY: the name outlives the call; default security keeps the event per-session.
		let Ok(handle) = (unsafe { CreateEventW(None, false, false, &name) }) else {
			return Some(None);
		};
		// SAFETY: read immediately after the CreateEventW call that set it.
		if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
			return Some(Some(Event(handle)));
		}
		// SAFETY: closes only the duplicate handle opened above.
		let _ = unsafe { CloseHandle(handle) };
		// SAFETY: the name outlives the call and the returned handle is closed below.
		let Ok(existing) = (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, &name) }) else {
			return Some(None);
		};
		// SAFETY: this launch was started by the user, so it may lend foreground rights to the
		// running instance before waking it; `existing` is a valid event handle.
		unsafe {
			let _ = AllowSetForegroundWindow(ASFW_ANY);
			let _ = SetEvent(existing);
			let _ = CloseHandle(existing);
		}
		None
	}

	impl Event {
		fn wait(&self) -> bool {
			// SAFETY: the handle stays open for the process lifetime of the waiting thread.
			unsafe { WaitForSingleObject(self.0, INFINITE) == WAIT_OBJECT_0 }
		}
		pub fn listen(self, request: impl Fn() + Send + 'static) {
			let _ = std::thread::Builder::new()
				.name("serein-instance".into())
				.spawn(move || {
					while self.wait() {
						request();
					}
				});
		}
	}
}

#[cfg(target_os = "linux")]
mod linux {
	use std::{
		io::ErrorKind,
		os::unix::{
			fs::MetadataExt,
			net::{UnixListener, UnixStream},
		},
		path::{Path, PathBuf},
	};

	/// The socket file this instance bound, identified so a release never removes a newer
	/// instance's socket at the same path.
	pub struct Socket {
		path: PathBuf,
		inode: (u64, u64),
	}

	impl Socket {
		pub fn remove(self) {
			if inode(&self.path) == Some(self.inode) {
				let _ = std::fs::remove_file(&self.path);
			}
		}
	}

	fn inode(path: &Path) -> Option<(u64, u64)> {
		let metadata = std::fs::symlink_metadata(path).ok()?;
		Some((metadata.dev(), metadata.ino()))
	}

	/// The per-user runtime directory is private to this user, so only their launches connect.
	pub fn path() -> Option<PathBuf> {
		let directory = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
		directory
			.is_absolute()
			.then(|| directory.join(format!("{}.sock", super::NAME)))
	}

	/// `None` when a running instance accepted the connection, which is its show request.
	pub fn claim(path: &Path) -> Option<Option<(UnixListener, Socket)>> {
		let bind = || {
			let listener = UnixListener::bind(path)?;
			let inode = inode(path).ok_or(ErrorKind::NotFound)?;
			let path = path.to_owned();
			Ok::<_, std::io::Error>((listener, Socket { path, inode }))
		};
		match bind() {
			Ok(claim) => Some(Some(claim)),
			Err(error) if error.kind() == ErrorKind::AddrInUse => {
				if UnixStream::connect(path).is_ok() {
					return None;
				}
				// A crashed instance left its socket behind.
				let _ = std::fs::remove_file(path);
				Some(bind().ok())
			}
			Err(_) => Some(None),
		}
	}

	pub fn listen(listener: UnixListener, request: impl Fn() + Send + 'static) {
		let _ = std::thread::Builder::new()
			.name("serein-instance".into())
			.spawn(move || {
				// Connections carry no data; accepting one is the request.
				for stream in listener.incoming() {
					if stream.is_ok() {
						request();
					}
				}
			});
	}

	#[cfg(test)]
	mod tests {
		use super::*;

		#[test]
		fn a_released_claim_stops_taking_launches_but_keeps_a_newer_socket() {
			let mut random = [0_u8; 8];
			getrandom::fill(&mut random).unwrap();
			let root =
				std::env::temp_dir().join(format!("serein-{:x}", u64::from_le_bytes(random)));
			std::fs::create_dir(&root).unwrap();
			let path = root.join("instance.sock");
			// A process stuck in shutdown keeps its listener open without accepting; the
			// kernel backlog still completes connections, so launches were forwarded to it.
			let (_stuck, stuck) = claim(&path).unwrap().unwrap();
			assert!(claim(&path).is_none());
			stuck.remove();
			let (_current, current) = claim(&path).unwrap().unwrap();
			// A claim whose file was replaced must leave the newer instance's socket alone.
			std::fs::remove_file(&path).unwrap();
			let (_newer, _) = claim(&path).unwrap().unwrap();
			current.remove();
			assert!(claim(&path).is_none());
			std::fs::remove_dir_all(&root).unwrap();
		}
	}
}
