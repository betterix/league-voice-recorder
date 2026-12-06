use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use serde::{Deserialize, Serialize};
use tracing::info;

use league_voice_recorder::audio::AudioCaptureManager;
use league_voice_recorder::cloud_sync::{CloudHealthStatus, CloudRecordingDto, CloudSyncClient};
use league_voice_recorder::config::AppConfig;
use league_voice_recorder::discord_ipc::DiscordVoiceState;
use league_voice_recorder::lcu::LcuCredentials;
use league_voice_recorder::record::LeagueRecorder;
use league_voice_recorder::replay::{ReplayConfigManager, ReplaySynchronizer, RodioPlayer};
use league_voice_recorder::scrim_meta::ScrimMetadata;
use league_voice_recorder::updater::{self, UpdateInfo};

pub static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
pub static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
pub static DORMANT_PREWARM: AtomicBool = AtomicBool::new(false);
pub static TRAY_MINIMIZED_FLAG: AtomicBool = AtomicBool::new(false);
pub static TRAY_TOAST_PENDING: AtomicBool = AtomicBool::new(false);

pub fn get_timestamp() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

pub fn blocking<F, R>(f: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    tokio::task::spawn_blocking(f)
}

pub struct AppLogLayer {
    pub queue: Arc<Mutex<Vec<String>>>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for AppLogLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: tracing_subscriber::layer::Context<'_, S>) {
        let target = event.metadata().target();
        if !target.starts_with("league_voice_recorder") && !target.starts_with("main") {
            return;
        }

        struct MessageVisitor(String);
        impl tracing::field::Visit for MessageVisitor {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    let s = format!("{:?}", value);
                    self.0 = s.trim_matches('"').to_string();
                }
            }
        }
        let mut visitor = MessageVisitor(String::new());
        event.record(&mut visitor);
        if !visitor.0.is_empty() {
            let entry = format!("[{}] {}", get_timestamp(), visitor.0);
            if let Ok(mut q) = self.queue.lock() {
                if q.len() >= 500 {
                    q.drain(..100);
                }
                q.push(entry);
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub downloaded: u64,
    pub total: u64,
    pub percentage: u32,
    pub status: String,
}

pub struct AppState {
    pub rec_stop: Arc<AtomicBool>,
    pub rep_stop: Arc<AtomicBool>,
    pub rec_active: Arc<AtomicBool>,
    pub rep_active: Arc<AtomicBool>,
    pub rec_status: Arc<Mutex<(String, String)>>,
    pub rep_status: Arc<Mutex<(String, String)>>,
    pub match_time: Arc<Mutex<Option<String>>>,
    pub log_queue: Arc<Mutex<Vec<String>>>,
    pub current_player: Arc<Mutex<Option<RodioPlayer>>>,
    pub replay_volume: Arc<Mutex<f32>>,
    pub replay_time: Arc<Mutex<(f64, f64, f64)>>,
    pub audio_levels: Arc<Mutex<(f32, f32)>>,
    pub discord_voice: Arc<DiscordVoiceState>,
    pub preview_capture: Arc<Mutex<AudioCaptureManager>>,
    pub hud_preview_mode: Arc<Mutex<Option<String>>>,
    pub hud_locked: Arc<AtomicBool>,
    pub hud_overlay_enabled: Arc<AtomicBool>,
    pub base_game_time: Arc<Mutex<Option<String>>>,
    pub active_game_patch: Arc<Mutex<Option<String>>>,
    pub active_champion: Arc<Mutex<Option<String>>>,
    pub update_progress: Arc<Mutex<Option<DownloadProgress>>>,
    pub shutdown_signal: Arc<AtomicBool>,
    pub tokio_handle: tokio::runtime::Handle,
}

impl Default for AppState {
    fn default() -> Self {
        let initial_logs = vec![
            format!("[{}] 🎙️ WASAPI Audio Engine ready: High-resolution hardware loopback active.", get_timestamp()),
            format!("[{}] 🎬 Replay Synchronizer ready: Watching for League replay API (:2999).", get_timestamp()),
        ];

        let discord_voice = Arc::new(DiscordVoiceState::new());
        let shutdown_signal = Arc::new(AtomicBool::new(false));
        discord_voice.clone().spawn_watcher(shutdown_signal.clone());

        let initial_cfg = AppConfig::load().unwrap_or_default();
        let preview_capture = Arc::new(Mutex::new(AudioCaptureManager::new()));
        let audio_levels = Arc::new(Mutex::new((0.0f32, 0.0f32)));
        let rec_active = Arc::new(AtomicBool::new(false));

        let prev_cap_clone = preview_capture.clone();
        let levels_clone = audio_levels.clone();
        let rec_active_clone = rec_active.clone();
        let stop_preview_loop = shutdown_signal.clone();

        tokio::spawn(async move {
            while !stop_preview_loop.load(Ordering::Relaxed) {
                if !DORMANT_PREWARM.load(Ordering::Relaxed) && !rec_active_clone.load(Ordering::Relaxed) {
                    let peaks = if let Ok(cap) = prev_cap_clone.lock() {
                        cap.get_peaks()
                    } else {
                        (0.0, 0.0)
                    };
                    if let Ok(mut lk) = levels_clone.lock() {
                        *lk = peaks;
                    }
                }
                tokio::time::sleep(tokio::time::Duration::from_millis(16)).await;
            }
        });

        Self {
            rec_stop: Arc::new(AtomicBool::new(false)),
            rep_stop: Arc::new(AtomicBool::new(false)),
            rec_active,
            rep_active: Arc::new(AtomicBool::new(false)),
            rec_status: Arc::new(Mutex::new(("IDLE".to_string(), "".to_string()))),
            rep_status: Arc::new(Mutex::new(("IDLE".to_string(), "".to_string()))),
            match_time: Arc::new(Mutex::new(None)),
            log_queue: Arc::new(Mutex::new(initial_logs)),
            current_player: Arc::new(Mutex::new(None)),
            replay_volume: Arc::new(Mutex::new((initial_cfg.replay_volume as f32 / 100.0).clamp(0.0, 2.0))),
            replay_time: Arc::new(Mutex::new((0.0, 1800.0, 1.0))),
            audio_levels,
            discord_voice,
            preview_capture,
            hud_preview_mode: Arc::new(Mutex::new(None)),
            hud_locked: Arc::new(AtomicBool::new(initial_cfg.hud_locked)),
            hud_overlay_enabled: Arc::new(AtomicBool::new(initial_cfg.hud_overlay_enabled)),
            base_game_time: Arc::new(Mutex::new(None)),
            active_game_patch: Arc::new(Mutex::new(None)),
            active_champion: Arc::new(Mutex::new(None)),
            update_progress: Arc::new(Mutex::new(None)),
            shutdown_signal,
            tokio_handle: tokio::runtime::Handle::current(),
        }
    }
}

impl AppState {
    pub fn log(&self, msg: &str) {
        info!("{}", msg);
    }

    pub fn drain_logs(&self) -> Vec<String> {
        if let Ok(mut q) = self.log_queue.lock() {
            let out = q.clone();
            q.clear();
            out
        } else {
            Vec::new()
        }
    }

    pub fn start_recording(&self) {
        if self.rec_active.load(Ordering::SeqCst) {
            return;
        }
        if self.rep_active.load(Ordering::SeqCst) {
            self.stop_replay();
        }
        self.rec_stop.store(false, Ordering::SeqCst);
        self.rec_active.store(true, Ordering::SeqCst);

        if let Ok(mut prev) = self.preview_capture.lock() {
            prev.stop_preview();
        }

        if let Ok(mut st) = self.rec_status.lock() {
            *st = ("WATCHING".to_string(), "Waiting for match...".to_string());
        }
        if let Ok(mut mt) = self.match_time.lock() {
            *mt = None;
        }
        if let Ok(mut bt) = self.base_game_time.lock() {
            *bt = None;
        }
        if let Ok(mut ch) = self.active_champion.lock() {
            *ch = None;
        }
        self.log("🔴 Recording Watcher started. Polling League client LiveData (:2999)...");

        let stop_sig = self.rec_stop.clone();
        let active_sig = self.rec_active.clone();
        let levels_sig = self.audio_levels.clone();
        let rec_status_sig = self.rec_status.clone();
        let clock_sig = self.match_time.clone();
        let muted_sig = self.discord_voice.is_muted.clone();
        let prev_cap_sig = self.preview_capture.clone();
        let base_time_sig = self.base_game_time.clone();
        let patch_sig = self.active_game_patch.clone();
        let champ_sig = self.active_champion.clone();

        if let Ok(cfg) = AppConfig::load() {
            self.tokio_handle.spawn(async move {
                let recorder = LeagueRecorder::new(cfg);
                recorder.run_watcher_loop(
                    stop_sig,
                    Some(levels_sig),
                    Some(rec_status_sig.clone()),
                    Some(clock_sig.clone()),
                    Some(muted_sig),
                    Some(base_time_sig),
                    Some(patch_sig),
                    Some(champ_sig.clone()),
                ).await;
                active_sig.store(false, Ordering::SeqCst);
                if let Ok(mut ch) = champ_sig.lock() {
                    *ch = None;
                }
                if let Ok(mut st) = rec_status_sig.lock() {
                    *st = ("IDLE".to_string(), "".to_string());
                }
                if let Ok(mut mt) = clock_sig.lock() {
                    *mt = None;
                }
                let mic_name = AppConfig::load().ok().map(|c| c.mic_device_name).unwrap_or_default();
                let target = if mic_name.is_empty() || mic_name == "default" { None } else { Some(mic_name) };
                if let Ok(mut prev) = prev_cap_sig.lock() {
                    let _ = prev.start_preview(target.as_deref());
                }
                info!("⏹ Recording Watcher stopped.");
            });
        }
    }

    pub fn stop_recording(&self) {
        self.rec_stop.store(true, Ordering::SeqCst);
        self.rec_active.store(false, Ordering::SeqCst);
        if let Ok(mut st) = self.rec_status.lock() {
            *st = ("IDLE".to_string(), "".to_string());
        }
        if let Ok(mut mt) = self.match_time.lock() {
            *mt = None;
        }
        if let Ok(mut bt) = self.base_game_time.lock() {
            *bt = None;
        }
        if let Ok(mut ch) = self.active_champion.lock() {
            *ch = None;
        }
        let mic_name = AppConfig::load().ok().map(|c| c.mic_device_name).unwrap_or_default();
        let target = if mic_name.is_empty() || mic_name == "default" { None } else { Some(mic_name) };
        if let Ok(mut prev) = self.preview_capture.lock() {
            let _ = prev.start_preview(target.as_deref());
        }
        self.log("⏹ Stopping Recording Watcher...");
    }

    pub fn start_replay(&self) {
        if self.rep_active.load(Ordering::SeqCst) {
            return;
        }
        if self.rec_active.load(Ordering::SeqCst) {
            self.stop_recording();
        }
        self.rep_stop.store(false, Ordering::SeqCst);
        self.rep_active.store(true, Ordering::SeqCst);
        if let Ok(mut st) = self.rep_status.lock() {
            *st = ("WATCHING".to_string(), "Waiting for replay...".to_string());
        }
        if let Ok(mut mt) = self.match_time.lock() {
            *mt = None;
        }
        if let Ok(mut bt) = self.base_game_time.lock() {
            *bt = None;
        }
        self.log("▶ Replay Auto-Sync started. Monitoring running .rofl processes...");

        let stop_sig = self.rep_stop.clone();
        let active_sig = self.rep_active.clone();
        let rep_status_sig = self.rep_status.clone();
        let clock_sig = self.match_time.clone();
        let player_sink = self.current_player.clone();
        let vol_sink = self.replay_volume.clone();
        let time_sink = self.replay_time.clone();

        if let Ok(cfg) = AppConfig::load() {
            self.tokio_handle.spawn(async move {
                let synchronizer = ReplaySynchronizer::new(cfg);
                synchronizer.run_sync_watcher(
                    stop_sig,
                    Some(rep_status_sig.clone()),
                    Some(clock_sig.clone()),
                    Some(player_sink),
                    Some(vol_sink),
                    Some(time_sink.clone()),
                ).await;
                active_sig.store(false, Ordering::SeqCst);
                if let Ok(mut st) = rep_status_sig.lock() {
                    *st = ("IDLE".to_string(), "".to_string());
                }
                if let Ok(mut mt) = clock_sig.lock() {
                    *mt = None;
                }
                if let Ok(mut t) = time_sink.lock() {
                    *t = (0.0, 1800.0, 1.0);
                }
                info!("⏹ Replay Auto-Sync stopped.");
            });
        }
    }

    pub fn stop_replay(&self) {
        self.rep_stop.store(true, Ordering::SeqCst);
        self.rep_active.store(false, Ordering::SeqCst);
        if let Ok(mut st) = self.rep_status.lock() {
            *st = ("IDLE".to_string(), "".to_string());
        }
        if let Ok(mut mt) = self.match_time.lock() {
            *mt = None;
        }
        if let Ok(mut bt) = self.base_game_time.lock() {
            *bt = None;
        }
        if let Ok(mut t) = self.replay_time.lock() {
            *t = (0.0, 1800.0, 1.0);
        }
        self.log("⏹ Stopping Replay Auto-Sync...");
    }

    pub fn start_background_preview(&self) {
        let mic_name = AppConfig::load()
            .map(|c| c.mic_device_name)
            .unwrap_or_default();
        let prev_cap = self.preview_capture.clone();
        std::thread::spawn(move || {
            let target = if mic_name.is_empty() || mic_name == "default" {
                None
            } else {
                Some(mic_name)
            };
            if let Ok(mut cap) = prev_cap.lock() {
                let _ = cap.start_preview(target.as_deref());
            }
        });
    }

    pub fn set_replay_volume_live(&self, volume: u32) {
        let vol_norm = (volume as f32 / 100.0).clamp(0.0, 2.0);
        if let Ok(mut v) = self.replay_volume.lock() {
            *v = vol_norm;
        }
        if let Ok(mut lk) = self.current_player.lock() {
            if let Some(ref mut p) = *lk {
                p.set_volume(vol_norm);
            }
        }
    }

    pub fn toggle_replay_mute(&self, prev_unmuted_vol: &mut u32) {
        let cur = self
            .replay_volume
            .lock()
            .map(|v| (*v * 100.0).round() as u32)
            .unwrap_or(80);
        if cur > 0 {
            *prev_unmuted_vol = cur;
            self.set_replay_volume(0);
            self.log(&league_voice_recorder::i18n::t("logs.replay_muted"));
        } else {
            let target = (*prev_unmuted_vol).max(10);
            self.set_replay_volume(target);
            self.log(&league_voice_recorder::i18n::t("logs.replay_unmuted"));
        }
    }

    pub fn set_replay_volume(&self, volume: u32) {
        self.set_replay_volume_live(volume);
        if let Ok(mut cfg) = AppConfig::load() {
            if cfg.replay_volume != volume {
                cfg.replay_volume = volume;
                let _ = cfg.save();
            }
        }
    }

    pub fn tray_tooltip_text(&self) -> String {
        let is_rec = self.rec_active.load(Ordering::SeqCst);
        let is_rep = self.rep_active.load(Ordering::SeqCst);
        let rec_stat = self.rec_status.lock().map(|s| s.0.clone()).unwrap_or_default();
        let rep_stat = self.rep_status.lock().map(|s| s.0.clone()).unwrap_or_default();
        let clock = self.match_time.lock().ok().and_then(|c| c.clone()).unwrap_or_default();

        if is_rec {
            if rec_stat == "RECORDING" && !clock.is_empty() {
                format!("{} ({})", league_voice_recorder::i18n::t("tray.tooltip_recording"), clock)
            } else if rec_stat == "PAUSED" {
                "League Voice Recorder — ⏸ Scrim Paused".to_string()
            } else {
                league_voice_recorder::i18n::t("tray.tooltip_watching_rec")
            }
        } else if is_rep {
            if rep_stat == "SYNCING" && !clock.is_empty() {
                format!("{} ({})", league_voice_recorder::i18n::t("tray.tooltip_syncing"), clock)
            } else if rep_stat == "PAUSED" {
                "League Voice Recorder — ⏸ Replay Paused".to_string()
            } else {
                league_voice_recorder::i18n::t("tray.tooltip_watching_replay")
            }
        } else {
            league_voice_recorder::i18n::t("tray.tooltip_idle")
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RecordingItem {
    pub filename: String,
    pub size_str: String,
    pub date_str: String,
    pub game_id: String,
    pub team_tag: String,
    pub notes: String,
    pub game_patch: String,
    pub recorded_at: String,
    pub is_local: bool,
    pub is_remote: bool,
    pub cloud_status: String, // "local", "synced", "remote"
    pub is_outdated: bool,
    pub meta_line: String,
}

#[derive(Clone, Debug, Default)]
pub struct PovRecordingItem {
    pub filename: String,
    pub file_path: std::path::PathBuf,
    pub game_id: String,
    pub champion: String,
    pub size_str: String,
    pub date_str: String,
    pub has_remote_mp3: bool,
    pub pov_uploaded: bool,
}

static RECORDINGS_META_CACHE: OnceLock<Mutex<HashMap<String, (u64, u64, ScrimMetadata)>>> = OnceLock::new();

fn recordings_meta_cache() -> &'static Mutex<HashMap<String, (u64, u64, ScrimMetadata)>> {
    RECORDINGS_META_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_patch_outdated(rec_patch: &str, current_patch: &str) -> bool {
    if rec_patch.is_empty() || current_patch.is_empty() || current_patch == "—" {
        return false;
    }
    let norm = |s: &str| -> String {
        let parts: Vec<&str> = s.trim().split('.').collect();
        if parts.len() >= 2 {
            format!("{}.{}", parts[0], parts[1])
        } else {
            s.trim().to_string()
        }
    };
    norm(rec_patch) != norm(current_patch)
}

pub fn merge_recordings(
    local_items: Vec<RecordingItem>,
    remote_items: &[CloudRecordingDto],
    active_patch: &str,
) -> Vec<RecordingItem> {
    let mut remote_by_id: HashMap<String, &CloudRecordingDto> = HashMap::new();
    for r in remote_items {
        remote_by_id.insert(r.game_id.trim().to_string(), r);
    }

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    for mut item in local_items {
        let gid = item.game_id.trim().to_string();
        let is_remote = remote_by_id.contains_key(&gid);
        seen_ids.insert(gid.clone());

        if let Some(r) = remote_by_id.get(&gid) {
            if item.team_tag.is_empty() {
                if let Some(t) = r.team_tag.as_deref() {
                    item.team_tag = t.trim().to_string();
                }
            }
            if item.notes.is_empty() {
                if let Some(n) = r.notes.as_deref() {
                    item.notes = n.trim().to_string();
                }
            }
            if item.game_patch.is_empty() {
                if let Some(p) = r.patch.as_deref().or(r.game_patch.as_deref()) {
                    item.game_patch = p.trim().to_string();
                }
            }
        }

        item.is_local = true;
        item.is_remote = is_remote;
        item.cloud_status = if is_remote { "synced".to_string() } else { "local".to_string() };
        item.is_outdated = is_patch_outdated(&item.game_patch, active_patch);

        let mut parts = vec![item.size_str.clone(), item.date_str.clone()];
        if !item.notes.is_empty() {
            parts.push(item.notes.clone());
        }
        item.meta_line = parts.join(" • ");
        out.push(item);
    }

    for r in remote_items {
        let gid = r.game_id.trim().to_string();
        if gid.is_empty() || seen_ids.contains(&gid) {
            continue;
        }
        let filename = r.filename.clone().unwrap_or_else(|| format!("{}.mp3", gid));
        let size_str = r
            .file_size
            .map(|sz| format!("{:.1} MB", sz as f64 / 1_048_576.0))
            .unwrap_or_else(|| "Cloud MP3".to_string());
        let date_str = r
            .match_date
            .clone()
            .or_else(|| r.recorded_at.clone())
            .or_else(|| r.created_at.clone())
            .unwrap_or_else(|| "Remote".to_string());
        let team_tag = r.team_tag.as_deref().unwrap_or("").trim().to_string();
        let notes = r.notes.as_deref().unwrap_or("").trim().to_string();
        let game_patch = r.patch.as_deref().or(r.game_patch.as_deref()).unwrap_or("").trim().to_string();
        let is_outdated = is_patch_outdated(&game_patch, active_patch);

        let mut parts = vec![size_str.clone(), date_str.clone()];
        if !notes.is_empty() {
            parts.push(notes.clone());
        }

        out.push(RecordingItem {
            filename,
            size_str,
            date_str: date_str.clone(),
            game_id: gid,
            team_tag,
            notes,
            game_patch,
            recorded_at: date_str,
            is_local: false,
            is_remote: true,
            cloud_status: "remote".to_string(),
            is_outdated,
            meta_line: parts.join(" • "),
        });
    }

    out
}

pub fn get_local_recordings_sync() -> Vec<RecordingItem> {
    let mut items = Vec::new();
    if let Ok(cfg) = AppConfig::load() {
        if let Ok(entries) = std::fs::read_dir(&cfg.record_folder) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()).map(|ext| ext.eq_ignore_ascii_case("mp3")).unwrap_or(false) {
                    let filename = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                    let metadata = entry.metadata().ok();
                    let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
                    let mtime_secs = metadata
                        .as_ref()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let size_str = format!("{:.1} MB", size as f64 / 1_048_576.0);

                    let mtime_str = metadata
                        .and_then(|m| m.modified().ok())
                        .map(|t| {
                            let dur = std::time::SystemTime::now().duration_since(t).unwrap_or_default();
                            let mins = dur.as_secs() / 60;
                            if mins < 60 {
                                format!("{}m ago", mins.max(1))
                            } else if mins < 1440 {
                                format!("{}h ago", mins / 60)
                            } else {
                                format!("{}d ago", mins / 1440)
                            }
                        })
                        .unwrap_or_else(|| "Saved".to_string());

                    let cached_meta = recordings_meta_cache().lock().ok().and_then(|cache| {
                        cache.get(&filename).and_then(|(c_size, c_mtime, c_meta)| {
                            if *c_size == size && *c_mtime == mtime_secs {
                                Some(c_meta.clone())
                            } else {
                                None
                            }
                        })
                    });

                    let mut meta = if let Some(m) = cached_meta {
                        m
                    } else {
                        let parsed = ScrimMetadata::read_from_mp3(&path).unwrap_or_else(|_| {
                            let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
                            ScrimMetadata {
                                game_id: stem,
                                team_tag: String::new(),
                                notes: String::new(),
                                game_patch: String::new(),
                                recorded_at: String::new(),
                            }
                        });
                        if let Ok(mut cache) = recordings_meta_cache().lock() {
                            cache.insert(filename.clone(), (size, mtime_secs, parsed.clone()));
                        }
                        parsed
                    };

                    let lower_notes = meta.notes.to_lowercase();
                    if lower_notes.contains("match length") || lower_notes.starts_with("match ended at") {
                        meta.notes.clear();
                        let _ = meta.write_to_mp3(&path);
                        if let Ok(mut cache) = recordings_meta_cache().lock() {
                            cache.insert(filename.clone(), (size, mtime_secs, meta.clone()));
                        }
                    }

                    let date_display = if !meta.recorded_at.is_empty() {
                        meta.recorded_at.clone()
                    } else {
                        mtime_str
                    };

                    let mut parts = vec![size_str.clone(), date_display.clone()];
                    if !meta.notes.is_empty() {
                        parts.push(meta.notes.clone());
                    }

                    items.push(RecordingItem {
                        filename,
                        size_str,
                        date_str: date_display,
                        game_id: meta.game_id,
                        team_tag: meta.team_tag,
                        notes: meta.notes,
                        game_patch: meta.game_patch,
                        recorded_at: meta.recorded_at,
                        is_local: true,
                        is_remote: false,
                        cloud_status: "local".to_string(),
                        is_outdated: false,
                        meta_line: parts.join(" • "),
                    });
                }
            }
        }
    }
    items.reverse();
    items
}

pub async fn save_recording_metadata_async(
    filename: String,
    metadata: ScrimMetadata,
    sync_to_cloud: bool,
    state: Arc<AppState>,
) -> Result<(), String> {
    let cfg = AppConfig::load().map_err(|e| e.to_string())?;
    let path = cfg.record_folder.join(&filename);
    if !path.exists() {
        return Err("Recording file not found on disk".to_string());
    }

    metadata.write_to_mp3(&path).map_err(|e| format!("Failed to write ID3 metadata: {}", e))?;
    if let Ok(mut cache) = recordings_meta_cache().lock() {
        cache.remove(&filename);
    }
    state.log(&format!("📝 Updated scrim details for {}", filename));

    if sync_to_cloud {
        let client = CloudSyncClient::new(&cfg.remote_server_url, &cfg.remote_api_key);
        if client.is_configured() {
            let game_id = if !metadata.game_id.trim().is_empty() {
                metadata.game_id.trim().to_string()
            } else {
                path.file_stem().unwrap_or_default().to_string_lossy().to_string()
            };

            let team_tag = if metadata.team_tag.trim().is_empty() { None } else { Some(metadata.team_tag.trim()) };
            let notes = if metadata.notes.trim().is_empty() { None } else { Some(metadata.notes.trim()) };
            let match_date = if metadata.recorded_at.trim().is_empty() { None } else { Some(metadata.recorded_at.trim()) };
            let patch = if metadata.game_patch.trim().is_empty() { None } else { Some(metadata.game_patch.trim()) };

            let match_data = load_local_match_data(&cfg.record_folder, &game_id);
            if let Ok(Some(_)) = client.get_recording(&game_id).await {
                match client.update_recording_metadata(&game_id, team_tag, notes, match_date).await {
                    Ok(_) => state.log(&format!("☁️ Synced updated metadata for {} to backend (PATCH).", game_id)),
                    Err(e) => state.log(&format!("⚠️ Local metadata saved, but cloud PATCH failed for {}: {}", game_id, e)),
                }
            } else {
                match client.upload_recording(&game_id, &path, team_tag, notes, patch, match_date, match_data.as_deref()).await {
                    Ok(_) => state.log(&format!("⬆ Uploaded {}.mp3 with metadata to remote server.", game_id)),
                    Err(e) => state.log(&format!("⚠️ Local metadata saved, but upload failed for {}: {}", game_id, e)),
                }
            }
        }
    }

    Ok(())
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct PlaybackStateDto {
    pub active: bool,
    pub paused: bool,
    pub finished: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
}

pub fn play_recording_sync(filename: &str, state: &AppState) -> Result<PlaybackStateDto, String> {
    let cfg = AppConfig::load().map_err(|e| e.to_string())?;
    let path = cfg.record_folder.join(filename);
    if !path.exists() {
        let msg = format!("Recording file not found on disk: {}", filename);
        state.log(&format!("⚠️ {}", msg));
        return Err(msg);
    }

    state.log(&format!("▶ Playing scrimmage audio: {}", filename));
    let vol = state.replay_volume.lock().map(|v| *v).unwrap_or(1.0);

    if let Ok(mut lk) = state.current_player.lock() {
        if let Some(ref p) = *lk {
            p.stop();
        }
        *lk = None;
    }

    let mut player = RodioPlayer::try_new().map_err(|e| {
        let msg = format!("Failed to initialize audio output device: {}", e);
        state.log(&format!("⚠️ {}", msg));
        msg
    })?;
    player.set_volume(vol);
    player.load_file(&path).map_err(|e| {
        let msg = format!("Failed to decode audio {}: {}", filename, e);
        state.log(&format!("⚠️ {}", msg));
        msg
    })?;

    let duration_secs = player.total_duration().map(|d| d.as_secs_f64()).unwrap_or(0.0);
    player.play();

    if let Ok(mut lk) = state.current_player.lock() {
        *lk = Some(player);
    }

    Ok(PlaybackStateDto {
        active: true,
        paused: false,
        finished: false,
        position_secs: 0.0,
        duration_secs,
    })
}

pub fn get_playback_state_sync(state: &AppState) -> PlaybackStateDto {
    if let Ok(lk) = state.current_player.lock() {
        if let Some(ref p) = *lk {
            let dur = p.total_duration().map(|d| d.as_secs_f64()).unwrap_or(0.0);
            let pos = p.get_pos().as_secs_f64().min(if dur > 0.0 { dur } else { f64::MAX });
            return PlaybackStateDto {
                active: true,
                paused: p.is_paused(),
                finished: p.is_empty(),
                position_secs: pos,
                duration_secs: dur,
            };
        }
    }
    PlaybackStateDto::default()
}

pub fn toggle_playback_pause_sync(state: &AppState) -> Result<bool, String> {
    if let Ok(lk) = state.current_player.lock() {
        if let Some(ref p) = *lk {
            if p.is_paused() {
                p.play();
                return Ok(false);
            } else {
                p.pause();
                return Ok(true);
            }
        }
    }
    Err("No active recording playback".to_string())
}

pub fn seek_playback_sync(position_secs: f64, state: &AppState) -> Result<(), String> {
    if let Ok(mut lk) = state.current_player.lock() {
        if let Some(ref mut p) = *lk {
            p.seek(std::time::Duration::from_secs_f64(position_secs.max(0.0)))
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
    }
    Err("No active recording playback".to_string())
}

pub fn stop_playback_sync(state: &AppState) {
    if let Ok(mut lk) = state.current_player.lock() {
        if let Some(ref p) = *lk {
            p.stop();
        }
        *lk = None;
    }
}

pub fn load_local_match_data(record_folder: &std::path::Path, game_id: &str) -> Option<String> {
    let md_path = record_folder.join("match_data").join(format!("{}.json", game_id.trim()));
    let meta = std::fs::metadata(&md_path).ok()?;
    if meta.len() == 0 || meta.len() >= 10 * 1024 * 1024 {
        return None;
    }
    std::fs::read_to_string(&md_path).ok()
}

pub fn delete_recording_sync(filename: &str, state: &AppState) -> Result<(), String> {
    if let Ok(cfg) = AppConfig::load() {
        let path = cfg.record_folder.join(filename);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
            if let Ok(mut cache) = recordings_meta_cache().lock() {
                cache.remove(filename);
            }
            let gid = std::path::Path::new(filename)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if !gid.is_empty() {
                let md_path = cfg.record_folder.join("match_data").join(format!("{}.json", gid));
                if md_path.exists() {
                    let _ = std::fs::remove_file(&md_path);
                }
            }
            state.log(&format!("🗑 Deleted recording: {}", filename));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Default)]
pub struct SystemHealthDto {
    pub discord_running: bool,
    pub league_running: bool,
    pub replay_api_enabled: bool,
}

pub fn get_system_health_sync() -> SystemHealthDto {
    let mut discord_running = false;
    let mut league_running = false;

    if let Ok(mut sys) = sysinfo::System::new() {
        sys.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::All,
            true,
            sysinfo::ProcessRefreshKind::nothing(),
        );

        for (_pid, proc) in sys.processes() {
            let name = proc.name().to_string_lossy().to_lowercase();
            if name.contains("discord") {
                discord_running = true;
            }
            if name.contains("leagueclient") || name.contains("league of legends") {
                league_running = true;
            }
            if discord_running && league_running {
                break;
            }
        }
    }

    let replay_api_enabled = ReplayConfigManager::check_replay_api_status().0;

    SystemHealthDto {
        discord_running,
        league_running,
        replay_api_enabled,
    }
}

#[derive(Clone, Debug, Default)]
pub struct TelemetryDto {
    pub match_state: String,
    pub game_time: String,
    pub base_time: String,
    pub game_id: String,
    pub game_patch: String,
    pub active_champion: String,
    pub replay_file: String,
    pub replay_time: String,
    pub player_time: String,
    pub replay_drift: String,
    pub replay_speed: String,
    pub replay_audio: String,
    pub ram_usage: String,
    pub cpu_usage: String,
    pub app_version: String,
}

#[cfg(windows)]
fn get_process_private_working_set(pid: u32) -> Option<u64> {
    #[repr(C)]
    struct WorkingSetInfo {
        number_of_entries: usize,
        working_set_info: [usize; 1],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
        fn CloseHandle(hObject: isize) -> i32;
        fn K32QueryWorkingSet(hProcess: isize, pv: *mut std::ffi::c_void, cb: u32) -> i32;
    }

    const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
    const PROCESS_VM_READ: u32 = 0x0010;
    const ERROR_BAD_LENGTH: i32 = 24;

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
        if handle == 0 {
            return None;
        }

        let mut capacity: usize = 65536;
        let result = loop {
            let mut buf: Vec<usize> = vec![0; capacity + 1];
            let cb = (buf.len() * std::mem::size_of::<usize>()) as u32;
            let ok = K32QueryWorkingSet(handle, buf.as_mut_ptr() as *mut std::ffi::c_void, cb);
            if ok != 0 {
                let info = &*(buf.as_ptr() as *const WorkingSetInfo);
                let count = info.number_of_entries.min(buf.len() - 1);
                let entries = std::slice::from_raw_parts(info.working_set_info.as_ptr(), count);
                let private_pages = entries.iter().filter(|&&flags| (flags & 0x100) == 0).count() as u64;
                break Some(private_pages * 4096);
            }
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == ERROR_BAD_LENGTH && capacity < 4_194_304 {
                let needed = buf[0];
                capacity = (needed + 4096).max(capacity * 2);
                continue;
            }
            break None;
        };

        CloseHandle(handle);
        result
    }
}

#[cfg(not(windows))]
fn get_process_private_working_set(_pid: u32) -> Option<u64> {
    None
}

pub fn get_telemetry_sync(state: &AppState) -> TelemetryDto {
    let rec_active = state.rec_active.load(Ordering::SeqCst);
    let rep_active = state.rep_active.load(Ordering::SeqCst);
    let rec_stat = state.rec_status.lock().map(|g| g.clone()).unwrap_or_else(|_| ("IDLE".to_string(), "".to_string()));
    let rep_stat = state.rep_status.lock().map(|g| g.clone()).unwrap_or_else(|_| ("IDLE".to_string(), "".to_string()));
    let clk = state.match_time.lock().map(|g| g.clone()).unwrap_or(None);
    let base_time_val = state.base_game_time.lock().map(|g| g.clone()).unwrap_or(None).unwrap_or_else(|| "00:00".to_string());
    let patch_val = state.active_game_patch.lock().map(|g| g.clone()).unwrap_or(None).unwrap_or_else(|| "—".to_string());
    let champ_val = state.active_champion.lock().map(|g| g.clone()).unwrap_or(None).unwrap_or_else(|| "—".to_string());

    let (match_state, game_time, base_time, game_id, game_patch) = if rec_active {
        match rec_stat.0.as_str() {
            "RECORDING" => {
                let time_display = clk.clone().unwrap_or_else(|| "00:00".to_string());
                let gid = if !rec_stat.1.is_empty() && rec_stat.1.contains('#') {
                    rec_stat.1.split('#').nth(1).and_then(|s| s.split(' ').next()).unwrap_or("Detecting...").to_string()
                } else {
                    "Detecting...".to_string()
                };
                (
                    "RECORDING 🔴".to_string(),
                    format!("Live ({})", time_display),
                    base_time_val,
                    gid,
                    if patch_val != "—" { patch_val } else { "Detecting...".to_string() },
                )
            }
            "PAUSED" => {
                let time_display = clk.clone().unwrap_or_else(|| "00:00".to_string());
                let gid = if !rec_stat.1.is_empty() && rec_stat.1.contains('#') {
                    rec_stat.1.split('#').nth(1).and_then(|s| s.split(' ').next()).unwrap_or("Detecting...").to_string()
                } else {
                    "Detecting...".to_string()
                };
                (
                    "PAUSED ⏸".to_string(),
                    format!("Paused ({})", time_display),
                    base_time_val,
                    gid,
                    if patch_val != "—" { patch_val } else { "Detecting...".to_string() },
                )
            }
            _ => (
                "LISTENING ⏳".to_string(),
                "Waiting for match...".to_string(),
                "—".to_string(),
                "—".to_string(),
                if patch_val != "—" { patch_val } else { "—".to_string() },
            ),
        }
    } else {
        (
            "IDLE".to_string(),
            "Inactive".to_string(),
            "—".to_string(),
            "—".to_string(),
            if patch_val != "—" { patch_val } else { "—".to_string() },
        )
    };

    let (replay_file, replay_time, player_time, replay_drift, replay_speed, replay_audio) = if rep_active {
        match rep_stat.0.as_str() {
            "SYNCING" => {
                let time_display = clk.unwrap_or_else(|| "00:00".to_string());
                let file = if !rep_stat.1.is_empty() { rep_stat.1.clone() } else { "Active Replay".to_string() };
                (
                    file.clone(),
                    format!("{} ({})", time_display, time_display),
                    time_display,
                    "0.0 ms".to_string(),
                    "1.00x".to_string(),
                    if file.contains(".mp3") { file } else { "Synced".to_string() },
                )
            }
            "PAUSED" => {
                let time_display = clk.unwrap_or_else(|| "00:00".to_string());
                (
                    rep_stat.1.clone(),
                    format!("{} (PAUSED ⏸)", time_display),
                    time_display,
                    "0.0 ms".to_string(),
                    "0.00x".to_string(),
                    "Paused".to_string(),
                )
            }
            _ => (
                "Waiting for .rofl replay...".to_string(),
                "Waiting for Replay API (:2999)...".to_string(),
                "—".to_string(),
                "0.0 ms (Watching)".to_string(),
                "1.00x".to_string(),
                "—".to_string(),
            ),
        }
    } else {
        (
            "—".to_string(),
            "Inactive".to_string(),
            "—".to_string(),
            "—".to_string(),
            "—".to_string(),
            "—".to_string(),
        )
    };

    let mut ram_usage = "0.0 MB".to_string();
    let mut cpu_usage = "0.0%".to_string();

    static SYSTEM_MONITOR: Mutex<Option<(sysinfo::System, std::time::Instant)>> = Mutex::new(None);
    if let Ok(pid) = sysinfo::get_current_pid() {
        if let Ok(mut lk) = SYSTEM_MONITOR.lock() {
            let refresh_kind = sysinfo::ProcessRefreshKind::nothing()
                .with_memory()
                .with_cpu();
            if lk.is_none() {
                if let Ok(mut sys) = sysinfo::System::new() {
                    sys.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, true, refresh_kind);
                    *lk = Some((sys, std::time::Instant::now()));
                }
            } else if let Some((ref mut sys, ref mut last_time)) = *lk {
                if last_time.elapsed() >= std::time::Duration::from_millis(500) {
                    sys.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, true, refresh_kind);
                    *last_time = std::time::Instant::now();
                }
            }

            if let Some((ref sys, _)) = *lk {
                if let Some(proc) = sys.process(pid) {
                    let mem = get_process_private_working_set(pid.as_u32()).unwrap_or_else(|| proc.memory());
                    ram_usage = format!("{:.1} MB", mem as f64 / (1024.0 * 1024.0));
                    let num_cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f32;
                    let normalized_cpu = (proc.cpu_usage() / num_cpus).min(100.0);
                    cpu_usage = format!("{:.1}%", normalized_cpu);
                }
            }
        }
    }

    TelemetryDto {
        match_state,
        game_time,
        base_time,
        game_id,
        game_patch,
        active_champion: champ_val,
        replay_file,
        replay_time,
        player_time,
        replay_drift,
        replay_speed,
        replay_audio,
        ram_usage,
        cpu_usage,
        app_version: format!("v{}", updater::CURRENT_VERSION),
    }
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct HudDataDto {
    pub mode: String, // "RECORD" or "REPLAY"
    pub visible: bool,
    pub is_preview: bool,
    pub time_str: String,
    pub mic_level: f32,
    pub discord_level: f32,
    pub is_paused: bool,
    pub is_muted: bool,
    pub is_discord_muted: bool,
    pub current_time: f64,
    pub total_duration: f64,
    pub speed: f64,
    pub volume: u32,
    pub locked: bool,
    pub opacity: f32,
}

pub fn get_hud_data_sync(state: &AppState) -> HudDataDto {
    let is_rec = state.rec_active.load(Ordering::SeqCst);
    let is_rep = state.rep_active.load(Ordering::SeqCst);
    let rec_stat = state.rec_status.lock().map(|s| s.0.clone()).unwrap_or_default();
    let rep_stat = state.rep_status.lock().map(|s| s.0.clone()).unwrap_or_default();
    let clk = state.match_time.lock().ok().and_then(|c| c.clone()).unwrap_or_else(|| "00:00".to_string());
    let (mic, app) = state.audio_levels.lock().map(|l| *l).unwrap_or((0.0, 0.0));
    let (cur_t, tot_d, spd) = state.replay_time.lock().map(|t| *t).unwrap_or((0.0, 1800.0, 1.0));
    let vol_norm = state.replay_volume.lock().map(|v| *v).unwrap_or(1.0);
    let vol_int = (vol_norm * 100.0).round() as u32;
    let locked = state.hud_locked.load(Ordering::SeqCst);
    let opacity = AppConfig::load().map(|c| c.hud_opacity).unwrap_or(0.85);
    let preview = state.hud_preview_mode.lock().ok().and_then(|m| m.clone());

    let is_saving = rec_stat == "SAVING" || rec_stat == "SAVED";
    let is_match_live = is_rec && !is_saving && (rec_stat == "RECORDING" || rec_stat == "PAUSED");
    let is_replay_live = is_rep && !is_saving && (rep_stat == "SYNCING" || rep_stat == "PAUSED" || (rep_stat == "WATCHING" && LcuCredentials::is_game_process_running()));

    let (mode, visible, is_preview) = if let Some(pm) = preview {
        (pm, true, true)
    } else if is_replay_live {
        ("REPLAY".to_string(), is_league_foreground(), false)
    } else if is_match_live {
        ("RECORD".to_string(), is_league_foreground(), false)
    } else {
        ("RECORD".to_string(), false, false)
    };

    HudDataDto {
        mode,
        visible,
        is_preview,
        time_str: clk,
        mic_level: mic,
        discord_level: app,
        is_paused: rec_stat == "PAUSED" || rep_stat == "PAUSED",
        is_muted: vol_int == 0,
        is_discord_muted: state.discord_voice.is_muted(),
        current_time: cur_t,
        total_duration: tot_d,
        speed: spd,
        volume: vol_int,
        locked,
        opacity,
    }
}

pub async fn cloud_test_connection_async(url: String, key: String, state: Arc<AppState>) -> Result<CloudHealthStatus, String> {
    let client = CloudSyncClient::new(&url, &key);
    match client.check_health().await {
        Ok(status) => {
            state.log(&format!("✓ Remote scrim backend reachable: 200 OK (Role: {})", status.role));
            Ok(status)
        }
        Err(e) => {
            state.log(&format!("⚠️ Cloud sync connection failed: {}", e));
            Err(e)
        }
    }
}

pub async fn cloud_get_role_async() -> String {
    let Ok(cfg) = AppConfig::load() else {
        return "unknown".to_string();
    };
    if !cfg.remote_server_url.is_empty() && !cfg.remote_api_key.is_empty() {
        let client = CloudSyncClient::new(&cfg.remote_server_url, &cfg.remote_api_key);
        if let Ok(health) = client.check_health().await {
            return health.role;
        }
        return CloudSyncClient::determine_role(None, &cfg.remote_api_key);
    }
    "unknown".to_string()
}

fn remote_cache_path() -> std::path::PathBuf {
    AppConfig::config_path()
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("remote_cache.json")
}

pub fn load_remote_cache_sync() -> Vec<CloudRecordingDto> {
    let path = remote_cache_path();
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

pub fn save_remote_cache_sync(items: &[CloudRecordingDto]) {
    let path = remote_cache_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_vec(items) {
        let _ = std::fs::write(&path, json);
    }
}

pub async fn cloud_sync_recordings_async(state: Arc<AppState>) -> Result<Vec<CloudRecordingDto>, String> {
    let cfg = AppConfig::load().map_err(|e| e.to_string())?;
    if cfg.remote_server_url.is_empty() || cfg.remote_api_key.is_empty() {
        return Err("Server URL or API Key not configured in Settings.".to_string());
    }
    let client = CloudSyncClient::new(&cfg.remote_server_url, &cfg.remote_api_key);
    state.log("☁️ Syncing scrim recordings with remote server...");
    let mut items = client.list_recordings().await?;

    let can_patch = client
        .check_health()
        .await
        .map(|h| h.role == "admin" || h.role == "upload")
        .unwrap_or(false);

    for item in &mut items {
        let gid = item.game_id.trim().to_string();
        let local_path = cfg.record_folder.join(format!("{}.mp3", gid));
        if !local_path.exists() {
            continue;
        }

        if let Ok(Some(cloud)) = client.get_recording(&gid).await {
            let local_meta = ScrimMetadata::read_from_mp3(&local_path).unwrap_or_default();
            let local_team = local_meta.team_tag.trim();
            let local_notes = local_meta.notes.trim();
            let local_date = local_meta.recorded_at.trim();

            let cloud_team = cloud.team_tag.as_deref().unwrap_or("").trim();
            let cloud_notes = cloud.notes.as_deref().unwrap_or("").trim();
            let cloud_date = cloud.match_date.as_deref().or(cloud.recorded_at.as_deref()).unwrap_or("").trim();

            let meta_differs = local_team != cloud_team || local_notes != cloud_notes || local_date != cloud_date;
            if meta_differs && can_patch {
                let sha_matches = match cloud.sha256.as_deref() {
                    Some(cloud_sha) if !cloud_sha.is_empty() => CloudSyncClient::compute_sha256(&local_path)
                        .map(|local_sha| local_sha.eq_ignore_ascii_case(cloud_sha.trim()))
                        .unwrap_or(false),
                    _ => false,
                };
                if sha_matches {
                    let t_opt = if local_team.is_empty() { None } else { Some(local_team) };
                    let n_opt = if local_notes.is_empty() { None } else { Some(local_notes) };
                    let d_opt = if local_date.is_empty() { None } else { Some(local_date) };
                    match client.update_recording_metadata(&gid, t_opt, n_opt, d_opt).await {
                        Ok(_) => {
                            item.team_tag = t_opt.map(str::to_string);
                            item.notes = n_opt.map(str::to_string);
                            item.match_date = d_opt.map(str::to_string);
                            item.recorded_at = d_opt.map(str::to_string);
                            state.log(&format!("☁️ Pushed updated local metadata for {} to cloud (PATCH).", gid));
                        }
                        Err(e) => {
                            state.log(&format!("⚠️ Failed to PATCH metadata for {} during sync: {}", gid, e));
                        }
                    }
                }
            }
        }
    }

    save_remote_cache_sync(&items);
    state.log(&format!("✓ Retrieved {} remote recording(s) from server.", items.len()));
    Ok(items)
}

fn apply_cloud_metadata_to_downloaded_file(dest_path: &std::path::Path, cloud: &CloudRecordingDto, filename: &str) {
    let mut meta = ScrimMetadata::read_from_mp3(dest_path).unwrap_or_default();
    meta.game_id = cloud.game_id.trim().to_string();
    meta.team_tag = cloud.team_tag.as_deref().unwrap_or("").trim().to_string();
    meta.notes = cloud.notes.as_deref().unwrap_or("").trim().to_string();
    if let Some(d) = cloud.match_date.as_deref().or(cloud.recorded_at.as_deref()) {
        meta.recorded_at = d.trim().to_string();
    } else {
        meta.recorded_at.clear();
    }
    if let Some(p) = cloud.patch.as_deref().or(cloud.game_patch.as_deref()) {
        if !p.trim().is_empty() {
            meta.game_patch = p.trim().to_string();
        }
    }
    let _ = meta.write_to_mp3(dest_path);
    if let Ok(mut cache) = recordings_meta_cache().lock() {
        cache.remove(filename);
    }
}

pub async fn cloud_download_recording_async(game_id: String, state: Arc<AppState>) -> Result<String, String> {
    let cfg = AppConfig::load().map_err(|e| e.to_string())?;
    let client = CloudSyncClient::new(&cfg.remote_server_url, &cfg.remote_api_key);
    let filename = format!("{}.mp3", game_id);
    let dest_path = cfg.record_folder.join(&filename);
    if dest_path.exists() {
        return Ok(dest_path.to_string_lossy().to_string());
    }
    state.log(&format!("⬇ Downloading {}.mp3 from remote server...", game_id));
    client.download_recording(&game_id, &dest_path).await?;
    if let Ok(Some(cloud)) = client.get_recording(&game_id).await {
        apply_cloud_metadata_to_downloaded_file(&dest_path, &cloud, &filename);
    } else if let Ok(mut cache) = recordings_meta_cache().lock() {
        cache.remove(&filename);
    }
    state.log(&format!("✓ Successfully downloaded {}.mp3", game_id));
    Ok(dest_path.to_string_lossy().to_string())
}

pub async fn cloud_download_all_async(state: Arc<AppState>) -> Result<usize, String> {
    let cfg = AppConfig::load().map_err(|e| e.to_string())?;
    let client = CloudSyncClient::new(&cfg.remote_server_url, &cfg.remote_api_key);
    let items = client.list_recordings().await?;

    let mut count = 0;
    for it in items {
        let filename = format!("{}.mp3", it.game_id);
        let dest = cfg.record_folder.join(&filename);
        if !dest.exists() {
            state.log(&format!("⬇ Batch downloading missing scrim: {}.mp3...", it.game_id));
            if client.download_recording(&it.game_id, &dest).await.is_ok() {
                if let Ok(Some(cloud)) = client.get_recording(&it.game_id).await {
                    apply_cloud_metadata_to_downloaded_file(&dest, &cloud, &filename);
                } else {
                    apply_cloud_metadata_to_downloaded_file(&dest, &it, &filename);
                }
                count += 1;
                state.log(&format!("✓ Downloaded {}.mp3", it.game_id));
            }
        }
    }
    state.log(&format!("✓ Batch download complete: {} files downloaded.", count));
    Ok(count)
}

pub async fn cloud_upload_recording_async(game_id: String, state: Arc<AppState>) -> Result<String, String> {
    let cfg = AppConfig::load().map_err(|e| e.to_string())?;
    let client = CloudSyncClient::new(&cfg.remote_server_url, &cfg.remote_api_key);
    let file_path = cfg.record_folder.join(format!("{}.mp3", game_id));
    if !file_path.exists() {
        return Err(format!("Local file does not exist: {}.mp3", game_id));
    }

    let meta = ScrimMetadata::read_from_mp3(&file_path).unwrap_or_default();
    let team_tag = if meta.team_tag.trim().is_empty() { None } else { Some(meta.team_tag.trim()) };
    let notes = if meta.notes.trim().is_empty() { None } else { Some(meta.notes.trim()) };
    let match_date = if meta.recorded_at.trim().is_empty() { None } else { Some(meta.recorded_at.trim()) };
    let patch = if meta.game_patch.trim().is_empty() { None } else { Some(meta.game_patch.trim()) };

    if let Ok(Some(_)) = client.get_recording(&game_id).await {
        state.log(&format!("☁️ {}.mp3 already exists on server; updating metadata via PATCH...", game_id));
        client.update_recording_metadata(&game_id, team_tag, notes, match_date).await?;
        state.log(&format!("✓ Metadata updated on server for {}.mp3", game_id));
        return Ok("Metadata updated on server".to_string());
    }

    let mut match_data = load_local_match_data(&cfg.record_folder, &game_id);
    if match_data.is_none() {
        if let Some(creds) = LcuCredentials::find_active() {
            if let Some(eog_json) = creds.get_eog_stats_block().await {
                if let Ok(pretty) = serde_json::to_string_pretty(&eog_json) {
                    if pretty.len() < 10 * 1024 * 1024 {
                        let md_dir = cfg.record_folder.join("match_data");
                        let _ = std::fs::create_dir_all(&md_dir);
                        let _ = std::fs::write(md_dir.join(format!("{}.json", game_id.trim())), &pretty);
                        match_data = Some(pretty);
                    }
                }
            }
        }
    }

    state.log(&format!("⬆ Uploading {}.mp3 to remote server...", game_id));
    let res = client.upload_recording(&game_id, &file_path, team_tag, notes, patch, match_date, match_data.as_deref()).await?;
    let msg = res.get("message").and_then(|m| m.as_str()).unwrap_or("Uploaded successfully");
    state.log(&format!("✓ {}: {}.mp3", msg, game_id));
    Ok(msg.to_string())
}

fn pov_uploaded_cache_path() -> std::path::PathBuf {
    AppConfig::config_path()
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("pov_uploaded_cache.json")
}

fn load_pov_uploaded_cache() -> HashSet<String> {
    let path = pov_uploaded_cache_path();
    let Ok(bytes) = std::fs::read(&path) else {
        return HashSet::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn mark_pov_uploaded_cache(filename: &str) {
    let mut set = load_pov_uploaded_cache();
    set.insert(filename.to_string());
    let path = pov_uploaded_cache_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_vec(&set) {
        let _ = std::fs::write(&path, json);
    }
}

pub fn parse_pov_filename(stem: &str) -> (String, String) {
    let mut base = stem.trim();
    // Strip collision counter suffix like "_1" if present
    if let Some((left, right)) = base.rsplit_once('_') {
        if !right.is_empty() && right.chars().all(|c| c.is_ascii_digit()) && left.contains('_') {
            base = left;
        }
    }
    if let Some((gid, champ)) = base.rsplit_once('_') {
        (gid.trim().to_string(), champ.trim().to_string())
    } else {
        (base.to_string(), "Unknown".to_string())
    }
}

pub fn get_pov_recordings_sync(remote_items: &[CloudRecordingDto]) -> Vec<PovRecordingItem> {
    let pov_dir = AppConfig::load()
        .map(|c| c.record_folder.join("pov_record"))
        .unwrap_or_else(|_| std::path::PathBuf::from("recordings").join("pov_record"));

    let Ok(entries) = std::fs::read_dir(&pov_dir) else {
        return Vec::new();
    };

    let remote_ids: HashSet<String> = remote_items
        .iter()
        .map(|r| r.game_id.trim().to_string())
        .collect();
    let mut uploaded_cache = load_pov_uploaded_cache();
    let mut cache_pruned = false;

    let mut items_with_mtime: Vec<(u64, PovRecordingItem)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        if fname.starts_with(".tmp_pov_") {
            continue;
        }
        let is_mp4 = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("mp4"))
            .unwrap_or(false);
        if !is_mp4 {
            continue;
        }

        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let (game_id, champion) = parse_pov_filename(stem);

        let (size_bytes, mtime_secs) = entry
            .metadata()
            .map(|m| {
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                (m.len(), mt)
            })
            .unwrap_or((0, 0));

        let size_mb = size_bytes as f64 / (1024.0 * 1024.0);
        let size_str = if size_mb >= 1024.0 {
            format!("{:.2} GB", size_mb / 1024.0)
        } else {
            format!("{:.1} MB", size_mb)
        };
        let date_str = chrono::DateTime::from_timestamp(mtime_secs as i64, 0)
            .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "—".to_string());

        let has_remote_mp3 = !game_id.is_empty() && remote_ids.contains(&game_id);
        let pov_uploaded = if has_remote_mp3 {
            uploaded_cache.contains(&fname)
        } else {
            if uploaded_cache.remove(&fname) {
                cache_pruned = true;
            }
            false
        };

        items_with_mtime.push((
            mtime_secs,
            PovRecordingItem {
                filename: fname,
                file_path: path,
                game_id,
                champion,
                size_str,
                date_str,
                has_remote_mp3,
                pov_uploaded,
            },
        ));
    }

    if cache_pruned {
        let path = pov_uploaded_cache_path();
        if let Ok(json) = serde_json::to_vec(&uploaded_cache) {
            let _ = std::fs::write(&path, json);
        }
    }

    items_with_mtime.sort_by(|a, b| b.0.cmp(&a.0));
    items_with_mtime.into_iter().map(|(_, item)| item).collect()
}

pub fn delete_pov_recording_sync(file_path: &std::path::Path) -> Result<(), String> {
    std::fs::remove_file(file_path).map_err(|e| format!("Failed to delete POV file: {}", e))
}

pub async fn cloud_upload_pov_async(
    game_id: String,
    champion: String,
    file_path: std::path::PathBuf,
    state: Arc<AppState>,
) -> Result<String, String> {
    let cfg = AppConfig::load().map_err(|e| e.to_string())?;
    if cfg.remote_server_url.is_empty() || cfg.remote_api_key.is_empty() {
        return Err("Server URL and API key must be configured in Settings.".to_string());
    }
    let fname = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("pov.mp4")
        .to_string();

    let client = CloudSyncClient::new(&cfg.remote_server_url, &cfg.remote_api_key);
    state.log(&format!("⬆ Uploading POV {} ({} • Game #{}) to remote server...", fname, champion, game_id));
    let res = client.upload_pov(&game_id, &champion, &file_path).await?;
    mark_pov_uploaded_cache(&fname);
    let msg = res.get("message").and_then(|m| m.as_str()).unwrap_or("POV uploaded successfully");
    state.log(&format!("✅ {}: {}", msg, fname));
    Ok(msg.to_string())
}

pub async fn cloud_delete_recording_async(game_id: String, state: Arc<AppState>) -> Result<String, String> {
    let cfg = AppConfig::load().map_err(|e| e.to_string())?;
    let client = CloudSyncClient::new(&cfg.remote_server_url, &cfg.remote_api_key);
    state.log(&format!("🗑 Requesting remote server deletion of {}.mp3...", game_id));
    let res = client.delete_recording(&game_id).await?;
    state.log(&format!("✓ {}", res));
    Ok(res)
}

pub async fn check_for_updates_async(state: Arc<AppState>) -> Result<UpdateInfo, String> {
    state.log("🔄 Checking GitHub Releases for newer versions...");
    match updater::check_for_update(updater::CURRENT_VERSION).await {
        Ok(info) => {
            if info.available {
                state.log(&format!("🌟 New version available: {} (current: {})", info.latest_version, info.current_version));
            } else {
                state.log(&format!("✓ You are using the latest version ({}).", info.current_version));
            }
            Ok(info)
        }
        Err(e) => {
            state.log(&format!("⚠️ Update check failed: {}", e));
            Err(e)
        }
    }
}

pub async fn apply_update_async(download_url: String, state: Arc<AppState>) -> Result<(), String> {
    state.log("⬇️ Downloading update and preparing application restart...");
    let prog_lock = state.update_progress.clone();
    let cb = Box::new(move |downloaded: u64, total: u64, pct: u32, status: &str| {
        let p = DownloadProgress {
            downloaded,
            total,
            percentage: pct,
            status: status.to_string(),
        };
        if let Ok(mut lk) = prog_lock.lock() {
            *lk = Some(p);
        }
    });
    updater::download_and_apply_update(&download_url, Some(cb)).await
}

pub fn enable_replay_api_sync(state: &AppState) -> Result<String, String> {
    let res = ReplayConfigManager::enable_replay_api();
    match &res {
        Ok(msg) => state.log(&format!("⚡ {}", msg.lines().next().unwrap_or("Replay API enabled."))),
        Err(e) => state.log(&format!("⚠️ Failed to enable Replay API: {}", e)),
    }
    res
}

pub fn respond_discord_auth(state: &AppState, confirmed: bool) {
    if confirmed {
        state.discord_voice.confirm_auth();
        state.log("🔗 Opening Discord authorization prompt for mute/deafen sync...");
    } else {
        state.discord_voice.dismiss_auth();
        state.log("ℹ️ Discord mute sync authorization deferred.");
    }
}

pub async fn run_headless_mode() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    unsafe {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AttachConsole(dwProcessId: u32) -> i32;
        }
        AttachConsole(0xFFFFFFFF);
    }

    info!("Running in headless watcher CLI mode...");
    let config = AppConfig::load()?;
    let stop_signal = Arc::new(AtomicBool::new(false));
    let stop_ctrlc = stop_signal.clone();

    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            info!("Shutdown signal received (Ctrl+C).");
            stop_ctrlc.store(true, Ordering::SeqCst);
        }
    });

    let recorder = LeagueRecorder::new(config.clone());
    let replay_sync = ReplaySynchronizer::new(config);
    let rec_stop = stop_signal.clone();
    let rep_stop = stop_signal.clone();

    let rec_handle = tokio::spawn(async move {
        recorder.run_watcher_loop(rec_stop, None, None, None, None, None, None, None).await;
    });
    let rep_handle = tokio::spawn(async move {
        replay_sync.run_sync_watcher(rep_stop, None, None, None, None, None).await;
    });

    let _ = tokio::join!(rec_handle, rep_handle);
    Ok(())
}

#[cfg(windows)]
pub fn is_league_foreground() -> bool {
    unsafe extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, lpdwProcessId: *mut u32) -> u32;
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
        fn QueryFullProcessImageNameW(hProcess: isize, dwFlags: u32, lpExeName: *mut u16, lpdwSize: *mut u32) -> i32;
        fn CloseHandle(hObject: isize) -> i32;
        fn GetAncestor(hwnd: isize, gaFlags: u32) -> isize;
    }
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd == 0 {
        return false;
    }

    let overlay_h = OVERLAY_HWND.load(Ordering::SeqCst);
    if overlay_h != 0 {
        const GA_ROOT: u32 = 2;
        const GA_ROOTOWNER: u32 = 3;
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        let root_owner = unsafe { GetAncestor(hwnd, GA_ROOTOWNER) };
        if hwnd == overlay_h || root == overlay_h || root_owner == overlay_h {
            return true;
        }
    }

    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == 0 || pid == std::process::id() {
        return false;
    }

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    let h_proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h_proc != 0 {
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let success = unsafe { QueryFullProcessImageNameW(h_proc, 0, buf.as_mut_ptr(), &mut size) };
        unsafe { CloseHandle(h_proc) };
        if success != 0 && size > 0 {
            let path_os = String::from_utf16_lossy(&buf[..size as usize]).to_lowercase();
            return path_os.ends_with("league of legends.exe");
        }
    }

    false
}

#[cfg(not(windows))]
pub fn is_league_foreground() -> bool {
    true
}

#[cfg(windows)]
pub fn is_m_key_pressed() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(vKey: i32) -> i16;
    }
    const VK_M: i32 = 0x4D;
    unsafe { (GetAsyncKeyState(VK_M) as u16 & 0x8000) != 0 }
}

#[cfg(not(windows))]
pub fn is_m_key_pressed() -> bool {
    false
}

#[cfg(windows)]
pub fn check_single_instance_or_focus() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(lpMutexAttributes: *mut std::ffi::c_void, bInitialOwner: i32, lpName: *const u16) -> isize;
        fn GetLastError() -> u32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn FindWindowW(lpClassName: *const u16, lpWindowName: *const u16) -> isize;
        fn ShowWindow(hwnd: isize, nCmdShow: i32) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    const ERROR_ALREADY_EXISTS: u32 = 183;
    let name: Vec<u16> = "Local\\LeagueVoiceRecorder_SingleInstance_GPUI\0".encode_utf16().collect();
    unsafe {
        let h = CreateMutexW(std::ptr::null_mut(), 1, name.as_ptr());
        if h != 0 && GetLastError() == ERROR_ALREADY_EXISTS {
            let title: Vec<u16> = "League Voice Recorder & Replay Synchronizer\0".encode_utf16().collect();
            let existing = FindWindowW(std::ptr::null(), title.as_ptr());
            if existing != 0 {
                const WM_APP_RESTORE: u32 = 0x8000 + 42;
                PostMessageW(existing, WM_APP_RESTORE, 0, 0);
                ShowWindow(existing, 9);
                SetForegroundWindow(existing);
            }
            return false;
        }
    }
    true
}

#[cfg(not(windows))]
pub fn check_single_instance_or_focus() -> bool {
    true
}

#[cfg(windows)]
pub fn play_tray_chime() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBeep(uType: u32) -> i32;
    }
    unsafe {
        MessageBeep(0x00000040);
    }
}

#[cfg(windows)]
static PREV_MAIN_WND_PROC: AtomicIsize = AtomicIsize::new(0);

#[cfg(windows)]
pub fn install_main_window_hook(hwnd: isize) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowLongPtrW(hWnd: isize, nIndex: i32, dwNewLong: isize) -> isize;
        fn GetWindowLongPtrW(hWnd: isize, nIndex: i32) -> isize;
        fn CallWindowProcW(lpPrevWndFunc: isize, hWnd: isize, msg: u32, wParam: usize, lParam: isize) -> isize;
        fn ShowWindow(hWnd: isize, nCmdShow: i32) -> i32;
        fn SetForegroundWindow(hWnd: isize) -> i32;
        fn SetWindowPos(hWnd: isize, hWndInsertAfter: isize, X: i32, Y: i32, cx: i32, cy: i32, uFlags: u32) -> i32;
    }

    const GWL_STYLE: i32 = -16;
    const WS_MAXIMIZEBOX: isize = 0x00010000;
    const WS_THICKFRAME: isize = 0x00040000;
    const WM_SIZE: u32 = 0x0005;
    const SIZE_MINIMIZED: usize = 1;
    const WM_SYSCOMMAND: u32 = 0x0112;
    const SC_MINIMIZE: usize = 0xF020;
    const WM_APP_RESTORE: u32 = 0x8000 + 42;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_FRAMECHANGED: u32 = 0x0020;

    unsafe extern "system" fn main_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
        #[repr(C)]
        struct Point {
            x: i32,
            y: i32,
        }
        #[repr(C)]
        struct Rect {
            left: i32,
            top: i32,
            right: i32,
            bottom: i32,
        }
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetCursorPos(lpPoint: *mut Point) -> i32;
            fn GetWindowRect(hWnd: isize, lpRect: *mut Rect) -> i32;
        }

        let is_titlebar_minimize_click = || -> bool {
            let mut pt = Point { x: 0, y: 0 };
            let mut rc = Rect { left: 0, top: 0, right: 0, bottom: 0 };
            if unsafe { GetCursorPos(&mut pt) != 0 && GetWindowRect(hwnd, &mut rc) != 0 } {
                pt.x >= rc.left && pt.x <= rc.right && pt.y >= rc.top && pt.y <= rc.top + 60
            } else {
                false
            }
        };

        if (msg == WM_SYSCOMMAND && (wparam & 0xFFF0) == SC_MINIMIZE)
            || (msg == WM_SIZE && wparam == SIZE_MINIMIZED)
        {
            let minimize_to_tray = AppConfig::load().map(|c| c.minimize_to_tray).unwrap_or(true);
            if minimize_to_tray && (TRAY_MINIMIZED_FLAG.load(Ordering::SeqCst) || is_titlebar_minimize_click()) {
                if !TRAY_MINIMIZED_FLAG.swap(true, Ordering::SeqCst) {
                    TRAY_TOAST_PENDING.store(true, Ordering::SeqCst);
                    play_tray_chime();
                }
                unsafe { ShowWindow(hwnd, 0); } // SW_HIDE
                if msg == WM_SYSCOMMAND {
                    return 0;
                }
            }
        }
        if msg == WM_APP_RESTORE {
            DORMANT_PREWARM.store(false, Ordering::SeqCst);
            TRAY_MINIMIZED_FLAG.store(false, Ordering::SeqCst);
            unsafe {
                ShowWindow(hwnd, 9); // SW_RESTORE
                SetForegroundWindow(hwnd);
            }
            return 0;
        }
        let prev = PREV_MAIN_WND_PROC.load(Ordering::SeqCst);
        if prev != 0 {
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        } else {
            0
        }
    }

    MAIN_HWND.store(hwnd, Ordering::SeqCst);
    unsafe {
        let cur = GetWindowLongPtrW(hwnd, GWL_STYLE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, cur & !WS_MAXIMIZEBOX & !WS_THICKFRAME);
        SetWindowPos(hwnd, 0, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
        let prev = SetWindowLongPtrW(hwnd, -4, main_proc as *const () as isize);
        PREV_MAIN_WND_PROC.store(prev, Ordering::SeqCst);
        if DORMANT_PREWARM.load(Ordering::SeqCst) {
            ShowWindow(hwnd, 0); // SW_HIDE
        }
    }
}

#[cfg(windows)]
pub fn show_or_hide_hwnd(hwnd: isize, show: bool) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(hWnd: isize, nCmdShow: i32) -> i32;
        fn SetForegroundWindow(hWnd: isize) -> i32;
    }
    if hwnd == 0 {
        return;
    }
    unsafe {
        if show {
            DORMANT_PREWARM.store(false, Ordering::SeqCst);
            TRAY_MINIMIZED_FLAG.store(false, Ordering::SeqCst);
            ShowWindow(hwnd, 9); // SW_RESTORE
            SetForegroundWindow(hwnd);
        } else {
            ShowWindow(hwnd, 0); // SW_HIDE
        }
    }
}

static PREV_OVERLAY_WND_PROC: AtomicIsize = AtomicIsize::new(0);

#[cfg(windows)]
pub fn install_overlay_window_hook(hwnd: isize) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowLongPtrW(hWnd: isize, nIndex: i32, dwNewLong: isize) -> isize;
        fn CallWindowProcW(lpPrevWndFunc: isize, hWnd: isize, msg: u32, wParam: usize, lParam: isize) -> isize;
    }
    if hwnd == 0 {
        return;
    }
    const WM_CONTEXTMENU: u32 = 0x007B;
    const WM_NCRBUTTONDOWN: u32 = 0x00A4;
    const WM_NCRBUTTONUP: u32 = 0x00A5;
    const WM_RBUTTONDOWN: u32 = 0x0204;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_RBUTTONDBLCLK: u32 = 0x0206;

    unsafe extern "system" fn overlay_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
        match msg {
            WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_NCRBUTTONDOWN | WM_NCRBUTTONUP | WM_CONTEXTMENU => {
                return 0;
            }
            _ => {}
        }
        let prev = PREV_OVERLAY_WND_PROC.load(Ordering::SeqCst);
        if prev != 0 {
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        } else {
            0
        }
    }

    OVERLAY_HWND.store(hwnd, Ordering::SeqCst);
    unsafe {
        let prev = SetWindowLongPtrW(hwnd, -4, overlay_proc as *const () as isize);
        PREV_OVERLAY_WND_PROC.store(prev, Ordering::SeqCst);
    }
}

#[cfg(windows)]
pub fn update_overlay_click_through_for_cursor(hwnd: isize, locked: bool, is_replay: bool) {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCursorPos(lpPoint: *mut Point) -> i32;
        fn GetWindowRect(hWnd: isize, lpRect: *mut Rect) -> i32;
        fn GetWindowLongPtrW(hWnd: isize, nIndex: i32) -> isize;
        fn SetWindowLongPtrW(hWnd: isize, nIndex: i32, dwNewLong: isize) -> isize;
    }
    if hwnd == 0 {
        return;
    }
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TRANSPARENT: isize = 0x00000020;

    let want_transparent = if !locked {
        false
    } else {
        let mut pt = Point { x: 0, y: 0 };
        let mut rc = Rect { left: 0, top: 0, right: 0, bottom: 0 };
        let ok = unsafe { GetCursorPos(&mut pt) != 0 && GetWindowRect(hwnd, &mut rc) != 0 };
        if !ok {
            true
        } else {
            let w = (rc.right - rc.left).max(1) as f32;
            let h = (rc.bottom - rc.top).max(1) as f32;
            let fx = (pt.x - rc.left) as f32 / w * 350.0;
            let fy = (pt.y - rc.top) as f32 / h * 76.0;
            let in_lock = fx >= 306.0 && fx <= 348.0 && fy >= 2.0 && fy <= 36.0;
            let in_vol = is_replay && fx >= 72.0 && fx <= 246.0 && fy >= 38.0 && fy <= 74.0;
            !(in_lock || in_vol)
        }
    };

    unsafe {
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let has_transp = (cur & WS_EX_TRANSPARENT) != 0;
        if want_transparent != has_transp {
            let next = if want_transparent {
                cur | WS_EX_TRANSPARENT
            } else {
                cur & !WS_EX_TRANSPARENT
            };
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
        }
    }
}

#[cfg(windows)]
pub fn get_window_top_left(hwnd: isize) -> Option<(i32, i32)> {
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowRect(hWnd: isize, lpRect: *mut Rect) -> i32;
    }
    if hwnd == 0 {
        return None;
    }
    let mut rc = Rect { left: 0, top: 0, right: 0, bottom: 0 };
    if unsafe { GetWindowRect(hwnd, &mut rc) } != 0 {
        Some((rc.left, rc.top))
    } else {
        None
    }
}

#[cfg(windows)]
pub fn apply_toast_win32_styles(hwnd: isize) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowLongPtrW(hWnd: isize, nIndex: i32) -> isize;
        fn SetWindowLongPtrW(hWnd: isize, nIndex: i32, dwNewLong: isize) -> isize;
        fn SetWindowPos(hWnd: isize, hWndInsertAfter: isize, X: i32, Y: i32, cx: i32, cy: i32, uFlags: u32) -> i32;
    }
    if hwnd == 0 {
        return;
    }
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_NOACTIVATE: isize = 0x08000000;
    const WS_EX_TOOLWINDOW: isize = 0x00000080;
    const HWND_TOPMOST: isize = -1;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOACTIVATE: u32 = 0x0010;
    unsafe {
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, cur | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW);
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

#[cfg(windows)]
pub fn set_overlay_opacity(hwnd: isize, opacity: f32) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetLayeredWindowAttributes(hwnd: isize, crKey: u32, bAlpha: u8, dwFlags: u32) -> i32;
    }
    if hwnd == 0 {
        return;
    }
    const LWA_ALPHA: u32 = 0x00000002;
    let alpha = (opacity.clamp(0.4, 1.0) * 255.0).round() as u8;
    unsafe {
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
    }
}

#[cfg(windows)]
pub fn apply_overlay_win32_styles(hwnd: isize, click_through: bool) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowLongPtrW(hWnd: isize, nIndex: i32) -> isize;
        fn SetWindowLongPtrW(hWnd: isize, nIndex: i32, dwNewLong: isize) -> isize;
        fn SetWindowPos(hWnd: isize, hWndInsertAfter: isize, X: i32, Y: i32, cx: i32, cy: i32, uFlags: u32) -> i32;
    }
    if hwnd == 0 {
        return;
    }
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_LAYERED: isize = 0x00080000;
    const WS_EX_TRANSPARENT: isize = 0x00000020;
    const WS_EX_NOACTIVATE: isize = 0x08000000;
    const WS_EX_TOOLWINDOW: isize = 0x00000080;
    const HWND_TOPMOST: isize = -1;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOACTIVATE: u32 = 0x0010;

    OVERLAY_HWND.store(hwnd, Ordering::SeqCst);
    unsafe {
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let base = cur | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let next = if click_through { base | WS_EX_TRANSPARENT } else { base & !WS_EX_TRANSPARENT };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

pub fn load_tray_icon() -> Option<tray_icon::Icon> {
    let bytes: &[u8] = include_bytes!("../assets/icon.png");
    let img = image::load_from_memory(bytes).ok()?.resize_exact(32, 32, image::imageops::FilterType::Lanczos3);
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    tray_icon::Icon::from_rgba(rgba.into_raw(), w, h).ok()
}
