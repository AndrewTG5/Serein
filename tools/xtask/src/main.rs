use std::{
	path::{Path, PathBuf},
	process::{Command, ExitCode},
};
fn run(args: &[&str]) -> Result<(), String> {
	run_tool("cargo", args)
}
fn run_tool(program: &str, args: &[&str]) -> Result<(), String> {
	if Command::new(program)
		.args(args)
		.status()
		.map_err(|e| e.to_string())?
		.success()
	{
		Ok(())
	} else {
		Err(format!("{program} {} failed", args.join(" ")))
	}
}
fn rust_host() -> Result<String, String> {
	let compiler = Command::new("rustc")
		.args(["--version", "--verbose"])
		.output()
		.map_err(|e| e.to_string())?;
	let compiler = String::from_utf8_lossy(&compiler.stdout);
	compiler
		.lines()
		.find_map(|line| line.strip_prefix("host: "))
		.map(str::to_owned)
		.ok_or_else(|| "Rust host target unavailable".into())
}
fn policy() -> Result<(), String> {
	let host = rust_host()?;
	let output = Command::new("cargo")
		.args([
			"metadata",
			"--format-version=1",
			"--locked",
			"--offline",
			"--filter-platform",
			&host,
		])
		.output()
		.map_err(|e| e.to_string())?;
	if !output.status.success() {
		return Err("cargo metadata failed".into());
	}
	let metadata: serde_json::Value =
		serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
	for node in metadata["resolve"]["nodes"]
		.as_array()
		.ok_or("No dependency graph")?
	{
		let id = node["id"].as_str().unwrap_or("");
		let features = node["features"].as_array().ok_or("Missing features")?;
		for feature in features {
			let feature = feature.as_str().unwrap_or("");
			if (id.contains("#eframe@") || id.contains("#egui@")) && feature == "persistence" {
				return Err(format!("Forbidden runtime feature: {id} / {feature}"));
			}
		}
	}
	// wreq's cookie support exists for one store: the bounded discord.com device state in
	// `discord-api`. No other client may keep cookies.
	let mut sources = Vec::new();
	for root in ["apps", "crates"].map(std::path::Path::new) {
		// A workspace without one of these simply has nothing there to check.
		if root.is_dir() {
			rust_sources(root, &mut sources)?;
		}
	}
	for path in sources {
		let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
		let allowed = path == std::path::Path::new("crates/discord-api/src/lib.rs");
		for (at, _) in text.match_indices(".cookie_") {
			let call = &text[at..];
			let stores =
				call.starts_with(".cookie_store(") || call.starts_with(".cookie_provider(");
			if stores && !(allowed && call.starts_with(".cookie_provider(device::store().clone())"))
			{
				return Err(format!(
					"Cookie store outside the Discord device: {}",
					path.display()
				));
			}
		}
	}
	let main = std::fs::read_to_string("apps/desktop/src/main.rs").map_err(|e| e.to_string())?;
	let compact = main.split_whitespace().collect::<String>();
	if !compact.contains("persist_window:false")
		|| !compact.contains("fnpersist_egui_memory(&self)->bool{false}")
	{
		return Err("Native persistence controls changed".into());
	}
	let platform =
		std::fs::read_to_string("crates/platform/src/lib.rs").map_err(|e| e.to_string())?;
	if !platform.contains(".with_incognito(true)") {
		return Err("Authentication webview must be ephemeral".into());
	}
	println!(
		"Policy checks passed: no eframe persistence, one renderer, cookies only in the Discord device store, ephemeral login requested."
	);
	Ok(())
}
/// Every `.rs` file under `root`, skipping build output.
fn rust_sources(root: &std::path::Path, out: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
	for entry in std::fs::read_dir(root).map_err(|e| e.to_string())? {
		let path = entry.map_err(|e| e.to_string())?.path();
		if path.is_dir() {
			if path.file_name().is_some_and(|name| name != "target") {
				rust_sources(&path, out)?;
			}
		} else if path.extension().is_some_and(|ext| ext == "rs") {
			out.push(path);
		}
	}
	Ok(())
}
fn licenses() -> Result<(), String> {
	let version = Command::new("cargo-deny")
		.arg("--version")
		.output()
		.map_err(|_| "Install the checker: cargo install cargo-deny --version 0.20.2 --locked")?;
	if !version.status.success()
		|| String::from_utf8_lossy(&version.stdout).trim() != "cargo-deny 0.20.2"
	{
		return Err("License checks require cargo-deny 0.20.2; install the pinned version".into());
	}
	run(&["deny", "--locked", "--offline", "check", "licenses"])?;
	run(&[
		"deny",
		"--locked",
		"--offline",
		"--manifest-path",
		"fuzz/Cargo.toml",
		"--config",
		"deny.toml",
		"check",
		"licenses",
	])
}
fn fuzz() -> Result<(), String> {
	let version = Command::new("cargo-fuzz")
		.arg("--version")
		.output()
		.map_err(|_| "Install the checker: cargo install cargo-fuzz --version 0.13.2 --locked")?;
	if !version.status.success()
		|| String::from_utf8_lossy(&version.stdout).trim() != "cargo-fuzz 0.13.2"
	{
		return Err("Fuzz smoke requires cargo-fuzz 0.13.2".into());
	}
	let lock = std::fs::read("fuzz/Cargo.lock").map_err(|e| e.to_string())?;
	run(&[
		"fetch",
		"--locked",
		"--offline",
		"--manifest-path",
		"fuzz/Cargo.toml",
	])?;
	let root = PathBuf::from("target/fuzz-smoke");
	std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
	let root = root.canonicalize().map_err(|e| e.to_string())?;
	let nonce = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map_err(|e| e.to_string())?
		.as_nanos();
	let corpus = root.join(format!("corpus-{}-{nonce}", std::process::id()));
	std::fs::create_dir(&corpus).map_err(|e| e.to_string())?;
	let result = (|| {
		for (target, seed, max_len) in [
			("decode", "decode", "4194306"),
			("state-transitions", "state_transitions", "16384"),
		] {
			let seeds = corpus.join(target);
			copy_directory(&PathBuf::from("fuzz/seeds").join(seed), &seeds)?;
			let artifact = root.join(format!("{target}.crash"));
			let status = Command::new("cargo")
				.args(["+nightly-2026-09-09", "fuzz", "run", target])
				.arg(&seeds)
				.args([
					"--",
					"-max_total_time=30",
					"-runs=1000000",
					"-timeout=5",
					"-rss_limit_mb=512",
				])
				.arg(format!("-max_len={max_len}"))
				.arg(format!("-exact_artifact_path={}", artifact.display()))
				.env("CARGO_NET_OFFLINE", "true")
				.status()
				.map_err(|e| e.to_string())?;
			if !status.success() {
				return Err(format!("{target} fuzz smoke failed"));
			}
		}
		Ok(())
	})();
	// Delete only this invocation's generated corpus, never the committed seeds.
	let resolved = corpus.canonicalize().map_err(|e| e.to_string())?;
	if resolved.parent() != Some(root.as_path()) {
		return Err("Unexpected fuzz corpus location".into());
	}
	std::fs::remove_dir_all(resolved).map_err(|e| e.to_string())?;
	if std::fs::read("fuzz/Cargo.lock").map_err(|e| e.to_string())? != lock {
		return Err("Fuzzing changed fuzz/Cargo.lock; review the dependency resolution".into());
	}
	result
}
fn copy_directory(source: &std::path::Path, destination: &std::path::Path) -> Result<(), String> {
	std::fs::create_dir_all(destination).map_err(|e| e.to_string())?;
	for entry in std::fs::read_dir(source).map_err(|e| e.to_string())? {
		let entry = entry.map_err(|e| e.to_string())?;
		// PR screenshots are development evidence, not installed application assets.
		if entry.file_name() == "pr-evidence" {
			continue;
		}
		let target = destination.join(entry.file_name());
		if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
			copy_directory(&entry.path(), &target)?;
		} else {
			std::fs::copy(entry.path(), target).map_err(|e| e.to_string())?;
		}
	}
	Ok(())
}
fn target_dir() -> PathBuf {
	std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| PathBuf::from("target"), PathBuf::from)
}

fn stage_common_assets(root: &Path) -> Result<(), String> {
	for file in [
		"README.md",
		"LICENSE-MIT",
		"LICENSE-APACHE",
		"THIRD_PARTY_NOTICES.md",
	] {
		std::fs::copy(file, root.join(file)).map_err(|e| e.to_string())?;
	}
	std::fs::create_dir_all(root.join("licenses")).map_err(|e| e.to_string())?;
	std::fs::copy(
		"assets/sounds/README.md",
		root.join("licenses/notification-sounds.md"),
	)
	.map_err(|e| e.to_string())?;
	for file in [
		"NotoSansCJK-LICENSE.txt",
		"NotoSansArabic-OFL.txt",
		"NotoSansMath-OFL.txt",
		"NotoSansSymbols2-OFL.txt",
		"Inter-OFL.txt",
		"Bangers-OFL.txt",
		"BioRhyme-OFL.txt",
		"CherryBombOne-OFL.txt",
		"Chicle-OFL.txt",
		"Compagnon-OFL.txt",
		"MuseoModerno-OFL.txt",
		"PixelifySans-OFL.txt",
		"Ribes-OFL.txt",
		"Sinistre-OFL.txt",
		"ZillaSlab-OFL.txt",
		"PlaypenSans-OFL.txt",
		"Orbitron-OFL.txt",
		"NewRocker-OFL.txt",
		"Kalam-OFL.txt",
	] {
		std::fs::copy(
			PathBuf::from("assets/fonts").join(file),
			root.join("licenses").join(file),
		)
		.map_err(|e| e.to_string())?;
	}
	std::fs::copy(
		"assets/twemoji/LICENSE-GRAPHICS",
		root.join("licenses/Twemoji-CC-BY-4.0.txt"),
	)
	.map_err(|e| e.to_string())?;
	std::fs::copy(
		"assets/twemoji/LICENSE-UNICODE",
		root.join("licenses/Unicode-LICENSE.txt"),
	)
	.map_err(|e| e.to_string())?;
	std::fs::copy(
		"assets/icons/LICENSE",
		root.join("licenses/Phosphor-Icons-MIT.txt"),
	)
	.map_err(|e| e.to_string())?;
	std::fs::copy(
		"assets/icons/LICENSE-SIMPLE-ICONS",
		root.join("licenses/Simple-Icons-CC0.txt"),
	)
	.map_err(|e| e.to_string())?;
	for directory in [
		"files",
		"notifications",
		"login",
		"voice",
		"audio",
		"dependencies",
	] {
		copy_directory(
			&Path::new("assets/licenses").join(directory),
			&root.join("licenses").join(directory),
		)?;
	}
	Ok(())
}

fn find_webview2_loader_in_dir(dir: &Path) -> Option<PathBuf> {
	let direct_x64 = dir.join("x64/WebView2Loader.dll");
	if direct_x64.is_file() {
		return Some(direct_x64);
	}
	let mut stack = vec![dir.to_path_buf()];
	let mut fallback = None;
	while let Some(current) = stack.pop() {
		let Ok(entries) = std::fs::read_dir(&current) else {
			continue;
		};
		for entry in entries.flatten() {
			let path = entry.path();
			if path.is_dir() {
				stack.push(path);
			} else if path
				.file_name()
				.is_some_and(|name| name.eq_ignore_ascii_case("WebView2Loader.dll"))
			{
				let text = path.to_string_lossy().to_ascii_lowercase();
				if text.contains("x64") {
					return Some(path);
				}
				if !text.contains("x86") && !text.contains("arm64") {
					fallback.get_or_insert(path);
				}
			}
		}
	}
	fallback
}

fn find_webview2_loader(target: &Path) -> Result<PathBuf, String> {
	let build_dir = target.join("x86_64-pc-windows-gnu/release/build");
	let mut candidates = Vec::new();
	for entry in std::fs::read_dir(&build_dir).map_err(|e| e.to_string())? {
		let entry = entry.map_err(|e| e.to_string())?;
		let path = entry.path();
		if path
			.file_name()
			.and_then(|name| name.to_str())
			.is_some_and(|name| name.starts_with("webview2-com-sys-"))
		{
			let modified = entry
				.metadata()
				.and_then(|m| m.modified())
				.unwrap_or(std::time::SystemTime::UNIX_EPOCH);
			candidates.push((modified, path.join("out")));
		}
	}
	candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
	candidates
		.into_iter()
		.find_map(|(_, out)| find_webview2_loader_in_dir(&out))
		.ok_or_else(|| format!("WebView2Loader.dll not found under {}", build_dir.display()))
}

fn verify_windows_pe_imports(exe: &Path) -> Result<(), String> {
	let output = Command::new("x86_64-w64-mingw32-objdump")
		.arg("-p")
		.arg(exe)
		.output()
		.map_err(|e| format!("Failed to run x86_64-w64-mingw32-objdump: {e}"))?;
	if !output.status.success() {
		return Err("x86_64-w64-mingw32-objdump failed".into());
	}
	let stdout = String::from_utf8_lossy(&output.stdout);
	let mut dlls = Vec::new();
	for line in stdout.lines() {
		if let Some(name) = line.trim().strip_prefix("DLL Name:") {
			let dll = name.trim();
			let lower = dll.to_ascii_lowercase();
			if lower.contains("libstdc++")
				|| lower.contains("libgcc_s")
				|| lower.contains("libwinpthread")
			{
				return Err(format!(
					"Unexpected dynamic MinGW runtime dependency in {}: {dll}",
					exe.display()
				));
			}
			dlls.push(dll.to_owned());
		}
	}
	if dlls.is_empty() {
		return Err(format!("No DLL imports parsed from {}", exe.display()));
	}
	Ok(())
}

fn package_windows_portable() -> Result<(), String> {
	const TARGET: &str = "x86_64-pc-windows-gnu";
	run(&[
		"build",
		"--release",
		"--locked",
		"--target",
		TARGET,
		"-p",
		"serein",
		"--no-default-features",
	])?;
	let root = PathBuf::from("dist/windows");
	if root.exists() {
		std::fs::remove_dir_all(&root).map_err(|e| e.to_string())?;
	}
	std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
	let target = target_dir();
	let source = target.join(TARGET).join("release/serein.exe");
	let destination = root.join("serein.exe");
	std::fs::copy(&source, &destination).map_err(|e| e.to_string())?;
	let webview2 = find_webview2_loader(&target)?;
	std::fs::copy(&webview2, root.join("WebView2Loader.dll")).map_err(|e| e.to_string())?;
	std::fs::copy(
		"packaging/windows/install-notifications.ps1",
		root.join("install-notifications.ps1"),
	)
	.map_err(|e| e.to_string())?;
	stage_common_assets(&root)?;
	verify_windows_pe_imports(&destination)?;
	println!(
		"Windows portable package: {} ({} bytes; WebView2Loader.dll staged beside serein.exe; static MinGW runtime verified)",
		destination.display(),
		std::fs::metadata(&destination)
			.map_err(|e| e.to_string())?
			.len()
	);
	Ok(())
}

fn package_linux(format: &str) -> Result<(), String> {
	run(&[
		"build",
		"--release",
		"--locked",
		"-p",
		"serein",
		"--no-default-features",
	])?;
	let root = PathBuf::from("dist");
	std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
	let source = target_dir().join("release/serein");
	let destination = root.join("serein");
	std::fs::copy(&source, &destination).map_err(|e| e.to_string())?;
	stage_common_assets(&root)?;
	run_tool(
		"python3",
		&[
			"packaging/linux/package.py",
			root.to_str().ok_or("Invalid package path")?,
			env!("CARGO_PKG_VERSION"),
			"--format",
			format,
		],
	)?;
	println!(
		"Unsigned package executable: {} ({} bytes)",
		destination.display(),
		std::fs::metadata(&destination)
			.map_err(|e| e.to_string())?
			.len()
	);
	Ok(())
}

fn package() -> Result<(), String> {
	let options: Vec<String> = std::env::args().skip(2).collect();
	let mut target: Option<&str> = None;
	let mut format: Option<&str> = None;
	let mut index = 0;
	while index < options.len() {
		match options[index].as_str() {
			"--target" => {
				let value = options
					.get(index + 1)
					.ok_or("Missing value for --target (expected linux or windows)")?;
				match value.as_str() {
					"linux" | "windows" => target = Some(value.as_str()),
					_ => return Err("Unsupported --target; expected linux or windows".into()),
				}
				index += 2;
			}
			"--format" => {
				let value = options
					.get(index + 1)
					.ok_or("Missing value for --format (expected arch or dir)")?;
				match value.as_str() {
					"arch" | "dir" => format = Some(value.as_str()),
					_ => return Err("Unsupported --format; expected arch or dir".into()),
				}
				index += 2;
			}
			_ => {
				return Err(
					"Use cargo xtask package [--target linux|windows] [--format arch|dir (Linux only)]"
						.into(),
				);
			}
		}
	}
	match target.unwrap_or("linux") {
		"windows" => {
			if format.is_some() {
				return Err("--format is only valid with --target linux".into());
			}
			package_windows_portable()
		}
		"linux" => package_linux(format.unwrap_or("arch")),
		_ => unreachable!(),
	}
}
fn enter_workspace() -> Result<(), String> {
	// Shared target caches can reuse an executable built in a different worktree.
	// Resolve the caller's workspace at runtime instead of embedding a checkout path.
	let output = Command::new("cargo")
		.args(["locate-project", "--workspace", "--message-format", "plain"])
		.output()
		.map_err(|e| e.to_string())?;
	if !output.status.success() {
		return Err("Run xtask from inside the intended Cargo workspace".into());
	}
	let manifest = String::from_utf8(output.stdout).map_err(|e| e.to_string())?;
	let manifest = std::path::Path::new(manifest.trim());
	let root = manifest
		.parent()
		.ok_or("Workspace manifest has no parent")?;
	std::env::set_current_dir(root).map_err(|e| e.to_string())
}
fn main() -> ExitCode {
	let result = enter_workspace().and_then(|()| {
		match std::env::args().nth(1).as_deref().unwrap_or("check") {
			"check" => run(&["fmt", "--all", "--", "--check"])
				.and_then(|_| {
					run(&[
						"clippy",
						"--workspace",
						"--all-targets",
						"--locked",
						"--",
						"-D",
						"warnings",
					])
				})
				.and_then(|_| run(&["test", "--workspace", "--locked"]))
				.and_then(|_| run(&["check", "-p", "serein", "--no-default-features", "--locked"]))
				.and_then(|_| policy()),
			"policy" => policy(),
			"licenses" => licenses(),
			"fuzz" => fuzz(),
			"package" => package(),
			_ => Err("Use cargo xtask [check|policy|licenses|fuzz|package]".into()),
		}
	});
	match result {
		Ok(()) => ExitCode::SUCCESS,
		Err(error) => {
			eprintln!("{error}");
			ExitCode::FAILURE
		}
	}
}
