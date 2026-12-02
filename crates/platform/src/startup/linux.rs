//! Per-user XDG Autostart desktop entry, read/written only by the startup worker.
use super::Settings;
use std::{
	ffi::OsStr,
	fs::{self, File, OpenOptions},
	io::{Read, Write},
	os::unix::fs::OpenOptionsExt,
	path::{Path, PathBuf},
};

const ENTRY_FILE: &str = "cz.viceverse.serein.desktop";
const MAX_BYTES: u64 = 16 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const READ_ERROR: &str = "Could not read the Linux startup setting.";
const WRITE_ERROR: &str = "Could not update the Linux startup setting.";
const PATH_ERROR: &str = "This executable path cannot be registered for Linux startup.";
const INVALID_ENTRY: &str =
	"The Serein startup entry does not match this application. Turn startup on to replace it.";

pub fn load() -> Result<Settings, &'static str> {
	let executable = std::env::current_exe().map_err(|_| PATH_ERROR)?;
	load_at(&entry_path()?, &executable)
}

pub fn save(settings: Settings) -> Result<(), &'static str> {
	let executable = std::env::current_exe().map_err(|_| PATH_ERROR)?;
	save_at(&entry_path()?, &executable, settings)
}

fn entry_path() -> Result<PathBuf, &'static str> {
	entry_path_from(
		std::env::var_os("XDG_CONFIG_HOME").as_deref(),
		std::env::var_os("HOME").as_deref(),
	)
}

fn entry_path_from(
	xdg_config_home: Option<&OsStr>,
	home: Option<&OsStr>,
) -> Result<PathBuf, &'static str> {
	let config_dir = match xdg_config_home.filter(|value| !value.is_empty()) {
		Some(dir) => {
			let path = PathBuf::from(dir);
			if !path.is_absolute() {
				return Err(PATH_ERROR);
			}
			path
		}
		None => {
			let home = home.filter(|value| !value.is_empty()).ok_or(PATH_ERROR)?;
			let home = Path::new(home);
			if !home.is_absolute() {
				return Err(PATH_ERROR);
			}
			home.join(".config")
		}
	};
	Ok(config_dir.join("autostart").join(ENTRY_FILE))
}

fn validate_executable(executable: &Path) -> Result<&str, &'static str> {
	let path = executable.to_str().ok_or(PATH_ERROR)?;
	if !executable.is_absolute()
		|| path.is_empty()
		|| path.len() > MAX_PATH_BYTES
		|| path.ends_with('/')
		|| path.chars().any(char::is_control)
	{
		return Err(PATH_ERROR);
	}
	Ok(path)
}

fn format_exec_arg(arg: &str) -> String {
	const RESERVED: [char; 19] = [
		' ', '\t', '\n', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#', '(',
		')', '`',
	];
	let field_escaped = arg.replace('%', "%%");
	if !field_escaped.is_empty() && !field_escaped.chars().any(|ch| RESERVED.contains(&ch)) {
		return field_escaped;
	}
	let mut quoted = String::with_capacity(field_escaped.len() + 2);
	quoted.push('"');
	for ch in field_escaped.chars() {
		if matches!(ch, '"' | '`' | '$' | '\\') {
			quoted.push('\\');
		}
		quoted.push(ch);
	}
	quoted.push('"');
	quoted
}

fn escape_desktop_string(value: &str) -> String {
	value.replace('\\', "\\\\")
}

fn render_entry(executable: &Path, minimized: bool) -> Result<String, &'static str> {
	let path = validate_executable(executable)?;
	let exec_arg = format_exec_arg(path);
	let minimized_flag = if minimized { " --start-minimized" } else { "" };
	let exec_value = escape_desktop_string(&format!("{exec_arg} --autostart{minimized_flag}"));
	Ok(format!(
		"[Desktop Entry]\n\
		Type=Application\n\
		Name=Serein\n\
		Comment=Experimental unofficial native Discord client\n\
		Exec={exec_value}\n\
		Icon=serein\n\
		StartupWMClass=cz.viceverse.serein\n\
		Terminal=false\n\
		StartupNotify=false\n\
		X-KDE-autostart-phase=2\n"
	))
}

fn unescape_desktop_string(raw: &str) -> Result<String, &'static str> {
	let mut out = String::with_capacity(raw.len());
	let mut chars = raw.chars();
	while let Some(ch) = chars.next() {
		if ch != '\\' {
			out.push(ch);
			continue;
		}
		match chars.next() {
			Some('s') => out.push(' '),
			Some('t') => out.push('\t'),
			Some('\\') => out.push('\\'),
			Some('n' | 'r') | Some(_) | None => return Err(INVALID_ENTRY),
		}
	}
	Ok(out)
}

fn parse_exec_args(value: &str) -> Result<Vec<String>, &'static str> {
	let unescaped = unescape_desktop_string(value)?;
	let mut args = Vec::new();
	let mut current = String::new();
	let mut in_token = false;
	let mut in_quotes = false;
	let mut chars = unescaped.chars().peekable();
	while let Some(ch) = chars.next() {
		if in_quotes {
			match ch {
				'"' => in_quotes = false,
				'\\' => match chars.next() {
					Some(escaped @ ('"' | '`' | '$' | '\\')) => current.push(escaped),
					_ => return Err(INVALID_ENTRY),
				},
				'%' => match chars.next() {
					Some('%') => current.push('%'),
					_ => return Err(INVALID_ENTRY),
				},
				other => current.push(other),
			}
			continue;
		}
		match ch {
			' ' | '\t' => {
				if in_token {
					args.push(std::mem::take(&mut current));
					in_token = false;
				}
			}
			'"' => {
				in_quotes = true;
				in_token = true;
			}
			'%' => match chars.next() {
				Some('%') => {
					in_token = true;
					current.push('%');
				}
				_ => return Err(INVALID_ENTRY),
			},
			other => {
				in_token = true;
				current.push(other);
			}
		}
	}
	if in_quotes {
		return Err(INVALID_ENTRY);
	}
	if in_token {
		args.push(current);
	}
	Ok(args)
}

fn parse_entry(contents: &str, executable: &Path) -> Result<Settings, &'static str> {
	let expected_exe = validate_executable(executable)?;
	let mut in_desktop_entry = false;
	let mut found_desktop_entry = false;
	let mut entry_type: Option<&str> = None;
	let mut exec_line: Option<&str> = None;
	let mut hidden = false;
	let mut gnome_enabled = true;

	for raw_line in contents.lines() {
		let line = raw_line.trim();
		if line.is_empty() || line.starts_with('#') {
			continue;
		}
		if line.starts_with('[') && line.ends_with(']') {
			if line == "[Desktop Entry]" {
				in_desktop_entry = true;
				found_desktop_entry = true;
			} else if in_desktop_entry {
				break;
			}
			continue;
		}
		if !in_desktop_entry {
			continue;
		}
		let Some((key, value)) = line.split_once('=') else {
			return Err(INVALID_ENTRY);
		};
		let key = key.trim();
		let value = value.trim();
		match key {
			"Type" => entry_type = Some(value),
			"Exec" => exec_line = Some(value),
			"Hidden" => hidden = value == "true",
			"X-GNOME-Autostart-enabled" => gnome_enabled = value != "false",
			_ => {}
		}
	}

	if !found_desktop_entry {
		return Err(INVALID_ENTRY);
	}
	if hidden || !gnome_enabled {
		return Ok(Settings::default());
	}
	if let Some(entry_type) = entry_type
		&& entry_type != "Application"
	{
		return Err(INVALID_ENTRY);
	}
	let exec_line = exec_line.ok_or(INVALID_ENTRY)?;
	let args = parse_exec_args(exec_line)?;
	let args_ref: Vec<&str> = args.iter().map(String::as_str).collect();
	if args_ref == [expected_exe, "--autostart"] {
		Ok(Settings {
			enabled: true,
			minimized: false,
		})
	} else if args_ref == [expected_exe, "--autostart", "--start-minimized"] {
		Ok(Settings {
			enabled: true,
			minimized: true,
		})
	} else {
		Err(INVALID_ENTRY)
	}
}

fn load_at(path: &Path, executable: &Path) -> Result<Settings, &'static str> {
	let file = match File::open(path) {
		Ok(file) => file,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
			return Ok(Settings::default());
		}
		Err(_) => return Err(READ_ERROR),
	};
	let mut data = String::new();
	file.take(MAX_BYTES + 1)
		.read_to_string(&mut data)
		.map_err(|_| READ_ERROR)?;
	if data.len() as u64 > MAX_BYTES {
		return Err(INVALID_ENTRY);
	}
	parse_entry(&data, executable)
}

fn save_at(path: &Path, executable: &Path, settings: Settings) -> Result<(), &'static str> {
	if !settings.enabled {
		return match fs::remove_file(path) {
			Ok(()) => Ok(()),
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
			Err(_) => Err(WRITE_ERROR),
		};
	}
	let data = render_entry(executable, settings.minimized)?;
	if data.len() as u64 > MAX_BYTES {
		return Err(PATH_ERROR);
	}
	fs::create_dir_all(path.parent().ok_or(PATH_ERROR)?).map_err(|_| WRITE_ERROR)?;
	let mut nonce = [0_u8; 8];
	getrandom::fill(&mut nonce).map_err(|_| WRITE_ERROR)?;
	let temporary = path.with_extension(format!("{:016x}.tmp", u64::from_le_bytes(nonce)));
	let mut file = OpenOptions::new()
		.write(true)
		.create_new(true)
		.mode(0o600)
		.open(&temporary)
		.map_err(|_| WRITE_ERROR)?;
	let result = file
		.write_all(data.as_bytes())
		.and_then(|()| file.sync_all())
		.and_then(|()| fs::rename(&temporary, path));
	if result.is_err() {
		let _ = fs::remove_file(&temporary);
	}
	result.map_err(|_| WRITE_ERROR)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn desktop_entry_round_trip_and_removal() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("autostart").join(ENTRY_FILE);
		let executable = Path::new("/usr/bin/serein");

		assert_eq!(load_at(&path, executable), Ok(Settings::default()));
		save_at(&path, executable, Settings::default()).unwrap();

		for minimized in [false, true, false] {
			let settings = Settings {
				enabled: true,
				minimized,
			};
			save_at(&path, executable, settings).unwrap();
			assert_eq!(load_at(&path, executable), Ok(settings));
		}

		save_at(&path, executable, Settings::default()).unwrap();
		assert_eq!(load_at(&path, executable), Ok(Settings::default()));
		assert!(!path.exists());
	}

	#[test]
	fn special_characters_in_executable_round_trip_and_invalid_paths_rejected() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join(ENTRY_FILE);
		let special = Path::new(r#"/opt/My Apps/Serein $100% "beta"\bin'test/serein"#);

		for minimized in [false, true] {
			let settings = Settings {
				enabled: true,
				minimized,
			};
			save_at(&path, special, settings).unwrap();
			assert_eq!(load_at(&path, special), Ok(settings));
		}

		for bad in [
			"serein",
			"/usr/bin/",
			"/usr/bin/ser\0ein",
			"/usr/bin/ser\nein",
		] {
			assert!(render_entry(Path::new(bad), false).is_err());
		}

		let long_path = format!("/opt/{}/serein", "x".repeat(MAX_PATH_BYTES + 1));
		assert!(render_entry(Path::new(&long_path), false).is_err());

		fs::write(&path, "x".repeat((MAX_BYTES as usize) + 1)).unwrap();
		assert_eq!(
			load_at(&path, Path::new("/usr/bin/serein")),
			Err(INVALID_ENTRY)
		);
	}

	#[test]
	fn plasma_coexistence_and_mismatch_detection() {
		let executable = Path::new("/usr/bin/serein");

		let reordered = "\
[Desktop Entry]
X-KDE-autostart-phase=2
Icon=serein
Exec=/usr/bin/serein --autostart --start-minimized
Name=Serein
Type=Application
X-KDE-Extra=custom

[Desktop Action Show]
Name=Show
";
		assert_eq!(
			parse_entry(reordered, executable),
			Ok(Settings {
				enabled: true,
				minimized: true
			})
		);

		let hidden =
			"[Desktop Entry]\nType=Application\nExec=/usr/bin/serein --autostart\nHidden=true\n";
		assert_eq!(parse_entry(hidden, executable), Ok(Settings::default()));

		let gnome_disabled = "[Desktop Entry]\nType=Application\nExec=/usr/bin/serein --autostart\nX-GNOME-Autostart-enabled=false\n";
		assert_eq!(
			parse_entry(gnome_disabled, executable),
			Ok(Settings::default())
		);

		for bad in [
			"[Desktop Entry]\nType=Application\nExec=serein --autostart\n",
			"[Desktop Entry]\nType=Application\nExec=/home/user/serein --autostart\n",
			"[Desktop Entry]\nType=Application\nExec=/usr/bin/serein\n",
			"[Desktop Entry]\nType=Application\nExec=/usr/bin/serein --autostart --extra\n",
			"[Desktop Entry]\nType=Link\nExec=/usr/bin/serein --autostart\n",
			"Type=Application\nExec=/usr/bin/serein --autostart\n",
		] {
			assert_eq!(parse_entry(bad, executable), Err(INVALID_ENTRY), "{bad}");
		}
	}

	#[test]
	fn entry_path_respects_xdg_config_home_and_home_fallback() {
		assert_eq!(
			entry_path_from(
				Some(OsStr::new("/home/andrew/.custom-config")),
				Some(OsStr::new("/home/andrew"))
			),
			Ok(PathBuf::from(
				"/home/andrew/.custom-config/autostart/cz.viceverse.serein.desktop"
			))
		);
		assert_eq!(
			entry_path_from(Some(OsStr::new("")), Some(OsStr::new("/home/andrew"))),
			Ok(PathBuf::from(
				"/home/andrew/.config/autostart/cz.viceverse.serein.desktop"
			))
		);
		assert_eq!(
			entry_path_from(None, Some(OsStr::new("/home/andrew"))),
			Ok(PathBuf::from(
				"/home/andrew/.config/autostart/cz.viceverse.serein.desktop"
			))
		);
		assert!(
			entry_path_from(
				Some(OsStr::new("relative")),
				Some(OsStr::new("/home/andrew"))
			)
			.is_err()
		);
		assert!(entry_path_from(None, Some(OsStr::new("relative"))).is_err());
		assert!(entry_path_from(None, None).is_err());
	}
}
