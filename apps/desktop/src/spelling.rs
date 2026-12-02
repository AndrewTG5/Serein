//! Offline spell-check settings and local Hunspell dictionaries. Reads only local Hunspell
//! `.aff`/`.dic` pairs (system dictionary directories on Linux plus `<app_data>/dictionaries`,
//! and `<exe_dir>/dictionaries` on Windows) on one background thread, never during rendering and
//! never downloading dictionaries over the network.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use ui::spelling::{Detection, Dictionary, Language, Settings};

const FILE: &str = "spelling.json";
const MAX_FILE: u64 = 1024 * 1024;
/// How long a detected language whose dictionary failed to load is answered as failed
/// without trying again; the UI asks more often than this.
const DETECTION_BACKOFF: Duration = Duration::from_secs(10 * 60);
/// Largest local dictionary file admitted for parsing.
const MAX_DICTIONARY: usize = 16 * 1024 * 1024;
/// Code, display name, and ISO 639-3 code as language detection reports it.
const KNOWN_LANGUAGES: &[(&str, &str, &str)] = &[
	("bg_BG", "Български", "bul"),
	("cs_CZ", "Čeština", "ces"),
	("da_DK", "Dansk", "dan"),
	("de_DE", "Deutsch", "deu"),
	("en_GB", "English (United Kingdom)", "eng"),
	("en_US", "English (United States)", "eng"),
	("es_ES", "Español", "spa"),
	("he_IL", "עברית", "heb"),
	("hr_HR", "Hrvatski", "hrv"),
	("hu_HU", "Magyar", "hun"),
	("id_ID", "Bahasa Indonesia", "ind"),
	("it_IT", "Italiano", "ita"),
	("lt_LT", "Lietuvių", "lit"),
	("lv_LV", "Latviešu", "lav"),
	("nb_NO", "Norsk bokmål", "nob"),
	("nl_NL", "Nederlands", "nld"),
	("pt_BR", "Português (Brasil)", "por"),
	("pt_PT", "Português (Portugal)", "por"),
	("ro_RO", "Română", "ron"),
	("ru_RU", "Русский", "rus"),
	("sk_SK", "Slovenčina", "slk"),
	("sr_Latn", "Srpski (latinica)", "srp"),
	("uk_UA", "Українська", "ukr"),
	("vi_VN", "Tiếng Việt", "vie"),
];

#[derive(serde::Serialize, serde::Deserialize)]
struct Stored {
	enabled: bool,
	languages: Vec<String>,
	words: BTreeSet<String>,
	#[serde(default)]
	excluded: BTreeSet<String>,
}

enum Update {
	Loaded(Settings),
	Available(Vec<Language>),
	Installed(String, Arc<Dictionary>),
	Failed(String),
	/// A detected language and what loading its dictionary found.
	Detected(String, Detection),
}

enum Request {
	Settings(Settings),
	Detect(String),
	/// An automatic dictionary the UI released to stay within `MAX_AUTOMATIC`.
	Release(String),
}

#[derive(Default)]
pub struct Spelling {
	updates: Option<mpsc::Receiver<Update>>,
	requests: Option<mpsc::Sender<Request>>,
}

impl Spelling {
	pub fn start(ctx: &eframe::egui::Context) -> Self {
		let (update, updates) = mpsc::channel();
		let (requests, receive) = mpsc::channel();
		let wake = ctx.clone();
		std::thread::spawn(move || worker(&update, &receive, &wake));
		Self {
			updates: Some(updates),
			requests: Some(requests),
		}
	}

	/// Applies loaded settings and dictionaries, and hands changes to the worker.
	pub fn sync(&mut self, messaging: &mut ui::MessagingUi) {
		if let Some(updates) = &self.updates {
			while let Ok(update) = updates.try_recv() {
				let spelling = &mut messaging.spelling;
				match update {
					Update::Loaded(settings) => {
						for code in settings.languages.iter().filter(|_| settings.enabled) {
							spelling.set_pending(code, true);
						}
						spelling.load(settings);
					}
					Update::Available(languages) => spelling.set_available(languages),
					Update::Installed(code, dictionary) => spelling.install(code, dictionary),
					Update::Failed(code) => spelling.mark_unavailable(&code),
					Update::Detected(language, loaded) => {
						spelling.install_detected(&language, loaded)
					}
				}
			}
		}
		let Some(requests) = &self.requests else {
			return;
		};
		if let Some(changed) = messaging.spelling.take_changed() {
			let _ = requests.send(Request::Settings(changed));
		}
		for language in messaging.spelling.take_detected() {
			let _ = requests.send(Request::Detect(language));
		}
		for code in messaging.spelling.take_released() {
			let _ = requests.send(Request::Release(code));
		}
	}
}

/// Background thread: reads the stored settings, loads the chosen local dictionaries, then
/// answers settings changes and detected languages until the app drops its sender.
fn worker(
	update: &mpsc::Sender<Update>,
	requests: &mpsc::Receiver<Request>,
	wake: &eframe::egui::Context,
) {
	let send = |message| {
		let _ = update.send(message);
		wake.request_repaint();
	};
	let root = local_store::data_dir().ok();
	let dictionaries = root.as_deref().map(|root| root.join("dictionaries"));
	let installed = local_dictionaries(dictionaries.as_deref());
	let current = root.as_deref().and_then(read).unwrap_or_else(|| Settings {
		languages: default_languages(&installed, sys_locale::get_locale().as_deref()),
		..Settings::default()
	});
	send(Update::Loaded(current.clone()));
	send(Update::Available(available(&installed)));
	run_worker(current, root.as_deref(), requests, send, load);
}

/// Processes settings in receive order and publishes dictionary changes after each batch.
/// While checking is off nothing is loaded and no dictionary is kept.
fn run_worker(
	mut current: Settings,
	root: Option<&Path>,
	requests: &mpsc::Receiver<Request>,
	mut send: impl FnMut(Update),
	load_dictionary: impl Fn(&str, Option<&Path>) -> Option<Dictionary>,
) {
	let dictionaries = root.map(|root| root.join("dictionaries"));
	let mut loaded: BTreeMap<String, Arc<Dictionary>> = BTreeMap::new();
	// Languages that failed to load are not tried again on every request; unchecking and
	// checking one again retries it.
	let mut failed = BTreeSet::new();
	let mut automatic: BTreeMap<String, Arc<Dictionary>> = BTreeMap::new();
	// Codes in `automatic`, least recently detected first.
	let mut recent: Vec<String> = Vec::new();
	// Detected languages whose dictionary failed to load, and until when they are not tried
	// again.
	let mut detect_failed: BTreeMap<String, Instant> = BTreeMap::new();
	loop {
		for code in current.languages.iter().filter(|_| current.enabled) {
			if loaded.contains_key(code) || failed.contains(code) {
				continue;
			}
			recent.retain(|recent| recent != code);
			let dictionary = automatic
				.remove(code)
				.or_else(|| load_dictionary(code, dictionaries.as_deref()).map(Arc::new));
			match dictionary {
				Some(dictionary) => {
					loaded.insert(code.clone(), dictionary.clone());
					send(Update::Installed(code.clone(), dictionary));
				}
				None => {
					diagnostics::record(
						diagnostics::Category::App,
						diagnostics::Level::Warn,
						"spelling dictionary unavailable",
					);
					failed.insert(code.clone());
					send(Update::Failed(code.clone()));
				}
			}
		}
		let mut next = None;
		let Ok(first) = requests.recv() else {
			return;
		};
		for request in std::iter::once(first).chain(requests.try_iter()) {
			match request {
				Request::Settings(settings) => {
					// Each snapshot clears what it unchecked, so uncheck-then-recheck within
					// one batch still reloads a dictionary the first snapshot dropped.
					let enabled = settings.enabled;
					loaded.retain(|code, _| enabled && settings.languages.contains(code));
					failed.retain(|code| enabled && settings.languages.contains(code));
					automatic.retain(|code, _| enabled && !settings.excluded.contains(code));
					recent.retain(|code| automatic.contains_key(code));
					if !enabled {
						detect_failed.clear();
					}
					next = Some(settings);
				}
				Request::Release(code) => {
					automatic.remove(&code);
					recent.retain(|recent| *recent != code);
				}
				Request::Detect(language) => {
					let settings = next.as_ref().unwrap_or(&current);
					let code = settings
						.enabled
						.then(|| {
							dictionary_for(
								&language,
								&settings.languages,
								&local_dictionaries(dictionaries.as_deref()),
							)
						})
						.flatten();
					let found = match code {
						None => Detection::Unsupported,
						Some(code) if settings.excluded.contains(&code) => Detection::Unsupported,
						Some(code) => match loaded.get(&code).or_else(|| automatic.get(&code)) {
							Some(dictionary) => {
								if automatic.contains_key(&code) {
									recent.retain(|recent| *recent != code);
									recent.push(code.clone());
								}
								Detection::Loaded(code, dictionary.clone())
							}
							None if detect_failed
								.get(&code)
								.is_some_and(|until| Instant::now() < *until) =>
							{
								Detection::Failed
							}
							None => match load_dictionary(&code, dictionaries.as_deref()) {
								Some(dictionary) => {
									let dictionary = Arc::new(dictionary);
									detect_failed.remove(&code);
									automatic.insert(code.clone(), dictionary.clone());
									recent.push(code.clone());
									// The UI releases its least recent one too and says so;
									// this keeps the worker bounded on its own.
									while recent.len() > ui::spelling::MAX_AUTOMATIC {
										automatic.remove(&recent.remove(0));
									}
									Detection::Loaded(code, dictionary)
								}
								None => {
									detect_failed.insert(code, Instant::now() + DETECTION_BACKOFF);
									Detection::Failed
								}
							},
						},
					};
					send(Update::Detected(language, found));
				}
			}
		}
		let Some(next) = next else {
			continue;
		};
		if let Some(root) = root {
			write(root, &next);
		}
		current = next;
	}
}

/// Reads `spelling.json`, dropping invalid codes and over-long or excess words.
fn read(root: &Path) -> Option<Settings> {
	let path = root.join(FILE);
	(std::fs::metadata(&path).ok()?.len() <= MAX_FILE).then_some(())?;
	let stored: Stored = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
	Some(Settings {
		enabled: stored.enabled,
		languages: stored
			.languages
			.into_iter()
			.filter(|code| valid_code(code))
			.collect(),
		words: stored
			.words
			.into_iter()
			.filter(|word| word.len() <= ui::spelling::MAX_WORD_BYTES)
			.take(ui::spelling::MAX_WORDS)
			.collect(),
		excluded: stored
			.excluded
			.into_iter()
			.filter(|code| valid_code(code))
			.collect(),
	})
}

fn write(root: &Path, settings: &Settings) {
	let stored = Stored {
		enabled: settings.enabled,
		languages: settings.languages.clone(),
		words: settings.words.clone(),
		excluded: settings.excluded.clone(),
	};
	let Ok(bytes) = serde_json::to_vec(&stored) else {
		return;
	};
	let path = root.join(FILE);
	let partial = path.with_extension("json.partial");
	let _ = std::fs::create_dir_all(root)
		.and_then(|()| std::fs::write(&partial, bytes))
		.and_then(|()| std::fs::rename(partial, path));
}

fn valid_code(code: &str) -> bool {
	!code.is_empty()
		&& code.len() <= 32
		&& code
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Local directories holding Hunspell `.aff`/`.dic` dictionary pairs.
fn local_directories(extra: Option<&Path>) -> Vec<PathBuf> {
	let mut out = Vec::new();
	#[cfg(target_os = "linux")]
	{
		let data = std::env::var("XDG_DATA_DIRS")
			.ok()
			.filter(|dirs| !dirs.is_empty())
			.unwrap_or_else(|| "/usr/local/share:/usr/share".into());
		for dir in data.split(':').filter(|dir| !dir.is_empty()) {
			out.push(Path::new(dir).join("hunspell"));
			out.push(Path::new(dir).join("myspell"));
			out.push(Path::new(dir).join("myspell/dicts"));
		}
	}
	if let Some(dir) = extra {
		out.push(dir.to_path_buf());
	}
	#[cfg(target_os = "windows")]
	if let Ok(exe) = std::env::current_exe()
		&& let Some(dir) = exe.parent()
	{
		out.push(dir.join("dictionaries"));
	}
	out
}

/// Codes of the Hunspell dictionaries available locally.
fn local_dictionaries(extra: Option<&Path>) -> BTreeSet<String> {
	let mut out = BTreeSet::new();
	for dir in local_directories(extra) {
		let Ok(entries) = std::fs::read_dir(dir) else {
			continue;
		};
		for entry in entries.flatten().take(1024) {
			let path = entry.path();
			if path.extension().is_some_and(|ext| ext == "dic")
				&& path.with_extension("aff").exists()
				&& let Some(code) = path.file_stem().and_then(|stem| stem.to_str())
				&& valid_code(code)
			{
				out.insert(code.to_owned());
			}
		}
	}
	out
}

/// The locally available dictionary for a language detected in written text: a variant the user
/// selected, else the host locale's variant when installed, else the first installed variant.
fn dictionary_for(
	language: &str,
	selected: &[String],
	installed: &BTreeSet<String>,
) -> Option<String> {
	let candidates: Vec<&str> = KNOWN_LANGUAGES
		.iter()
		.filter(|(code, _, iso)| {
			*iso == language
				&& (installed.contains(*code) || selected.iter().any(|chosen| chosen == code))
		})
		.map(|(code, ..)| *code)
		.collect();
	let locale = sys_locale::get_locale()
		.unwrap_or_default()
		.replace('-', "_");
	candidates
		.iter()
		.find(|code| selected.iter().any(|selected| selected == *code))
		.or_else(|| candidates.iter().find(|code| locale.starts_with(**code)))
		.or_else(|| candidates.first())
		.map(|code| (*code).to_owned())
}

/// Locally installed default languages: the system language first, then `en_US` if installed.
fn default_languages(installed: &BTreeSet<String>, locale: Option<&str>) -> Vec<String> {
	let locale = locale.unwrap_or_default().replace('-', "_");
	let locale = locale.split(['.', '@']).next().unwrap_or_default();
	let language = locale.split('_').next().unwrap_or_default();
	let selected = installed
		.iter()
		.map(String::as_str)
		.find(|&code| code == locale)
		.or_else(|| {
			installed
				.iter()
				.map(String::as_str)
				.find(|code| code.split('_').next() == Some(language))
		});
	let mut out: Vec<String> = selected.into_iter().map(str::to_owned).collect();
	if (language != "en" || out.is_empty())
		&& installed.contains("en_US")
		&& !out.iter().any(|code| code == "en_US")
	{
		out.push("en_US".to_owned());
	}
	out
}

/// The locally installed languages offered in the menu, sorted by display name.
fn available(installed: &BTreeSet<String>) -> Vec<Language> {
	let mut out: Vec<Language> = installed
		.iter()
		.map(|code| {
			let name = KNOWN_LANGUAGES
				.iter()
				.find(|(known, ..)| known == code)
				.map_or_else(|| code.clone(), |(_, name, _)| (*name).to_owned());
			Language {
				code: code.clone(),
				name,
			}
		})
		.collect();
	out.sort_by(|a, b| a.name.cmp(&b.name));
	out
}

/// Loads a dictionary strictly from local Hunspell directories; never fetches over the network.
fn load(code: &str, extra: Option<&Path>) -> Option<Dictionary> {
	for dir in local_directories(extra) {
		let aff = dir.join(format!("{code}.aff"));
		let dic = dir.join(format!("{code}.dic"));
		if let (Some(aff), Some(dic)) = (read_bounded(&aff), read_bounded(&dic))
			&& let Some(dictionary) = parse(&aff, &dic)
		{
			return Some(dictionary);
		}
	}
	None
}

/// Reads a dictionary file no larger than `MAX_DICTIONARY`.
fn read_bounded(path: &Path) -> Option<Vec<u8>> {
	(std::fs::metadata(path).ok()?.len() <= MAX_DICTIONARY as u64).then_some(())?;
	std::fs::read(path).ok()
}

/// Parses a Hunspell pair, decoding UTF-8 and ISO-8859-1 dictionaries.
fn parse(aff: &[u8], dic: &[u8]) -> Option<Dictionary> {
	// A byte-order mark would hide a leading `SET` line.
	const BOM: &[u8] = b"\xef\xbb\xbf";
	let aff = aff.strip_prefix(BOM).unwrap_or(aff);
	let dic = dic.strip_prefix(BOM).unwrap_or(dic);
	let encoding = aff
		.split(|b| *b == b'\n')
		.find_map(|line| line.strip_prefix(b"SET"))
		.map(|rest| String::from_utf8_lossy(rest).trim().to_ascii_uppercase())
		.unwrap_or_else(|| "ISO8859-1".into());
	let decode = |bytes: &[u8]| -> Option<String> {
		match encoding.as_str() {
			"UTF-8" => String::from_utf8(bytes.to_vec()).ok(),
			// Latin-1 maps each byte to the code point of the same value.
			"ISO8859-1" | "ISO-8859-1" => Some(bytes.iter().map(|&b| char::from(b)).collect()),
			_ => None,
		}
	};
	let aff = decode(aff)?;
	let dic = decode(dic)?;
	Dictionary::new(
		aff.trim_start_matches('\u{feff}'),
		dic.trim_start_matches('\u{feff}'),
	)
	.ok()
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Unchecking and rechecking in one batch republishes the installed dictionary.
	#[test]
	fn batched_language_recheck_republishes_the_dictionary() {
		let selected = Settings {
			languages: vec!["ro_RO".into()],
			..Settings::default()
		};
		let (send, requests) = mpsc::channel();
		send.send(Request::Settings(Settings {
			excluded: ["ro_RO".to_owned()].into(),
			..Settings::default()
		}))
		.ok()
		.unwrap();
		send.send(Request::Settings(selected.clone())).ok().unwrap();
		drop(send);

		let mut installed = Vec::new();
		run_worker(
			selected,
			None,
			&requests,
			|update| {
				if let Update::Installed(code, dictionary) = update {
					assert!(dictionary.check("română"));
					installed.push(code);
				}
			},
			|code, _| {
				assert_eq!(code, "ro_RO");
				parse(b"SET UTF-8\n", "1\nromână\n".as_bytes())
			},
		);
		assert_eq!(installed, ["ro_RO", "ro_RO"]);
	}

	#[test]
	fn detection_reuses_the_selected_dictionary() {
		let (send, requests) = mpsc::channel();
		send.send(Request::Detect("ron".into())).ok().unwrap();
		drop(send);
		let mut selected = None;
		let mut detected = None;
		let loads = std::cell::Cell::new(0);
		run_worker(
			Settings {
				languages: vec!["ro_RO".into()],
				..Settings::default()
			},
			None,
			&requests,
			|update| match update {
				Update::Installed(_, dictionary) => selected = Some(dictionary),
				Update::Detected(_, Detection::Loaded(_, dictionary)) => {
					detected = Some(dictionary)
				}
				_ => {}
			},
			|_, _| {
				loads.set(loads.get() + 1);
				parse(b"SET UTF-8\n", "1\nromână\n".as_bytes())
			},
		);
		assert_eq!(loads.get(), 1);
		assert!(Arc::ptr_eq(&selected.unwrap(), &detected.unwrap()));
	}

	/// With checking off nothing is loaded, even for a detected language; turning it on loads
	/// the chosen dictionary and turning it off again releases it.
	#[test]
	fn disabled_spelling_loads_and_keeps_no_dictionary() {
		let disabled = Settings {
			enabled: false,
			languages: vec!["ro_RO".into()],
			..Settings::default()
		};
		let (send, requests) = mpsc::channel();
		send.send(Request::Detect("ron".into())).ok().unwrap();
		send.send(Request::Settings(Settings {
			enabled: true,
			..disabled.clone()
		}))
		.ok()
		.unwrap();
		let mut send = Some(send);
		let mut detected = Vec::new();
		let loads = std::cell::Cell::new(0);
		run_worker(
			disabled.clone(),
			None,
			&requests,
			|update| match update {
				// Once loaded, turn checking off and detect again: the dictionary must not be
				// handed out from memory, nor loaded anew.
				Update::Installed(..) => {
					let send = send.take().unwrap();
					send.send(Request::Settings(disabled.clone())).ok().unwrap();
					send.send(Request::Detect("ron".into())).ok().unwrap();
				}
				Update::Detected(_, found) => {
					detected.push(matches!(found, Detection::Unsupported));
				}
				_ => {}
			},
			|_, _| {
				loads.set(loads.get() + 1);
				parse(b"SET UTF-8\n", "1\nromână\n".as_bytes())
			},
		);
		assert_eq!(loads.get(), 1);
		assert_eq!(detected, [true, true]);
	}

	#[test]
	fn latin1_and_utf8_dictionaries_parse_and_others_are_refused() {
		let latin1 = parse(b"SET ISO8859-1\n", b"1\nStra\xdfe\n").unwrap();
		assert!(latin1.check("Straße"));
		let utf8 = parse("SET UTF-8\n".as_bytes(), "1\nștiință\n".as_bytes()).unwrap();
		assert!(utf8.check("știință"));
		let bom = parse("\u{feff}SET UTF-8\n".as_bytes(), "1\nștiință\n".as_bytes()).unwrap();
		assert!(
			bom.check("știință"),
			"a byte-order mark does not hide the encoding"
		);
		assert!(parse(b"SET ISO8859-2\n", b"1\nx\n").is_none());
	}

	#[test]
	fn detected_languages_map_only_to_locally_installed_or_selected_dictionaries() {
		let installed: BTreeSet<String> = ["ro_RO".to_owned(), "en_GB".to_owned()].into();
		assert_eq!(
			dictionary_for("ron", &[], &installed).as_deref(),
			Some("ro_RO")
		);
		assert_eq!(
			dictionary_for("eng", &[], &installed).as_deref(),
			Some("en_GB")
		);
		assert_eq!(dictionary_for("ron", &[], &BTreeSet::new()), None);
		assert_eq!(dictionary_for("xyz", &[], &installed), None);
		// The variant the user chose wins over the device's, whatever the host locale is.
		for chosen in ["en_GB", "en_US"] {
			assert_eq!(
				dictionary_for("eng", &[chosen.to_owned()], &installed).as_deref(),
				Some(chosen)
			);
		}
	}

	#[test]
	fn default_languages_choose_only_installed_dictionaries() {
		let installed: BTreeSet<String> = ["ro_RO".to_owned(), "en_US".to_owned()].into();
		assert_eq!(
			default_languages(&installed, Some("ro-RO")),
			["ro_RO", "en_US"]
		);
		assert_eq!(
			default_languages(&installed, Some("en_GB.UTF-8")),
			["en_US"]
		);
		assert_eq!(default_languages(&installed, Some("zz-ZZ")), ["en_US"]);
		assert_eq!(default_languages(&installed, None), ["en_US"]);
		assert!(default_languages(&BTreeSet::new(), Some("en-US")).is_empty());
	}

	/// Offline loading discovers and parses local `.aff`/`.dic` pairs and refuses missing ones.
	#[test]
	fn offline_loading_reads_local_pairs_and_refuses_missing() {
		let dir =
			std::env::temp_dir().join(format!("serein-spelling-local-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap();
		std::fs::write(dir.join("xx_LOCAL.aff"), "SET UTF-8\n").unwrap();
		std::fs::write(dir.join("xx_LOCAL.dic"), "1\nsereinword\n").unwrap();
		// Half-written pair without `.aff` is ignored.
		std::fs::write(dir.join("yy_PARTIAL.dic"), "1\nignored\n").unwrap();

		let installed = local_dictionaries(Some(&dir));
		assert!(installed.contains("xx_LOCAL"));
		assert!(!installed.contains("yy_PARTIAL"));
		let dictionary = load("xx_LOCAL", Some(&dir)).expect("local dictionary loads");
		assert!(dictionary.check("sereinword"));
		assert!(load("zz_MISSING", Some(&dir)).is_none());

		let offered = available(&["ro_RO".to_owned(), "xx_LOCAL".to_owned()].into());
		assert_eq!(
			offered
				.iter()
				.map(|l| (l.code.as_str(), l.name.as_str()))
				.collect::<Vec<_>>(),
			[("ro_RO", "Română"), ("xx_LOCAL", "xx_LOCAL")]
		);
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn stored_settings_survive_a_round_trip() {
		let root = std::env::temp_dir().join(format!("serein-spelling-{}", std::process::id()));
		let settings = Settings {
			enabled: false,
			languages: vec!["ro_RO".into(), "../bad".into()],
			words: ["Serein".to_owned()].into(),
			excluded: ["en_US".to_owned(), "../bad".to_owned()].into(),
		};
		write(&root, &settings);
		let read = read(&root).unwrap();
		std::fs::remove_dir_all(&root).unwrap();
		assert!(!read.enabled);
		assert_eq!(read.languages, ["ro_RO"]);
		assert!(read.words.contains("Serein"));
		assert_eq!(read.excluded, ["en_US".to_owned()].into());
	}
}
