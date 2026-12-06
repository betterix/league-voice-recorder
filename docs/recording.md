# Automated Scrim Voice Recording (`src/record/` & `src/audio/`)

The Recording Engine is designed for competitive League of Legends teams to capture studio-grade communications with zero setup friction, zero manual button pressing, and frame-accurate match clock synchronization.

---

## 1. Zero-Latency Match Detection & Lifecycle

```mermaid
sequenceDiagram
    participant League as League of Legends Client
    participant Auto as Auto-Detect Monitor
    participant LiveAPI as Riot LiveClientData (:2999)
    participant WASAPI as AudioCaptureManager (WASAPI)
    participant Disk as Background Disk Writer
    participant LCU as LCU Lockfile & Session API
    participant Enc as AudioFinalizer (rusty_mp3)

    Auto->>League: Poll LCU Gameflow Phase
    League-->>Auto: "ChampSelect" or "InProgress"
    Auto->>LiveAPI: Poll :2999/liveclientdata/allgamedata (Keep-Alive)
    LiveAPI-->>Auto: HTTP 200 OK (game_time = 0.023)
    Auto->>WASAPI: start_capture(mic_device, discord_loopback)
    WASAPI->>Disk: Stream raw PCM chunks (fixed channel)
    Auto->>LCU: Fetch official Game ID & Game Patch
    LCU-->>Auto: Game ID: 8052864504, Patch: 16.23
    Note over Auto,LiveAPI: Match ends (Connection Dropped)
    Auto->>WASAPI: stop_and_take_files()
    WASAPI-->>Enc: Hand over raw disk stream paths
    Enc->>Enc: Align offset (first_game_time) & Mix Channels
    Enc->>Enc: Encode to 8052864504.mp3 & Tag ID3 Metadata
    Enc-->>Disk: Delete temporary raw files
```

---

## 2. Audio Capture Architecture (`src/audio/capture.rs`)

### 2.1 Native Windows WASAPI Loopback
- Captures team Discord audio directly using Windows Audio Session API (WASAPI) process loopback.
- Automatically isolates voice communications without desktop background noise, game sounds, or music bleed.
- Dynamically resamples incoming hardware sample rates (44.1 kHz, 48 kHz, 96 kHz, 192 kHz) to studio standard **48,000 Hz, 16-bit Stereo PCM**.

### 2.2 Player Microphone Capture
- Captures player speech with selectable microphone hardware device or Windows default input.
- Ballistic peak VU meters report real-time levels (0.0 to 1.0) with snappy instantaneous attack and silky exponential decay.

### 2.3 Live VU Meter When Idle (Zero-Allocation Preview)
- When not actively in a match, `start_preview()` spins up a lightweight level monitor.
- Animates the UI microphone and loopback volume bars immediately upon opening the application without creating files or writing to disk.

---

## 3. Sample-Accurate Offset Alignment

A primary issue with traditional screen recorders is that pressing record manually produces an arbitrary start offset relative to League of Legends match time `00:00:00`.

The engine solves this with mathematical sample-accurate alignment:
1. Stores `first_game_time = game_time` at the exact millisecond audio capture engages.
2. When the match client closes:
   - **Late Start (`first_game_time > 0.0`)**: Pre-pads the stream with exact zero-byte silence frames:
     $$\text{silence\_frames} = \lfloor \text{first\_game\_time} \times 48000 \rfloor$$
   - **Countdown Start (`first_game_time < 0.0`)**: Skips the pre-game countdown audio frames:
     $$\text{skip\_frames} = \lfloor |\text{first\_game\_time}| \times 48000 \rfloor$$
3. Result: In the exported MP3 file, audio timestamp `00:00:00` coincides **frame-by-frame** with League match time `00:00:00`.

---

## 4. Zero-Drift Pause Detection & WAV Slicing

In tournament and scrim environments, games frequently pause (`/pause`):
- Riot's Live Client Data API freezes `gameTime` during pauses.
- Because HTTP polling takes approximately **280ms** to confirm that the game clock has frozen, ~280ms of audio is recorded after the match paused.
- Without correction, repeated pauses cause cumulative clock drift.
- **In-Place Lag Truncation (`pause_and_truncate_lag`)**:
  - Slices out detection lag by seeking back and truncating the on-disk raw files:
    $$\text{truncate\_bytes} = \text{lag\_ms} \times \frac{48000 \text{ Hz} \times 2 \text{ channels} \times 2 \text{ bytes}}{1000 \text{ ms}}$$
  - When the game resumes, recording continues sequentially with zero timeline drift.

---

## 5. Discord Local IPC Mute & Deafen Tracking

- Connects to Discord's local Named Pipe (`\\.\pipe\discord-ipc-*`).
- **Pre-Authorization User Notice**: Before requesting the one-time `AUTHORIZE` prompt (which Discord displays as `"Discord StreamKit Overlay"` for `rpc` / `rpc.voice.read` local access), the IPC watcher pauses and displays an in-app **Connect Discord Mute Sync** modal explaining that League Voice Recorder is requesting read-only mute/deafen status. Discord's authorization popup only opens once the user clicks **Continue to Discord**.
- Subscribes to `VOICE_SETTINGS_UPDATE` events.
- When the user mutes or deafens in Discord:
  - Suppresses the microphone stream by feeding synchronized zero bytes (`0i16`).
  - Team communications from Discord loopback are **never muted**, ensuring teammates' callouts remain recorded.
  - Keeps the match clock sample-accurate without requiring manual push-to-mute toggling.

---

## 6. Scrim Metadata, ID3v2 Tags & Patch Mismatch Detection

### 6.1 Studio-Grade ID3v2 Tagging (`src/scrim_meta/id3.rs`)
- When encoding `<GameID>.mp3`, official match context is embedded directly into ID3v2 frames:
  - **Game ID**: Encoded in ID3 title (`TIT2`) and custom user-defined text frame (`TXXX:GameId`).
  - **Game Patch**: Encoded in comment (`COMM`) and custom frame (`TXXX:GamePatch`) fetched directly from LCU.
  - **Team Tag & Notes**: Custom metadata frames preserved across transfers and cloud uploads.

### 6.2 Out-of-Patch Visual Alert
- Scrim reviews often suffer when a `.rofl` replay cannot be played in League because the game has since updated to a newer patch.
- The desktop recording explorer continuously compares the embedded `GamePatch` of each recording against the active League client patch.
- If a recording's patch does not match the active game patch, it is highlighted with a prominent reddish border, alert badge, and patch warning indicator so players and coaches instantly know it belongs to a previous patch.

---

## 7. Zero-Copy GPU POV Screen Recording (`src/record/screen.rs`)

### 7.1 Selectable Recording Modes & Mutual Exclusion
- Users can choose between **🎙️ Voice Only**, **🎥 Screen Only**, and **🎬 Both** directly on the Record card (`config.recording_mode`).
- Starting **Record** automatically stops **Replay Auto-Sync** if active (and vice versa) so recording and replay never conflict.
- **Voice Only** / **Both** writes `recordings/{game_id}.mp3` for League Replay Auto-Sync, while **Screen Only** / **Both** writes `recordings/pov_record/{game_id}_{champion}.mp4` using the active champion detected from LiveClientData (`:2999/liveclientdata/allgamedata`). Both pipelines remain completely independent.

### 7.2 Zero-Copy D3D11 + Media Foundation `IMFSinkWriter`
- Captures the `League of Legends (TM) Client` window (with primary monitor fallback) via **Windows.Graphics.Capture** (`windows-capture`).
- Passes GPU `ID3D11Texture2D` frames directly to Windows Media Foundation `IMFSinkWriter` via `IMFDXGIDeviceManager` (`MF_SINK_WRITER_D3D_MANAGER`) and `MFCreateDXGISurfaceBuffer` with `IMF2DBuffer::GetContiguousLength()` / `SetCurrentLength()`—avoiding CPU readback and keeping CPU usage low (~1–2%).
- Encodes **1080p Quality-Based VBR H.264** (`eAVEncCommonRateControlMode_Quality`) configurable in Settings (**4 Mbps ★ Recommended**, **6 Mbps**, **8 Mbps**; **30 FPS ★ Recommended** or **60 FPS**).

### 7.3 QPC-Locked Discord-Only Audio & Pause Continuity
- Starts Discord-only WASAPI process loopback + the user's configured microphone (respecting Discord mute status) before arming video frame 0.
- Aligns WASAPI `BufferInfo.timestamp` (100ns QPC) directly with WGC `frame.timestamp()` (`t0_qpc`), trimming or zero-padding the exact initial offset.
- Tracks `paused_qpc_total` across `/pause` and unpause transitions so video and AAC audio stay continuous with zero freeze or drift.

---

## 8. End-of-Game `match_data` Capture
- When a live match concludes, the watcher queries the LCU End-of-Game endpoint (`GET /lol-end-of-game/v1/eog-stats-block`) with a short retry loop and saves the raw JSON locally to `recordings/match_data/{game_id}.json` (capped at `< 10 MB`).
- If unavailable, it logs a warning without blocking `.mp3` or `.mp4` saving. Deleting a local recording also removes its matching `match_data/{game_id}.json`.
