# AGENTS.md — League Voice Recorder Architecture & Operations Manual

Welcome to the **League Voice Recorder** developer and AI agent manual. This document explains the architecture, data flows, APIs, operational nuances, and engineering invariants of the native Rust + **gpui-kit / gpui-fast** (Direct3D 11) implementation.

---

## 1. Project Purpose & Core Concept

In competitive League of Legends scrimmages and tournament matches, reviewing gameplay with synchronized team communications is critical for team improvement.

This project solves two primary problems:
1. **Automated Scrim Voice Recording (`src/record/`)**: Monitors the active League of Legends client. When a match starts, it automatically captures team Discord voice chat (via WASAPI loopback) along with the player's microphone, dynamically handles in-game pauses, stops when the game ends, extracts the official Riot Game ID, and converts the recording into a compressed `.mp3` file named `<GameID>.mp3`.
2. **Automated Replay Audio Synchronization (`src/replay/`)**: When the user opens any `.rofl` replay in the League client, it detects the running replay, parses the Game ID from the file name, locates the matching `<GameID>.mp3`, and plays the audio via the embedded Rodio audio engine while continuously synchronizing playback time and playback speed (0.5x, 1x, 2x, 4x, etc.) with the League replay playback API.

The project provides:
- A modern GPU-accelerated desktop GUI built with **gpui-kit 1.2** (`gpui-fast` Direct3D 11 + `fxc.exe` pre-compiled HLSL shaders) in pure Rust with zero WebView2/Node.js overhead, using native `gpui-kit` components (`Dialog`, `TabBar`, `Notification`, `Tooltip`, `Alert`, `Tag`, `Spinner`, `Empty`, `Clipboard`, `Kbd`) and a 60 FPS hover-marquee microphone selector (`MicSelectItem`).
- An in-game floating HUD overlay (`src/ui/overlay_window.rs`) supporting selective Win32 click-through transparency (`WS_EX_TRANSPARENT`), native window dragging, and dual GradeX visualization modes.
- System tray minimization with native Windows alerts (`MessageBeep`, balloon notifications).

---

## 2. Repository & Package Structure

```text
league-voice-recorder/
│
├── Cargo.toml               # Rust dependencies (Rust 2024 Edition), workspace profile, and gpui-kit features
├── build.rs                 # Win32 Common-Controls v6 manifest & icon embedding
├── installer.nsi            # NSIS Modern Setup Wizard script (Unicode, x64, autostart, uninstall)
│
├── src/                     # Core Native Rust Application Engine
│   ├── main.rs              # Application entrypoint, gpui-kit window lifecycle, system tray & overlay coordinator
│   ├── lib.rs               # Library root exporting modules for unit and integration tests
│   ├── app_backend.rs       # Shared AppState, Win32 hooks, audio/cloud/updater backend bridges
│   │
│   ├── audio/               # Hardware Audio Capture & Streaming Engine
│   │   ├── mod.rs           # Module exports & shared audio types
│   │   ├── capture.rs       # CPAL WASAPI loopback & microphone capture with headless VM fallback
│   │   ├── encoder.rs       # Streaming MP3 mixer & pure-Rust encoder (rusty_mp3)
│   │   └── timeline.rs      # Sample-accurate match alignment & in-place pause lag truncation
│   │
│   ├── config/              # Configuration & DPAPI secret management
│   │   ├── mod.rs           # config.json load/save & path resolver
│   │   └── secret.rs        # Windows CryptProtectData / CryptUnprotectData encryption
│   │
│   ├── record/              # Live Scrim Recording Engine
│   │   ├── mod.rs           # Module exports & recording state structures
│   │   └── engine.rs        # Zero-latency trigger, auto-stop, and EOG match_data
│   │
│   ├── replay/              # Frame-Accurate Replay Synchronization
│   │   ├── mod.rs           # Module exports & replay state structures
│   │   ├── engine.rs        # Replay synchronization watcher and state machine
│   │   ├── api.rs           # Targeted League Replay API polling (:2999/replay/playback)
│   │   ├── player.rs        # Rodio audio player wrapper (instant seek, speed, volume, mute)
│   │   ├── process.rs       # sysinfo command-line inspector for .rofl process detection
│   │   └── config.rs        # game.cfg EnableReplayApi 1-click auto-configurator
│   │
│   ├── lcu/                 # League Client Update & Live API
│   │   ├── mod.rs           # Module exports
│   │   ├── live_api.rs      # Targeted LiveClientData polling (:2999)
│   │   └── lockfile.rs      # LCU lockfile parser, lol-gameflow Game ID & EOG stats block query
│   │
│   ├── discord_ipc/         # Discord Local IPC
│   │   └── mod.rs           # Named pipe client (\\.\pipe\discord-ipc-*) with pre-auth UI prompt & mute/deafen sync
│   │
│   ├── cloud_sync/          # Scrim Cloud Synchronization
│   │   └── mod.rs           # REST client for league-voice-recorder-backend with DPAPI & RBAC
│   │
│   ├── overlay/             # In-Game Floating HUD Controller
│   │   └── mod.rs           # Multi-window HUD overlay controller, Win32 transparency & dragging
│   │
│   ├── scrim_meta/          # Scrim Metadata Management
│   │   ├── mod.rs           # Module exports
│   │   └── id3.rs           # Studio-grade ID3v2 metadata chunking & custom frame tagging
│   │
│   ├── tray/                # System Tray Controller
│   │   └── mod.rs           # Tray icon, dynamic tooltips, and window visibility toggles
│   │
│   ├── updater/             # Auto-Update Checker
│   │   └── mod.rs           # GitHub release version comparison & update notification
│   │
│   └── i18n/                # Embedded Localization
│       └── mod.rs           # Zero-overhead embedded JSON translations (English & Hungarian)
│
├── ui/                      # Native gpui-kit / gpui-fast Frontend Layer (src/ui/)
│   ├── mod.rs               # UI module exports
│   ├── theme.rs             # Hextech Dark/Light color palette
│   ├── main_window.rs       # Desktop application interface, voice player modal, walkthrough & settings
│   ├── overlay_window.rs    # Borderless 350x76 floating HUD with 60 FPS GradeX waveforms
│   └── toast_window.rs      # Bottom-right system tray minimize notification toast
│
├── docs/                    # Exhaustive Architectural Documentation
│   ├── architecture.md      # System architecture, memory model, and tech stack
│   ├── recording.md         # Zero-latency match start, pause lag slicing, sample alignment
│   ├── replay_sync.md       # Replay process detection, Game ID extraction, Rodio player
│   ├── overlay.md           # In-game floating HUD overlay, dual modes, click-through
│   ├── cloud_sync.md        # Rust/Axum backend integration, DPAPI encryption, RBAC
│   ├── system_tray.md       # Tray minimization, tooltip states, alert sound
│   ├── configuration.md     # config.json schema, storage directory hierarchy
│   └── api_reference.md     # Native Rust AppState, backend bridges, and DTO payloads
│
├── locales/                 # Community i18n JSON translation files
│   ├── en.json              # English (default fallback)
│   └── hu.json              # Hungarian
│
├── assets/                  # High-resolution branding assets
│   ├── icon.ico             # Windows multi-resolution icon
│   ├── icon.png             # UI branding logo
│   └── icon.svg             # Scalable vector logo
│
├── .github/                 # GitHub CI/CD & Security Workflows
│   ├── workflows/
│   │   ├── codeql.yml       # Advanced CodeQL security analysis (Rust & JS/TS)
│   │   ├── release.yml      # Multi-artifact automated release packager with VirusTotal scan
│   │   └── pages.yml        # GitHub Pages showcase website deployment
│   └── dependabot.yml       # Automated dependency security updates (Cargo & Actions)
│
└── dist/                    # Compiled distribution binaries (staged releases)
    ├── LeagueVoiceRecorder.exe
    └── LeagueVoiceRecorder_0.7.8_x64-setup.exe
```

---

## 3. System Architecture & Component Reference

### 3.1 Recording Engine (`src/record/` & `src/audio/`)
- **Zero-Latency Match Start**: Uses a persistent HTTP keep-alive connection polling `https://127.0.0.1:2999/liveclientdata/gamestats` (with `allgamedata` and HTTP protocol fallback caching in `src/lcu/live_api.rs`). When the match begins, audio recording starts in under 1ms. Once `in_match` is active, the `is_replay_active()` guard is throttled to every `2s` to halve `:2999` polling traffic.
- **Zero-Churn Audio Streaming (`src/audio/capture.rs`)**: Disk writer threads reuse a single scratch `Vec<u8>` buffer across PCM chunks, and Discord WASAPI process loopback decodes stereo `f32` frames via contiguous slice chunking (`make_contiguous().chunks_exact(8)`) with pre-sized callback buffers.
- **Sample-Accurate Audio Alignment**:
  - `first_game_time` is recorded at the exact moment capture begins.
  - If recording starts after `00:00:00`, exact silence frames are prepended.
  - If recording starts before `00:00:00` during pre-game countdown, the initial frames are trimmed.
  - Result: `00:00:00` in the exported MP3 matches in-game `game_time = 0.000` frame-by-frame.
- **Zero-Drift Pause Detection & Disk Lag Truncation (`src/audio/timeline.rs`)**:
  - Live client data API polling detects match pause freezes.
  - The ~280ms detection lag is permanently sliced out by truncating both loopback and mic raw disk streams in-place (`pause_and_truncate_lag`).
- **Hands-Free Match Auto-Stop & EOG `match_data`**: When the match finishes and `<GameID>.mp3` is saved, the engine also retries `GET /lol-end-of-game/v1/eog-stats-block`, stores `recordings/match_data/{game_id}.json`, and resets UI state.

### 3.2 Replay Synchronizer (`src/replay/`)
- **ROFL Detection & Game ID Parsing**: Inspects active processes for `League of Legends.exe` containing `.rofl` command lines (`src/replay/process.rs`), parses the Game ID (e.g. `EUW1-8052864504.rofl`), and loads `<GameID>.mp3`. Once a replay session is locked (`had_active_replay`), `.rofl` command-line scanning is skipped on subsequent `50ms` ticks.
- **Targeted Replay API Polling (`:2999/replay/playback`)**:
  - Polls replay time, speed, and pause state every 50ms using targeted deserialization (`src/replay/api.rs`).
  - **Zero-Latency Unpause**: If unpausing at the same timestamp (`abs(game_time - paused_game_time) < 0.25`), calls `player.play()` immediately without an unnecessary pipeline seek.
  - **Scrubbing & Drift Compensation**: Re-syncs on scrubs or drift (>0.8s) with cooldown guards to avoid seek storms.
  - **Replay Volume & Mute**: Allows live volume adjustment and toggling mute with smooth needle tracking.

### 3.3 In-Game Floating Overlay (`src/overlay/`, `src/ui/overlay_window.rs`)
- **Hardware-Accelerated Dual Mode**:
  - **Recorder HUD Mode**: Pulsing REC pill, match timer, dual-channel audio visualizers using 24-step GradeX harmonic modulation.
  - **Replay HUD Mode**: Needle waveform canvas tracking playback progress, interactive volume slider, and playback status pill.
- **Anti-Bleed Focus Isolation**: Overlay is only visible when actively recording or syncing AND `League of Legends.exe` is the active foreground window. Alt-tabbing hides it immediately.
- **Dynamic Process Lifecycle**: When `hud_overlay_enabled` is `false` (and not previewing), the `"overlay"` GPUI window is closed (`window.remove_window()`) so zero GPU/CPU resources are used until re-enabled or previewed.
- **Native Dragging & Selective Click-Through**: Supports Windows `WS_EX_TRANSPARENT` for complete click-through into the game, while dynamically clearing `WS_EX_TRANSPARENT` over the lock toggle and (in Replay mode) the interactive volume slider, and blocking right-click context menus.

### 3.4 System Tray (`src/tray/`, `src/main.rs`)
- Left-click toggles app window visibility.
- Minimizing cloaks the window, plays a native `MessageBeep(0x00000040)` chime, and sends a Windows toast/balloon notification.
- Dynamic hover tooltip reflects live recording or syncing state and game clock.

### 3.5 Remote Scrim Cloud Sync (`src/cloud_sync/`, `docs/cloud_sync.md`)
- Seamless client for [league-voice-recorder-backend](https://github.com/betterix/league-voice-recorder-backend).
- Encrypts API keys using Windows DPAPI (`CryptProtectData`).
- Role-based UI adaptation (hiding `.mp3` upload controls for `pull` keys and attaching `match_data` on `.mp3` uploads).

---

## 4. Engineering Invariants & Coding Guidelines

1. **Vanguard Safety**: NEVER read or inject into League of Legends process memory. NEVER use virtual audio drivers. Only query official localhost endpoints (`:2999`) and Windows WASAPI.
2. **Audio Timing Integrity**: NEVER alter the sample-accurate match alignment formulas in `src/audio/timeline.rs` or `src/record/engine.rs`.
3. **Zero-RAM Streaming**: Audio capture must always stream directly to disk chunks (`.raw_audio/` or `%LOCALAPPDATA%/Temp/`); never accumulate uncompressed audio buffers in system RAM.
4. **Git Safety**: Never push or commit without explicit user authorization. Never include secrets in `config.json`.

---

## 5. Live Performance Profiling (`hotpath` & `hotpath-mcp`)

The codebase includes optional **`hotpath 0.34+`** instrumentation gated behind Cargo features (`hotpath`, `hotpath-mcp`, `hotpath-alloc`). Normal `cargo build --release` builds completely compile `hotpath` out (**0 bytes / 0% runtime overhead**).

### How to Profile Live with MCP
1. **Launch with `hotpath-mcp` enabled** (add `LVR_SIMULATE_GAME=1` when testing with `scripts/league_api_simulator.py` without League running):
   ```powershell
   # Dev profiling (fast compile)
   $env:LVR_SIMULATE_GAME = "1"
   cargo run --features "hotpath-mcp,hotpath-alloc"

   # Release profiling (production codegen + fat LTO)
   $env:LVR_SIMULATE_GAME = "1"
   cargo run --release --features "hotpath-mcp,hotpath-alloc"
   ```
2. **MCP Endpoint**: The running process exposes a local Streamable HTTP MCP server on `http://127.0.0.1:6771/mcp` (registered in `~/.gemini/config/mcp_config.json` under `hotpath`).
3. **Querying Metrics**: AI agents can call `hotpath` MCP tools (`profiler_status`, `functions_timing`, `functions_alloc`, `threads`, `tokio_runtime`) live while the app runs to inspect p50/p95/avg latency, thread CPU/count, RSS, and allocations.
4. **Instrumented Hot Paths**: 17 functions across audio capture/encoding (`src/audio/capture.rs`, `src/audio/encoder.rs`), LCU/Live API (`src/lcu/live_api.rs`, `src/lcu/lockfile.rs`), replay sync (`src/replay/api.rs`, `src/replay/process.rs`, `src/replay/player.rs`), backend recordings (`src/app_backend.rs`), and 60 FPS GPU UI frames (`src/ui/main_window.rs`, `src/ui/overlay_window.rs`).
5. **Adding New Probes**: Annotate any function with `#[cfg_attr(feature = "hotpath", hotpath::measure)]` so default builds remain zero-overhead.
