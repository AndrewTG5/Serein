use crate::screen::{AudioChunk, MAX_AUDIO_SAMPLES};
use std::sync::{
	Arc,
	atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
};
use tokio::sync::mpsc::Sender;

#[cfg(target_os = "windows")]
use std::borrow::Cow;

/// The worker that captures system audio for one screen share. Dropping it stops and joins
/// the worker.
#[cfg(target_os = "windows")]
pub(super) struct Audio {
	thread: Option<std::thread::JoinHandle<()>>,
	stop: Arc<AtomicBool>,
	failed: Arc<AtomicBool>,
	/// First Windows error code that ended capture, 0 when none.
	code: Arc<AtomicI32>,
}

#[cfg(target_os = "windows")]
impl Audio {
	/// Starts capture and waits for the first sign that audio can flow. Sharing a window
	/// captures only that window's application, as Discord does; `window_process` is its
	/// process, and anything else captures every other application. A startup failure
	/// names the Windows error code when the worker recorded one.
	pub(super) fn start(
		send: Sender<AudioChunk>,
		stop: Arc<AtomicBool>,
		ready: Arc<AtomicBool>,
		active: Arc<AtomicBool>,
		audio_epoch: Arc<AtomicU64>,
		window_process: Option<u32>,
	) -> Result<Self, Cow<'static, str>> {
		let failed = Arc::new(AtomicBool::new(false));
		let code = Arc::new(AtomicI32::new(0));
		let input = Samples {
			send,
			stop: stop.clone(),
			ready,
			active,
			epoch: audio_epoch,
			failed: failed.clone(),
			code: code.clone(),
		};
		let (started, result) = std::sync::mpsc::sync_channel(1);
		let thread = std::thread::Builder::new()
			.name("screen-audio".into())
			.spawn(move || {
				if let Err(error) = native::run(&input, started, window_process) {
					native::abort(&input, error.code().0);
				}
			})
			.map_err(|_| Cow::Borrowed("System audio worker could not start"))?;
		let audio = Self {
			thread: Some(thread),
			stop,
			failed,
			code,
		};
		match result.recv_timeout(std::time::Duration::from_secs(4)) {
			Ok(()) => Ok(audio),
			// Still starting: the share goes ahead and the audio joins in when Windows is ready.
			// A start that never succeeds ends the share through `failed()` with its reason.
			Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(audio),
			Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
				// The worker gave up and is ending. Dropping `audio` joins it, which makes the
				// error code it recorded final before the code is read.
				let code = audio.code.clone();
				drop(audio);
				Err(native::describe(
					"System audio could not start",
					code.load(Ordering::Acquire),
				))
			}
		}
	}

	/// The status text for a stopped capture, with the Windows error code when one is known.
	pub(super) fn failure(&self) -> Cow<'static, str> {
		native::describe(
			"System audio capture stopped",
			self.code.load(Ordering::Acquire),
		)
	}

	/// Whether capture has failed or its worker has ended.
	pub(super) fn failed(&self) -> bool {
		self.failed.load(Ordering::Acquire)
			|| self
				.thread
				.as_ref()
				.is_some_and(std::thread::JoinHandle::is_finished)
	}
}

#[cfg(target_os = "windows")]
impl Drop for Audio {
	/// Stops the worker and waits for it, so no capture outlives the share.
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Release);
		if let Some(thread) = self.thread.take() {
			let _ = thread.join();
		}
	}
}

// Windows 11 process loopback keeps Serein's own playback out of shared audio:
//
// * Sharing a window captures only that window's process tree (`INCLUDE`).
// * Otherwise capture activates one process loopback excluding Serein's process tree (`EXCLUDE`).
//
// WASAPI owns each packet until ReleaseBuffer. COM and capture objects stay on the worker
// that created them.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod native {
	use super::*;
	use crate::diagnostics::{Metrics, Scope, Stage};
	use std::{
		collections::HashMap,
		mem::{ManuallyDrop, size_of},
		os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
		sync::{
			Mutex,
			mpsc::{SyncSender, sync_channel},
		},
		time::{Duration, Instant},
	};
	use windows::{
		Win32::{
			Foundation::{E_FAIL, ERROR_NO_MORE_FILES, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
			Media::Audio::*,
			System::{
				Com::{
					BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
					StructuredStorage::{
						PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
					},
				},
				Diagnostics::ToolHelp::{
					CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
					TH32CS_SNAPPROCESS,
				},
				Threading::{
					CreateEventW, OpenProcess, PROCESS_NAME_WIN32,
					PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
					WaitForSingleObject,
				},
				Variant::VT_BLOB,
			},
		},
		core::{HRESULT, Interface, PWSTR, Ref, Result, implement},
	};

	/// How long one process loopback activation may take; a request given up early stays queued in
	/// the audio service, so waiting it out is faster than asking again.
	const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(20);
	/// How long audio may keep failing to start for no specific reason before the share stops.
	const STARTUP_PATIENCE: Duration = Duration::from_secs(45);

	/// Records the first native error and stops the share's audio, so a mixer that is still
	/// running cannot keep sending silence after capture has failed.
	pub(super) fn abort(input: &Samples, code: i32) {
		// Keep the first specific cause; an earlier failure may already have set one.
		let _ = input
			.code
			.compare_exchange(0, code, Ordering::AcqRel, Ordering::Acquire);
		input.failed.store(true, Ordering::Release);
		input.stop.store(true, Ordering::Release);
	}

	/// `what`, then the Windows error code when one is known, then how to get audio working.
	pub(super) fn describe(what: &str, code: i32) -> Cow<'static, str> {
		const ADVICE: &str = "check your output device or share without audio";
		// E_FAIL is this module's "no specific cause", so it says nothing worth showing.
		if code == 0 || code == E_FAIL.0 {
			Cow::Owned(format!("{what}; {ADVICE}"))
		} else {
			Cow::Owned(format!("{what} (error 0x{:08X}); {ADVICE}", code as u32))
		}
	}

	/// The executable file name of `pid`, used to detect UWP host frames.
	fn image_name(pid: u32) -> String {
		let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
		else {
			return "unknown".into();
		};
		// The owned handle closes the process handle on every path.
		let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
		let mut buffer = [0_u16; 260];
		let mut length = buffer.len() as u32;
		let read = unsafe {
			QueryFullProcessImageNameW(
				HANDLE(process.as_raw_handle()),
				PROCESS_NAME_WIN32,
				PWSTR(buffer.as_mut_ptr()),
				&mut length,
			)
		};
		if read.is_err() {
			return "unknown".into();
		}
		let path = String::from_utf16_lossy(&buffer[..length as usize]);
		path.rsplit('\\').next().unwrap_or("unknown").to_owned()
	}

	/// Where capture buffers go and when a capture must stop.
	trait Sink {
		/// Whether capture must end: the share stopped, failed or went away.
		fn stopped(&self) -> bool;
		/// The current encryption generation; audio is only accepted for the generation it was
		/// captured under.
		fn epoch(&self) -> u64;
		/// Hands over captured samples, returning whether they were accepted.
		fn push(&self, data: &[f32], epoch: u64) -> bool;
		/// The capture client started delivering.
		fn running(&self) {}
		/// Whether capture must be recreated when the encryption generation changes.
		fn restarts_on_epoch(&self) -> bool {
			true
		}
		/// How long activating the capture may take before it counts as failed.
		fn activation_timeout(&self) -> Duration {
			ACTIVATION_TIMEOUT
		}
	}

	/// A share's audio that is captured by one client for as long as it lives: it is not
	/// recreated when the encryption generation changes, because each packet is labeled with the
	/// generation current when it arrives.
	struct Steady<'a> {
		inner: &'a Samples,
		timeout: Duration,
	}

	impl Sink for Steady<'_> {
		fn stopped(&self) -> bool {
			self.inner.stopped()
		}
		fn epoch(&self) -> u64 {
			self.inner.epoch()
		}
		fn push(&self, data: &[f32], epoch: u64) -> bool {
			self.inner.push_at(data, epoch)
		}
		fn restarts_on_epoch(&self) -> bool {
			false
		}
		fn activation_timeout(&self) -> Duration {
			self.timeout
		}
	}

	/// Opt-in diagnostics line saying which capture strategy a share ended up with.
	fn note_mode(mode: &str) {
		if std::env::var_os("SEREIN_VOICE_DIAGNOSTICS").is_some_and(|value| value == "1") {
			eprintln!("[Serein voice Screen] audio_mode={mode}");
		}
	}

	impl Sink for Samples {
		/// Whether the share's audio was stopped or its receiver closed.
		fn stopped(&self) -> bool {
			self.stop.load(Ordering::Acquire) || self.send.is_closed()
		}
		/// The share's current encryption generation.
		fn epoch(&self) -> u64 {
			self.epoch.load(Ordering::Acquire)
		}
		/// Sends samples straight to the stream.
		fn push(&self, data: &[f32], epoch: u64) -> bool {
			self.push_at(data, epoch)
		}
	}

	/// A process and every ancestor the snapshot's parent links lead to, nearest first. The walk
	/// ends at a process with no parent link, or before it would revisit one. Windows keeps
	/// stale parent ids, so after id reuse the links can loop, and a loop lists each member once.
	fn lineage(pid: u32, parents: &HashMap<u32, u32>) -> Vec<u32> {
		let mut chain = vec![pid];
		let mut current = pid;
		while let Some(&parent) = parents.get(&current) {
			if parent == 0 || chain.contains(&parent) {
				break;
			}
			chain.push(parent);
			current = parent;
		}
		chain
	}

	/// Whether `pid` is `ancestor` or one of its descendants, by the snapshot's parent links.
	fn within_tree(pid: u32, ancestor: u32, parents: &HashMap<u32, u32>) -> bool {
		lineage(pid, parents).contains(&ancestor)
	}

	/// Signals that an asynchronous audio interface activation has completed.
	#[implement(IActivateAudioInterfaceCompletionHandler)]
	struct Completion {
		send: SyncSender<()>,
		// Keep the activation blob alive even if cancellation wins the completion race.
		_params: Arc<AUDIOCLIENT_ACTIVATION_PARAMS>,
	}

	impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
		/// Wakes the waiting activation; the result itself is read from the operation.
		fn ActivateCompleted(
			&self,
			_: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
		) -> Result<()> {
			let _ = self.send.try_send(());
			Ok(())
		}
	}

	/// Process loopback activation parameters for `pid` in the given include or exclude mode.
	fn activation_params(pid: u32, mode: PROCESS_LOOPBACK_MODE) -> AUDIOCLIENT_ACTIVATION_PARAMS {
		AUDIOCLIENT_ACTIVATION_PARAMS {
			ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
			Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
				ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
					TargetProcessId: pid,
					ProcessLoopbackMode: mode,
				},
			},
		}
	}

	/// Captures system audio for the share until it stops. An error means capture failed;
	/// the caller records it.
	pub(super) fn run(
		input: &Samples,
		started: SyncSender<()>,
		window_process: Option<u32>,
	) -> Result<()> {
		// This dedicated thread initializes and releases all COM objects in one MTA.
		unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
		let result = if let Some(pid) = window_process.filter(|&pid| shareable_window(pid)) {
			// A window share carries that application's audio and nothing else.
			application_tree(input, started, pid)
		} else {
			note_mode("exclude");
			exclude_tree(input, started)
		};
		unsafe { CoUninitialize() };
		result
	}

	/// Whether a window's process can be captured alone: it is neither Serein, nor something
	/// Serein runs under, nor inside Serein, so its tree cannot carry Serein's own playback. When
	/// the process list cannot be read this is false and the share captures other applications.
	/// Store apps' windows belong to ApplicationFrameHost, which plays nothing itself, so they
	/// also capture other applications instead of sharing silence.
	fn shareable_window(pid: u32) -> bool {
		if image_name(pid).eq_ignore_ascii_case("ApplicationFrameHost.exe") {
			return false;
		}
		let Ok(parents) = process_parents() else {
			return false;
		};
		let ours = std::process::id();
		pid != 0 && !lineage(ours, &parents).contains(&pid) && !within_tree(pid, ours, &parents)
	}

	/// Captures one application's process tree for a window share, restarting across encryption
	/// generations. Once capture has worked, a failure is retried: the application may restart.
	fn application_tree(input: &Samples, started: SyncSender<()>, pid: u32) -> Result<()> {
		let mut started = Some(started);
		let begun = Instant::now();
		let steady = Steady {
			inner: input,
			timeout: ACTIVATION_TIMEOUT,
		};
		note_mode("application");
		while !input.stopped() {
			match capture(
				&steady,
				pid,
				PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
				&mut started,
			) {
				Ok(()) => {}
				// A specific refusal is final, but only while capture has never started: `started`
				// is read after the call, so a failure after a successful start is retried.
				// A slow or busy audio service is waited out, up to the patience, because
				// activation succeeds on a later try.
				Err(error)
					if started.is_some()
						&& (error.code() != E_FAIL || begun.elapsed() >= STARTUP_PATIENCE) =>
				{
					return Err(error);
				}
				// Later failures wait for the application to come back.
				Err(_) => std::thread::sleep(Duration::from_millis(250)),
			}
		}
		Ok(())
	}

	/// One loopback of everything except Serein's process tree.
	fn exclude_tree(input: &Samples, started: SyncSender<()>) -> Result<()> {
		let mut started = Some(started);
		while !input.stopped() {
			capture(
				input,
				std::process::id(),
				PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
				&mut started,
			)?;
		}
		Ok(())
	}

	/// A snapshot of every process's parent id. A snapshot that cannot be taken or read in full
	/// is an error, because a missing link could let Serein's own audio through.
	fn process_parents() -> Result<HashMap<u32, u32>> {
		let mut parents = HashMap::new();
		let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)? };
		// The owned handle closes the snapshot on every path.
		let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot.0) };
		let handle = HANDLE(snapshot.as_raw_handle());
		// PROCESSENTRY32W is plain data for which all-zero is valid; dwSize is the version tag.
		let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
		entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
		unsafe { Process32FirstW(handle, &mut entry)? };
		loop {
			parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
			match unsafe { Process32NextW(handle, &mut entry) } {
				Ok(()) => {}
				// The list ends with ERROR_NO_MORE_FILES; any other error is a truncated snapshot.
				Err(error) if error.code() == HRESULT::from_win32(ERROR_NO_MORE_FILES.0) => break,
				Err(error) => return Err(error),
			}
		}
		Ok(parents)
	}

	/// Activates a process loopback audio client, waiting up to `ACTIVATION_TIMEOUT` and giving up early when the
	/// sink stops. The Windows error from a refused activation is returned unchanged.
	fn activate(sink: &dyn Sink, pid: u32, mode: PROCESS_LOOPBACK_MODE) -> Result<IAudioClient> {
		static ACTIVATING: Mutex<()> = Mutex::new(());
		let _turn = loop {
			match ACTIVATING.try_lock() {
				Ok(guard) => break guard,
				Err(std::sync::TryLockError::Poisoned(poisoned)) => {
					break poisoned.into_inner();
				}
				Err(std::sync::TryLockError::WouldBlock) => {
					if sink.stopped() {
						return Err(E_FAIL.into());
					}
					std::thread::sleep(Duration::from_millis(20));
				}
			}
		};
		let params = Arc::new(activation_params(pid, mode));
		let (send, done) = sync_channel(1);
		let completion: IActivateAudioInterfaceCompletionHandler = Completion {
			send,
			_params: params.clone(),
		}
		.into();
		// The blob points into `params`; PROPVARIANT's Rust Drop would call
		// PropVariantClear and try to free that Arc allocation with CoTaskMemFree.
		// The completion handler owns `params` for the whole async activation.
		let variant = ManuallyDrop::new(PROPVARIANT {
			Anonymous: PROPVARIANT_0 {
				Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
					vt: VT_BLOB,
					Anonymous: PROPVARIANT_0_0_0 {
						blob: BLOB {
							cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
							pBlobData: Arc::as_ptr(&params).cast_mut().cast(),
						},
					},
					..Default::default()
				}),
			},
		});
		// The native operation retains the agile completion handler and its immutable blob.
		let operation = unsafe {
			ActivateAudioInterfaceAsync(
				VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
				&IAudioClient::IID,
				Some(&*variant),
				&completion,
			)?
		};
		let deadline = Instant::now() + sink.activation_timeout();
		loop {
			if sink.stopped() || Instant::now() >= deadline {
				return Err(E_FAIL.into());
			}
			if done.recv_timeout(Duration::from_millis(50)).is_ok() {
				break;
			}
		}
		let mut status = HRESULT(0);
		let mut activated = None;
		// Completion has fired; GetActivateResult returns an owned COM reference.
		unsafe { operation.GetActivateResult(&mut status, &mut activated)? };
		drop(operation);
		status.ok()?;
		activated.ok_or(E_FAIL)?.cast()
	}

	/// Captures one process loopback into the sink until the sink stops or its encryption
	/// generation changes, which returns `Ok` so the caller can start a fresh capture.
	fn capture(
		sink: &dyn Sink,
		pid: u32,
		mode: PROCESS_LOOPBACK_MODE,
		started: &mut Option<SyncSender<()>>,
	) -> Result<()> {
		if sink.stopped() {
			return Err(E_FAIL.into());
		}
		let event = unsafe { CreateEventW(None, false, false, None)? };
		// Created before the client so it stays open until the client's COM references are released.
		let event = unsafe { OwnedHandle::from_raw_handle(event.0) };
		let client = activate(sink, pid, mode)?;
		if sink.stopped() {
			return Err(E_FAIL.into());
		}
		let format = WAVEFORMATEX {
			wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
			nChannels: 2,
			nSamplesPerSec: 48_000,
			nAvgBytesPerSec: 48_000 * 8,
			nBlockAlign: 8,
			wBitsPerSample: 32,
			cbSize: 0,
		};
		// Native conversion gives stereo 48 kHz independently of physical output formats.
		unsafe {
			client.Initialize(
				AUDCLNT_SHAREMODE_SHARED,
				AUDCLNT_STREAMFLAGS_LOOPBACK
					| AUDCLNT_STREAMFLAGS_EVENTCALLBACK
					| AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
				0,
				0,
				&format,
				None,
			)?;
		}
		if unsafe { client.GetBufferSize()? } as usize > MAX_AUDIO_SAMPLES / 2 {
			return Err(E_FAIL.into());
		}
		let capture: IAudioCaptureClient = unsafe { client.GetService()? };
		unsafe { client.SetEventHandle(HANDLE(event.as_raw_handle()))? };
		if sink.stopped() {
			return Err(E_FAIL.into());
		}
		let epoch = sink.epoch();
		let mut metrics = Metrics::new(Scope::ScreenAudio);
		metrics.checkpoint();
		let start = metrics.start();
		unsafe { client.Start()? };
		metrics.finish(Stage::CaptureRestart, start);
		metrics.checkpoint();
		sink.running();
		if let Some(started) = started.take() {
			let _ = started.try_send(());
		}
		let result = packets(sink, &capture, &event, epoch, &mut metrics);
		// Always stop before releasing the capture client and event, including packet errors.
		let stopped = unsafe { client.Stop() };
		result.and(stopped)
	}

	/// Drains capture packets into the sink in bounded batches until it stops or the epoch
	/// changes. A malformed packet is an error.
	fn packets(
		sink: &dyn Sink,
		capture: &IAudioCaptureClient,
		event: &OwnedHandle,
		epoch: u64,
		metrics: &mut Metrics,
	) -> Result<()> {
		while !sink.stopped() {
			if sink.restarts_on_epoch() && sink.epoch() != epoch {
				// Stop/Reset/Start can leave process loopback permanently empty on Windows.
				// Recreate it instead; the old client's immutable epoch prevents buffered
				// audio from being relabeled across the encryption transition.
				metrics.poll(true, 0, false, 0);
				metrics.checkpoint();
				return Ok(());
			}
			match unsafe { WaitForSingleObject(HANDLE(event.as_raw_handle()), 50) } {
				WAIT_TIMEOUT => {
					metrics.poll(false, 0, true, 0);
					continue;
				}
				WAIT_OBJECT_0 => {}
				_ => return Err(E_FAIL.into()),
			}
			let mut dropped = 0;
			// Bound work per wakeup as well as the bytes in each packet.
			for _ in 0..32 {
				if sink.stopped() || unsafe { capture.GetNextPacketSize()? } == 0 {
					break;
				}
				let start = metrics.start();
				let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
				unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)? };
				metrics.finish(Stage::CaptureRead, start);
				let count = (frames as usize).saturating_mul(2);
				let valid = count <= MAX_AUDIO_SAMPLES
					&& (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0
						|| (!data.is_null() && data.align_offset(align_of::<f32>()) == 0));
				// A lane that never restarts labels each packet with the generation current now.
				let epoch = if sink.restarts_on_epoch() {
					epoch
				} else {
					sink.epoch()
				};
				if valid && count != 0 {
					let start = metrics.start();
					let queued = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
						sink.push(&[0.0; MAX_AUDIO_SAMPLES][..count], epoch)
					} else {
						// WASAPI guarantees frames of the initialized format until ReleaseBuffer.
						sink.push(
							unsafe { std::slice::from_raw_parts(data.cast::<f32>(), count) },
							epoch,
						)
					};
					if queued {
						metrics.finish(Stage::CaptureQueue, start);
					} else {
						dropped += 1;
					}
				}
				unsafe { capture.ReleaseBuffer(frames)? };
				if !valid {
					return Err(E_FAIL.into());
				}
			}
			metrics.poll(false, dropped, false, 0);
		}
		Ok(())
	}

	#[cfg(test)]
	mod tests {
		use super::*;

		/// Include and exclude requests must reach the activation parameters unchanged.
		#[test]
		fn activation_selects_the_requested_loopback_mode() {
			let params = activation_params(42, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE);
			assert_eq!(
				params.ActivationType,
				AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK
			);
			let process = unsafe { params.Anonymous.ProcessLoopbackParams };
			assert_eq!(process.TargetProcessId, 42);
			assert_eq!(
				process.ProcessLoopbackMode,
				PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
			);
			let include = activation_params(7, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE);
			let process = unsafe { include.Anonymous.ProcessLoopbackParams };
			assert_eq!(
				process.ProcessLoopbackMode,
				PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
			);
		}
	}
}

/// The share's audio handoff: the stream sender plus the flags that gate and end capture.
#[derive(Clone)]
struct Samples {
	send: Sender<AudioChunk>,
	stop: Arc<AtomicBool>,
	ready: Arc<AtomicBool>,
	active: Arc<AtomicBool>,
	epoch: Arc<AtomicU64>,
	failed: Arc<AtomicBool>,
	/// First Windows error code that ended capture, 0 when none.
	#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
	code: Arc<AtomicI32>,
}

impl Samples {
	fn can_send(&self) -> bool {
		self.ready.load(Ordering::Acquire) && self.active.load(Ordering::Acquire)
	}

	/// Pushes under the current epoch, for tests.
	#[cfg(test)]
	fn push(&self, data: &[f32]) {
		let epoch = self.epoch.load(Ordering::Acquire);
		self.push_at(data, epoch);
	}

	/// Sanitizes and sends one chunk if the share is ready, running and still on `epoch`.
	/// Malformed sizes end capture. Returns whether the chunk was sent; a full or stale
	/// stream refuses it without queueing.
	fn push_at(&self, data: &[f32], epoch: u64) -> bool {
		if self.stop.load(Ordering::Acquire)
			|| !self.can_send()
			|| epoch != self.epoch.load(Ordering::Acquire)
		{
			return false;
		}
		if data.len() > MAX_AUDIO_SAMPLES || !data.len().is_multiple_of(2) {
			self.failed.store(true, Ordering::Release);
			self.stop.store(true, Ordering::Release);
			return false;
		}
		if data.is_empty() {
			return false;
		}
		// Reserve first: a stalled transport must not allocate for dropped packets.
		if let Ok(permit) = self.send.try_reserve() {
			let samples = data
				.iter()
				.map(|&sample| {
					if sample.is_finite() {
						sample.clamp(-1.0, 1.0)
					} else {
						0.0
					}
				})
				.collect();
			if !self.stop.load(Ordering::Acquire)
				&& self.can_send()
				&& epoch == self.epoch.load(Ordering::Acquire)
			{
				permit.send(AudioChunk { samples, epoch });
				return true;
			}
		}
		false
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Samples are dropped until ready, sanitized, and bounded in size.
	#[test]
	fn loopback_samples_are_gated_sanitized_and_bounded() {
		let (send, mut receive) = tokio::sync::mpsc::channel(1);
		let samples = Samples {
			send,
			stop: Arc::new(AtomicBool::new(false)),
			ready: Arc::new(AtomicBool::new(false)),
			active: Arc::new(AtomicBool::new(true)),
			epoch: Arc::new(AtomicU64::new(7)),
			failed: Arc::new(AtomicBool::new(false)),
			code: Arc::new(AtomicI32::new(0)),
		};
		assert!(!samples.push_at(&[0.25, -0.25], 7));
		assert!(receive.try_recv().is_err());
		samples.ready.store(true, Ordering::Release);
		assert!(samples.push_at(&[f32::NAN, f32::INFINITY, -2.0, 2.0], 7));
		assert!(!samples.push_at(&[0.5, -0.5], 7)); // Full queue drops the new chunk.
		samples.epoch.store(8, Ordering::Release);
		let chunk = receive.try_recv().unwrap();
		assert_eq!(chunk.samples, vec![0.0, 0.0, -1.0, 1.0]);
		assert_eq!(chunk.epoch, 7); // Queued samples retain their capture generation.
		assert!(receive.try_recv().is_err());
		assert!(!samples.push_at(&[0.25, -0.25], 7)); // A native wakeup across rekey is stale.
		assert!(receive.try_recv().is_err());
		samples.push(&vec![0.0; MAX_AUDIO_SAMPLES]);
		let chunk = receive.try_recv().unwrap();
		assert_eq!(chunk.samples.len(), MAX_AUDIO_SAMPLES);
		assert_eq!(chunk.epoch, 8);
		samples.stop.store(true, Ordering::Release);
		samples.push(&[0.25, -0.25]);
		assert!(receive.try_recv().is_err());
		samples.stop.store(false, Ordering::Release);
		samples.push(&vec![0.0; MAX_AUDIO_SAMPLES + 2]);
		assert!(samples.failed.load(Ordering::Acquire));
		assert!(samples.stop.load(Ordering::Acquire));
		assert!(receive.try_recv().is_err());
	}
}
