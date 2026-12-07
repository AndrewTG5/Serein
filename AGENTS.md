# Serein agent guide

Serein is an unofficial native Rust/egui client for existing Discord accounts. It is not a bot,
backend, web wrapper, or separate voice service.

## Product and security boundaries

- Voice ships in every build. Keep media processing outside UI rendering and audio callbacks.
- Bound local caches, payloads and queues by bytes and item count.
- Prefer the OS credential store for saved tokens. Fall back to plaintext login files only when
  no OS credential store exists (never for a locked or failing one); keep files private, bounded
  and removable. Redact active secrets in memory.
- Authentication and user-solved invite verification may use only the temporary webviews and
  handoff limits described in the relevant auth docs.
- No credential extraction, challenge bypass, telemetry, unbounded logs, backend or account system.
- Use synthetic/offline data by default. Live tests need the owner’s explicit developer-session
  gate and control of the private conversation. Never ask for credentials.
- Label protocol claims as documented, restricted, unofficial or unverified. Fixtures and builds
  are not evidence of a working Discord client.

Read the code and only the docs relevant to the requested change. Useful references: `docs/design.md`
for UI, `docs/discord-compatibility.md` for protocol, `docs/storage-policy.md` for persistence,
`docs/platform-support.md` for platform work, and the extension SDK docs for authoring changes.

## Delivery

This is a personal fork with no intention of contributing changes upstream. Work directly on `main`
and commit changes locally using scoped Conventional Commits — no upstream PRs, no review-bot
prompts, no screenshot PR templates, and **never push to `origin` unless the user explicitly asks**.

Outside `!fast`, use the pinned toolchain and lockfile:
- Run `cargo xtask check` on Linux (formatting, workspace Clippy with `-D warnings`, workspace tests,
  `--no-default-features` check, and policy checks).
- Whenever touching Windows or shared code, verify `x86_64-pc-windows-gnu` cross-compilation
  (`cargo clippy --target x86_64-pc-windows-gnu --locked -p serein --no-default-features -- -D warnings`
  and/or `cargo xtask package --target windows`).
- Run `node tests/login-handoff.cjs` for auth changes and `cargo xtask package` /
  `cargo xtask package --target windows` for runtime changes. Use synthetic fixtures. Report checks
  and limitations accurately.

### `!fast`

Implement locally and run only the smallest useful debug command. Skip tests, packages, commits,
and pushes. Keep changes uncommitted until confirmed. Never include unrelated work.

## Localization

User-facing text goes through Fluent keys in `crates/ui/locales`. Add every new key, and update
every changed one, in all catalogs in the same change, translated rather than copied from
English. The `i18n` test that formats every English message in every catalog enforces this.

## Tests

Write few, high-signal tests. A test must plausibly catch a regression that the compiler, Clippy or
a quick read of the code would not. Prefer extending an existing test over adding a near-duplicate.

- Write: wire/protocol parsing including malformed input, byte/item bounds, security boundaries
  (redaction, credentials, permissions, sandbox, auth handoff), persistence and migrations, state
  reconciliation/ordering, and a regression test for each real bug fix.
- Do not write: tests restating types, derives, defaults or constants; mirrors of the implementation;
  pinned copy text, colors, sizes or layout values; "renders without panic" UI smoke tests; tests of
  std or third-party behaviour; real sleeps or wall-clock performance asserts; table rows that hit
  the same branch.
- Delete tests in those categories when you touch them instead of updating them.

## Repository map

- `crates/model`, `discord-protocol`: entities and bounded wire parsing.
- `crates/client-core`, `session-cache`: state, reconciliation and bounded RAM.
- `crates/discord-api`, `discord-gateway`, `discord-voice`: transports and voice.
- `crates/deepfilternet`: DeepFilterNet3 noise suppression with embedded weights.
- `crates/local-store`, `platform`: persistence and native integrations.
- `crates/ui`, `apps/desktop`: interface and app wiring.
- `crates/test-support`, `tools/replay-bench`: synthetic fixtures and workloads.

## Git

- Remotes: `origin` (`AndrewTG5/Serein.git`), `upstream` (`https://github.com/ViceVerse-cz/Serein.git`).
- Commit directly to `main` locally; preserve unrelated dirty files if present. Do not push
  automatically.
- When merging changes from `upstream/main`:
  1. Consult the **Fork customizations & upstream merge policy** section below before resolving any
     conflict or accepting new upstream files.
  2. Preserve all fork removals and customizations listed below. If upstream re-introduces a deleted
     macOS/updater/X11/non-target file or adds an ambiguous new platform/hardware dependency or UI
     feature that interacts with these customizations, **stop and ask the user** instead of guessing.
  3. Re-verify both Linux (`cargo xtask check`) and Windows GNU cross-compilation after any merge.

## Fork customizations & upstream merge policy

This fork builds **only** on this Arch Linux machine for exactly two machines:

1. **Linux target:** Intel Core Ultra 7 258V (Lunar Lake) on Arch Linux, **KDE Plasma on Wayland only**.
   Linux builds must always use `march=lunarlake` (`-C target-cpu=lunarlake` / `-march=lunarlake`).
2. **Windows target:** AMD Ryzen 9 9950X3D (iGPU disabled in BIOS) + NVIDIA RTX 5070 Ti on **Windows 11 x86_64**, cross-compiled
   from Arch Linux using **`x86_64-pc-windows-gnu` (mingw-w64)**. Windows builds must always use
   `march=znver5` (`-C target-cpu=znver5` / `-march=znver5`).

When merging upstream, maintain these intentional fork decisions:

- **No macOS support:** All macOS modules, dependencies (`objc2-*`, `screencapturekit`, `mac-usernotifications`,
  `block2`, `dispatch2`, `symphonia` in `platform`), `apps/desktop/build.rs` plist/Swift logic,
  `crates/discord-voice/build.rs`, `packaging/macos/`, `Casks/`, `GraphicsApi::Metal`, and
  `SourceId::SystemPicker` are removed. Reject upstream macOS changes in Serein's own crates/tools.
- **No auto-update & no Diagnostics settings UI:** `apps/desktop/src/updater*.rs`, `updater_linux.sh`,
  title-bar/account-card update banners, `Page::Updates`, `Updates` state/settings, the Support &
  diagnostics settings UI, `AppPreferences::{auto_update, update_nightly}`, and deps `md4`, `semver`,
  `zip` are removed. **Keep** `MessagingUi::reconnecting_banner`, `MessagingUi::diagnostic_info`, and
  `MessagingUi::copy_diagnostic_info` (used by the gateway banner and sign-in screen), and keep
  `extensions::AppView::Updates` mapped to `Page::General` for WASM extension compatibility.
- **No extensions, custom themes, or Theme Maker:** The Wasm extension runtime and plugin/theme
  ecosystem (`crates/extensions/`, `extensions/`, `examples/extensions/`, `.agents/skills/serein-sdk-wiki/`,
  `docs/{extensions,extension-sdk-*,theme-api}.md`, `wasmi`, `Page::Extensions`, `Page::Themes`,
  `section-customization`, `Theme Maker`, `api_proxy`, `proxy_credentials`, custom Rich Presence,
  custom Start Screen, `interface_tweaks`, `PluginWindowSize`, extension/theme file dialogs, and
  example tools `extension_settings` / `protector_lifecycle`) are completely removed. Only built-in
  Appearance settings (Light/Dark/System, `design::Variant::ALL` presets, custom `primary_color` hex,
  custom font, window transparency/blur) and built-in `image_sharing` remain.
- **Built-in Message Delete Protection:** `AppPreferences::preserve_deleted_messages` (default `true`)
  is exposed as the `"Keep deleted messages"` switch under Settings -> Chat and wired into
  `client-core` / `session-cache` (`set_preserve_deleted_messages`). Deleted messages remain in
  session-only bounded RAM (no SQLite message-table schema changes) with danger-red text highlight,
  a muted `(deleted)` tag alongside `(edited)`, frozen reactions, disabled Discord service actions,
  and right-click `"Toggle Deleted Highlight"` / `"Remove Message"` actions.
- **No outbound Spotify integration, local game detection, or local Rich Presence:**
  - Outbound Spotify polling and Gateway publication (`apps/desktop/src/spotify.rs`,
    `apps/desktop/examples/spotify_activity.rs`, `discord-api::spotify`, `discord-protocol::spotify`,
    `discord-gateway::activity` Spotify state) are removed. Passive display of other users' Spotify
    activities and profile connections remains.
  - Local game detection, Registered Games settings/persistence, local Rich Presence IPC/WebSocket
    server, and RPC invites (`apps/desktop/src/game_activity*`, `apps/desktop/src/registered_games.rs`,
    `platform::{game_activity,processes}`, `discord-api::{rpc,external_assets}`, `discord-api::activity_sharing`
    sharing settings, `discord-protocol::{rpc,activity_sessions}`, `model::registered_games`,
    `ui::registered_games`, `Page::Activity`, `client-core::presence` `local_game_activity`,
    `local-store` `game_activity` table, and `tokio-tungstenite` dep) are removed. Keep passive
    display of remote game/Rich Presence activities, account Online/Idle/DND/Invisible + custom
    status + AFK auto-idle, and lazy `<@$GAME_ID>` chat game mentions (`apps/desktop/src/game_mentions.rs`
    with `discord-api::detectable`).
- **No system-wide / global hotkeys:** OS/global hotkey listeners (`platform::hotkeys`,
  `global-hotkey` dep, Wayland `GlobalShortcuts` portal / `global_shortcuts` ashpd feature,
  `KeybindAction::is_global`, `Keybinds::global_enabled`, and global keybind toggle UI) are removed.
  All shortcuts — including `ToggleMute`, `ToggleDeafen`, `PushToTalk`, and `PushToMute` — work
  only while Serein is focused.
- **Linux = KDE Plasma on Wayland + Intel Lunar Lake only:**
  - X11 is removed (`eframe/x11`, `x11-dl`, `SourceId::X11Desktop`, `ximagesrc`, `window_effects/x11.rs`,
    X11 hotkey polling, `x11_idle`, X11 post-show maximize, X11 Arch runtime deps).
  - Non-KDE desktop workarounds are removed: Hyprland tray socket & `SystemClock` workaround, Niri PTS
    probe & tray IPC (`crates/platform/src/compositor/niri.rs`, `Backend::Niri`, `parks_in_reach`),
    COSMIC `copy_first`, GNOME `wayland-csd-adwaita` / Mutter idle / `gsettings` theme fallback.
  - Non-target Linux GPU paths are removed: NVIDIA-on-Linux (`nvh264enc`, GL mixer, PCI `0x10de`,
    `crates/discord-voice/src/teardown.rs`, `skip_nvidia_decoders` in `crates/platform/src/video/gst.rs`),
    AMD PCI ID (`0x1002`), and legacy `vaapih264enc`.
    Keep modern VA-API (`vah264enc` + `vapostproc`) + OpenH264 software fallback, KDE KWin D-Bus
    script hiding (PID-based only), Wayland protocols (`ext-background-effect-v1`,
    `ext-idle-notify-v1`), and freedesktop portals (`ScreenCast`, `Settings`, `Inhibit`).
  - Flatpak/AppImage/Snap runtime checks (`FLATPAK_ID`, `ensure_webkit_locale`, Flatpak KWin/tray/audio
    branches) are removed.
- **Separate Linux Wayland trackpad scrolling & coasting:** In `crates/ui/src/scroll.rs`
  (`apply_preferences`, without modifying `vendor/egui`), `MouseWheelUnit::Point` (Wayland
  trackpad) and `MouseWheelUnit::Line`/`Page` (mouse wheel) use independent pipelines: trackpads
  apply `TRACKPAD_BASE_SCALE` (`4.0` on Linux, `1.0` on Windows) plus
  `ReadingPreferences::trackpad_scroll_speed_percent` (`25..=500%`, default `100%`), preserve
  `TouchPhase::Start`/`End` deltas, track 1:1 with zero added lag while fingers are down, and
  synthesize client-side inertial coasting on lift when `smooth_scrolling` is enabled.
  `trackpad_scroll_speed_percent` is persisted in SQLite (`local-store`) via a
  `pragma_table_info('reading_preferences')` `ALTER TABLE` check without bumping `NATIVE_SCHEMA`,
  and is exposed as a Linux-only slider under Settings -> Chat -> Scrolling alongside Mouse wheel speed.
  **Upstream merge note:** Upstream may implement a similar scrolling/trackpad feature; when merging
  upstream scrolling changes, present the differences between the upstream version and our fork version
  to the user as a question on which one to keep rather than silently choosing one.
- **Windows = Windows 11 x64 26H2 or later (`x86_64-pc-windows-gnu`) portable package:**
  - Cross-compiled via `mingw-w64` (`x86_64-w64-mingw32-gcc` / `g++` / `ar` / `windres`) with static
    MinGW C++/GCC/winpthread runtime linking (`-static-libgcc`, `-static-libstdc++`, `-Wl,-Bstatic -lstdc++ -lwinpthread`,
    `BORING_BSSL_RUST_CPPLIB="static:-bundle=stdc++"`, and `CXXSTDLIB=""` for C++ crates)
    configured in `.cargo/config.toml`, `packaging/windows/x86_64-mingw32.cmake` (which also disables
    BoringSSL NASM assembly via `OPENSSL_NO_ASM` for `btls-sys`), and `apps/desktop/build.rs` (drops `find-msvc-tools`).
  - **Keep Windows WebView2 (`wry` / `webview2-com-sys`)** for hosted login and hCaptcha; under GNU it
    requires `WebView2Loader.dll` beside `serein.exe` in `dist/windows/`.
  - Windows 10 (<20348) multi-lane per-app WASAPI audio fallback (`RtlGetVersion` / `#[link(name = "ntdll")]`)
    and Windows ARM64 (`boringssl-arm64-msvc.cmake`) are removed. Always use Win11
    `PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE` for display share audio.
  - Keep WGC screen capture, Media Foundation hardware video encode/decode, and `timer.rs`.
- **Vulkan-only graphics API & no Windows transparency/blur:**
  - `eframe` uses `wgpu_no_default_features` and `apps/desktop` pulls `wgpu` directly with only
    `std`, `parking_lot`, `vulkan`, and `wgsl` (no DX12, OpenGL/GLES, Metal, WebGPU, or WebGL).
  - `apps/desktop/src/gpu.rs` forces `wgpu::Backends::VULKAN` and sets
    `wgpu::MemoryHints::MemoryUsage` unconditionally.
  - `crates/model/src/graphics.rs` (`GraphicsApi`, `GpuPreference`),
    `AppPreferences::{graphics_api, gpu_preference}`, `MessagingUi::{gpu_preference, graphics_api,
    startup_graphics_api, available_graphics_apis, graphics_api_env_override}`, and the Settings ->
    General -> Graphics section are removed; `MessagingUi::gpu_adapter` and simplified
    `diagnostic_info()` remain.
  - Windows transparency and DWM Acrylic blur (`crates/platform/src/window_effects/dwm.rs`,
    `Win32_Graphics_Dwm`, Windows `Window effects` Appearance UI, and Windows Setup `Window` step)
    are removed while `platform::window_effects::visual_styles()` (`IsAppThemed`) for Windows 11
    rounded corners and Linux Wayland transparency/blur remain.
- **No steady refresh rate / G-SYNC detection:** `platform::gsync` (`nvapi64.dll` VRR detection),
  `AppPreferences::{steady_refresh_rate, steady_refresh_prompted}`, `MessagingUi::show_steady_refresh_prompt`,
  the General -> Graphics `Steady refresh rate` toggle, continuous VRR repaint loop, and
  `--demo-steady-refresh` / `--demo-gsync-prompt` flags are removed. Keep `monitor_period` /
  `frame_period()` for normal animation and drag cadence.
- **No outbound local camera support:** All local webcam discovery, capture, encoding, preview, and
  sending (`crates/discord-voice/src/{camera.rs,camera_video.rs,camera/}`, `camera_format`/`camera_fps_probe`
  examples, `apps/desktop/src/camera_gateway_demo.rs`, `CameraFrameRate`, `Command::SetCamera`,
  `Win32_Media_DirectShow` feature and Linux `image/jpeg` feature in `discord-voice`, Voice settings
  Camera section, and call-bar/voice-card camera buttons) are removed. Gateway Op 4 always sends
  `"self_video": false`, and Voice transport Op 0/Op 1 advertises receive-only video (`encode: false,
  decode: true`). **Keep** passive viewing of remote participants' cameras (`voice_remote_video`,
  `video_receive.rs`) and `Sound::CameraOn` (re-wired in `CallCues` to fire when a remote participant
  enables their camera).
- **Deleted upstream CI & non-target packaging:** `.github/workflows/`, `.github/release/`,
  `packaging/{macos,appimage,flatpak,nix,repositories,aur}`, `Casks/`, `flake.nix`, `flake.lock`,
  `.alejandra.toml`, `packaging/linux/install-build-deps.sh`, deb/rpm support in `packaging/linux/package.py`,
  and `packaging/windows/{boringssl-arm64-msvc.cmake,installer.nsi,setup.ps1,test_installer.py,serein-portable.cmd}`
  are removed. Only Arch/Linux (`arch`/`dir`) and Windows portable (`dist/windows/`) packaging exist.
- **Unpatched crates.io resolution for `gpu-allocator`, `davey`, and `wry`:** `vendor/gpu-allocator`,
  `vendor/davey`, and `vendor/wry` are removed on this fork in favor of crates.io (Vulkan-only so
  `gpu-allocator` D3D12 bindings are unused, and `davey`/`wry` manifest-only patches are unnecessary
  for native builds).
- **KDE Plasma 6 XDG autostart & cross-platform hide-to-tray `--start-minimized`:**
  - `crates/platform/src/startup.rs` + `crates/platform/src/startup/linux.rs` enable opt-in
    autostart on Linux via `$XDG_CONFIG_HOME/autostart/cz.viceverse.serein.desktop` (tolerating
    Plasma System Settings `Hidden=true` / `X-GNOME-Autostart-enabled=false` and extra keys while
    validating `Exec=` against `current_exe()`).
  - `crates/platform/src/tray/linux.rs` (`Tray::new_with_wait`) and
    `crates/platform/src/compositor/kwin.rs` (`KWin::detect_with` + `windowAdded` fallback) retry
    D-Bus readiness for up to 15 s on `--autostart` launches.
  - `apps/desktop/src/tray_window.rs` (`sync_start_hidden`) hides `--start-minimized` launches
    directly to the system tray on both Windows (`with_visible(false)`) and Plasma 6 (KWin hide)
    when `minimize_to_tray` is enabled and ready, falling back to taskbar-minimized otherwise.
- **Offline-only local spellcheck:** Keep `spellbook`/`whatlang` composer spellcheck
  (`apps/desktop/src/spelling.rs`, `crates/ui/src/spelling.rs`), but strip GitHub/LibreOffice
  dictionary downloads and cache eviction; discover and load `.aff`/`.dic` pairs strictly from
  local directories (`$XDG_DATA_DIRS/{hunspell,myspell,myspell/dicts}` + `<app_data>/dictionaries`
  on Linux, `<app_data>/dictionaries` + `<exe_dir>/dictionaries` on Windows).
- **Direct audio link playback only (no SoundCloud scraping):** Keep documented `audio` embed
  inline playback via Discord's media proxy (`ui::audio_link`, range streaming in
  `apps/desktop/src/audio/source.rs` and `streaming.rs`), and keep
  `apps/desktop/src/audio/soundcloud.rs`, `ui::soundcloud_track`, and SoundCloud embed routing
  removed.
- **No Restart Serein action or shortcut:** Keep `platform::tray::Event::Restart`, tray
  `"Restart Serein"`, `Ctrl+R` app restart, `restart_on_exit`, and `single_instance` restart
  hand-off removed.
- **No native proxy routing, DPI bypass, WARP, or auto-probe:** Keep
  `apps/desktop/src/{network,proxy_auth}.rs`, `crates/client-core/src/network_bypass.rs`,
  `crates/model/src/network_bypass.rs`, `crates/platform/src/proxy_credentials.rs`,
  `crates/ui/src/proxy_auth.rs`, `Page::Network`, `AppPreferences::network_bypass`, and
  `RoutedClient` / `ProxyState` transport hooks removed; keep only the 4-line `wss://` +
  trailing `/` endpoint normalization in `crates/discord-voice/src/transport.rs`.
- **Merge-conflict hygiene (do NOT modify):** Leave the remaining `vendor/` crates (`vendor/egui/`,
  `vendor/hpke-rs/`, `vendor/smithay-clipboard/`), unused keys in `crates/ui/locales/*/main.ftl`, and
  `assets/licenses/dependencies/` untouched so upstream dependency and i18n bumps merge without
  gratuitous conflicts.
