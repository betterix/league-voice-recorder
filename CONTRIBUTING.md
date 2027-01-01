# Contributing to League Voice Recorder

Thank you for your interest in contributing to **League Voice Recorder & Replay Synchronizer**! 🚀

This project is built to empower competitive League of Legends teams, coaches, and players with automated scrim voice recording and frame-accurate replay synchronization. We welcome contributions from developers, translators, designers, and esports enthusiasts of all skill levels.

---

## 📜 Code of Conduct

By participating in this project, you agree to abide by our [Code of Conduct](CODE_OF_CONDUCT.md). Please report any unacceptable behavior to **szabozsolt430@gmail.com**.

---

## 🗺️ How Can You Contribute?

### 1. 🌐 Contributing Translations (i18n)
You don't need to know Rust to contribute! Anyone can add a new language translation:
1. Navigate to the [`locales/`](locales/) directory.
2. Copy [`locales/en.json`](locales/en.json) to a new file named with your ISO language code (e.g., `locales/de.json`, `locales/fr.json`, `locales/es.json`).
3. Set the `"__language_name__"` property to your language's native name (e.g., `"Deutsch"`, `"Français"`, `"Español"`).
4. Translate the string values while keeping the `{placeholder}` variables intact.
5. Register the embedded locale in `src/i18n/mod.rs` and submit a Pull Request.

### 2. 🐛 Reporting Bugs
Before creating an issue, please:
- Check existing [GitHub Issues](https://github.com/betterix/league-voice-recorder/issues) to ensure it hasn't already been reported.
- Verify your environment:
  - Windows 10 or 11 (64-bit)
  - `EnableReplayApi=1` in League's `Config/game.cfg` (or use the in-app **1-Click Enable** button)
- Use our [Bug Report Form](https://github.com/betterix/league-voice-recorder/issues/new?template=bug_report.yml) and include relevant logs from the in-app **Activity Log** tab (using the **Copy Log** button).

### 3. 💡 Suggesting Enhancements
Have an idea to improve scrimmage reviews, hotkeys, HUD overlays, or performance?
- Submit a [Feature Request Form](https://github.com/betterix/league-voice-recorder/issues/new?template=feature_request.yml).
- Describe the problem it solves and how you envision the feature working during scrims or VOD reviews.

### 4. 💻 Code Contributions

#### Development Prerequisites
- **Windows 10 or 11** (64-bit)
- **Rust** (Rust 2024 Edition, latest stable via [rustup](https://rustup.rs/))
- **Windows 10/11 SDK** (`fxc.exe` for release HLSL shader compilation)
- **Git** for version control
- *(Optional)* **NSIS** (`makensis`) if testing changes to `installer.nsi`

#### Local Setup Workflow
```powershell
# 1. Fork and clone your repository fork
git clone https://github.com/<your-username>/league-voice-recorder.git
cd league-voice-recorder

# 2. Check compilation across all targets
cargo check --all-targets

# 3. Launch the native gpui-kit desktop GUI locally
cargo run --bin league-voice-recorder
```

#### Running Tests & Linters
Every Pull Request must pass the automated test suite and lint checks:

```powershell
# Run the unit test suite (40 unit tests)
cargo test --lib -- --test-threads=1

# Check for unused code / imports / variables
cargo clippy --all-targets -- -A clippy::all -W dead_code -W unused_imports -W unused_variables -W unused_mut

# Build optimized standalone release executable
cargo build --release
```

---

## 🏛️ Core Architectural Invariants

When submitting code changes, please keep these engineering rules in mind:

1. **Pure Native Rust UI (`gpui-kit` / `gpui-fast`)**: All UI lives in `src/ui/` using `gpui-kit` (Direct3D 11). Never introduce Node.js, Electron, or WebView2 dependencies, and keep background threads off the UI render loop by sharing state through `AppState` (`Arc<Mutex<...>>` / atomics).
2. **Audio Timing Integrity**: Sample zero in exported `<GameID>.mp3` files must match in-game `game_time = 0.000`. Never alter the alignment or pause-lag truncation formulas in `src/audio/timeline.rs` or `src/record/engine.rs` without deterministic test coverage.
3. **Zero-RAM Disk Streaming**: Raw PCM audio must always stream directly to disk chunks (`%LOCALAPPDATA%/Temp/`); never accumulate uncompressed match audio buffers in RAM.
4. **Discord Process-Tree Isolation**: Loopback capture in `src/audio/capture.rs` attaches exclusively to Discord via WASAPI per-process loopback (`wasapi::AudioClient::new_application_loopback_client(discord_pid, true).join()`). Never fall back to general speaker loopback.
5. **Vanguard & Riot API Compliance**: Never introduce DLL injection, process memory reading, or virtual audio drivers. All game communication must use Riot's official localhost endpoints (`:2999`, LCU lockfile) and Windows WASAPI.

---

## 🔀 Pull Request Guidelines

1. **Branch Naming**: Use descriptive branch names:
   - `feat/feature-name`
   - `fix/bug-description`
   - `i18n/language-code`
   - `docs/documentation-update`
2. **Commit Messages**: Follow [Conventional Commits](https://www.conventionalcommits.org/):
   - `feat: add microphone hover marquee in selector`
   - `fix: resolve mute desync on audio buffer wrap`
   - `docs: update contributing guide for Rust 2024 + gpui-kit`
   - `i18n: add French community translation`
3. **Verify Tests**: Ensure `cargo test --lib -- --test-threads=1` passes 100% and `cargo check --all-targets` builds with zero warnings before opening your PR.

---

Thank you for helping make scrimmage voice review seamless for the League esports community! 🎮🎙️
