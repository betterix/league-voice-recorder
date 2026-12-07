use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::slider::{SliderEvent, SliderState, SliderValue};
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::slider::Slider;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{IndexPath, Sizable, Theme, ThemeMode};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use league_voice_recorder::audio::AudioCaptureManager;
use league_voice_recorder::cloud_sync::CloudRecordingDto;
use league_voice_recorder::config::AppConfig;
use league_voice_recorder::i18n;
use league_voice_recorder::lcu::LcuCredentials;
use league_voice_recorder::scrim_meta::ScrimMetadata;
use league_voice_recorder::updater;

use crate::app_backend::{
    self, AppState, DownloadProgress, PlaybackStateDto, PovRecordingItem, RecordingItem,
    SystemHealthDto, TelemetryDto,
};
use crate::ui::theme::{HextechTheme, tr, tr_params};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Log,
    Recordings,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RecordingsSubTab {
    Audio,
    Pov,
}

pub struct MainWindowView {
    pub state: Arc<AppState>,
    pub tokio_handle: tokio::runtime::Handle,
    pub cfg: AppConfig,
    pub theme: HextechTheme,
    pub active_tab: ActiveTab,
    pub focus_handle: FocusHandle,

    // Health & Status
    pub health: SystemHealthDto,
    pub is_recording: bool,
    pub is_replay_sync: bool,
    pub rec_status: String,
    pub rec_detail: String,
    pub rep_status: String,
    pub rep_detail: String,
    pub match_clock: Option<String>,
    pub discord_muted: bool,
    pub discord_auth_pending: bool,
    pub discord_auth_dismissed: bool,

    // VU Meters (ballistic smoothing)
    pub smooth_app: f32,
    pub smooth_mic: f32,

    // Logs & Telemetry
    pub logs: Vec<String>,
    pub autoscroll: bool,
    pub pending_log_scroll: bool,
    pub log_scroll_handle: ScrollHandle,
    pub debug_panel_visible: bool,
    pub telemetry: TelemetryDto,

    // Recordings & Cloud
    pub recordings_sub_tab: RecordingsSubTab,
    pub recordings: Vec<RecordingItem>,
    pub pov_recordings: Vec<PovRecordingItem>,
    pub remote_cache: Vec<CloudRecordingDto>,
    pub cloud_role: String,
    pub cloud_test_status: String,
    pub active_patch: String,
    pub is_syncing_remote: bool,
    pub is_downloading_all: bool,
    pub uploading_ids: std::collections::HashSet<String>,
    pub uploading_pov_files: std::collections::HashSet<String>,
    pub downloading_ids: std::collections::HashSet<String>,
    pub deleting_remote_ids: std::collections::HashSet<String>,
    pub is_testing_cloud: bool,
    pub is_checking_updates: bool,

    // Updater & Mute & Brand Logo
    pub app_icon: Arc<gpui_kit::Image>,
    pub update_available: bool,
    pub update_dismissed: bool,
    pub update_latest_version: String,
    pub update_download_url: Option<String>,
    pub update_status_msg: String,
    pub update_progress: Option<DownloadProgress>,
    pub prev_unmuted_volume: u32,

    // Sliders
    pub replay_volume_slider: Entity<SliderState>,
    pub hud_opacity_slider: Entity<SliderState>,
    pub vp_volume_slider: Entity<SliderState>,

    // Settings Inputs & Selects
    pub cfg_folder_input: Entity<InputState>,
    pub cfg_volume_input: Entity<InputState>,
    pub cfg_cloud_url_input: Entity<InputState>,
    pub cfg_cloud_key_input: Entity<InputState>,
    pub lang_select: Entity<SelectState<SearchableVec<SharedString>>>,
    pub theme_select: Entity<SelectState<SearchableVec<SharedString>>>,
    pub mic_select: Entity<SelectState<SearchableVec<SharedString>>>,
    pub lang_codes: Vec<String>,
    pub mic_devices: Vec<String>,

    // Modals
    pub edit_modal_open: bool,
    pub edit_filename: String,
    pub edit_game_id: String,
    pub edit_recorded_at: String,
    pub edit_team_input: Entity<InputState>,
    pub edit_patch_input: Entity<InputState>,
    pub edit_notes_input: Entity<InputState>,

    pub vp_modal_open: bool,
    pub vp_filename: String,
    pub vp_state: PlaybackStateDto,

    pub onboarding_open: bool,
    pub onboarding_step: usize,

    // Startup & tab-switch animations (matching css lvrStreamIn)
    pub startup_at: std::time::Instant,
    pub tab_switch_at: std::time::Instant,
    pub has_switched_tab: bool,
    pub first_frame_rendered: bool,
}

fn cubic_bezier_ease_out(x: f32) -> f32 {
    // Solves CSS cubic-bezier(0.16, 1.0, 0.3, 1.0) for x in [0, 1]
    let x = x.clamp(0.0, 1.0);
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..12 {
        let mid = 0.5 * (lo + hi);
        let u = 1.0 - mid;
        let bx = 3.0 * u * u * mid * 0.16 + 3.0 * u * mid * mid * 0.3 + mid * mid * mid;
        if bx < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let t = 0.5 * (lo + hi);
    let u = 1.0 - t;
    (3.0 * u * u * t * 1.0 + 3.0 * u * t * t * 1.0 + t * t * t).clamp(0.0, 1.0)
}

fn lvr_stream_in(elapsed_ms: f32, delay_ms: f32, duration_ms: f32) -> (f32, f32) {
    if elapsed_ms <= delay_ms {
        (0.0, 10.0)
    } else if elapsed_ms >= delay_ms + duration_ms {
        (1.0, 0.0)
    } else {
        let eased = cubic_bezier_ease_out((elapsed_ms - delay_ms) / duration_ms);
        (eased, 10.0 * (1.0 - eased))
    }
}

fn scale_vu(peak: f32) -> f32 {
    if peak <= 0.0025 {
        0.0
    } else {
        ((peak - 0.0025) / 0.9975).powf(0.42).clamp(0.0, 1.0)
    }
}

fn fmt_mm_ss(secs: f64) -> String {
    let s = secs.max(0.0).floor() as u64;
    format!("{:02}:{:02}", s / 60, s % 60)
}

impl MainWindowView {
    pub fn new(
        state: Arc<AppState>,
        tokio_handle: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cfg = AppConfig::load().unwrap_or_default();
        i18n::set_language(&cfg.language);
        let is_dark = cfg.theme != "light";
        Theme::change(
            if is_dark { ThemeMode::Dark } else { ThemeMode::Light },
            Some(window),
            cx,
        );

        let theme = HextechTheme::from_dark(is_dark);

        let replay_volume_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(200.0)
                .step(1.0)
                .default_value(cfg.replay_volume as f32)
        });
        let hud_opacity_slider = cx.new(|_| {
            SliderState::new()
                .min(40.0)
                .max(100.0)
                .step(1.0)
                .default_value((cfg.hud_opacity * 100.0).round().clamp(40.0, 100.0))
        });
        let vp_volume_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(200.0)
                .step(1.0)
                .default_value(cfg.replay_volume as f32)
        });

        let folder_val = cfg.record_folder.to_string_lossy().to_string();
        let vol_val = cfg.replay_volume.to_string();
        let url_val = cfg.remote_server_url.clone();
        let key_val = cfg.remote_api_key.clone();

        let cfg_folder_input = cx.new(|cx| InputState::new(window, cx).default_value(folder_val));
        let cfg_volume_input = cx.new(|cx| InputState::new(window, cx).default_value(vol_val));
        let cfg_cloud_url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://your-server-ip-or-domain:8443")
                .default_value(url_val)
        });
        let cfg_cloud_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste your UPLOAD_KEY or PULL_KEY")
                .default_value(key_val)
                .masked(true)
        });

        let edit_team_input = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. G2, FNC, T1"));
        let edit_patch_input = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. 14.23"));
        let edit_notes_input = cx.new(|cx| InputState::new(window, cx).placeholder("Match notes..."));

        let lang_map = i18n::get_available_languages();
        let mut lang_pairs: Vec<(String, String)> = lang_map.into_iter().collect();
        lang_pairs.sort_by(|a, b| a.0.cmp(&b.0));
        if lang_pairs.is_empty() {
            lang_pairs = vec![
                ("en".into(), "English".into()),
                ("hu".into(), "Magyar".into()),
            ];
        }
        let lang_codes: Vec<String> = lang_pairs.iter().map(|(c, _)| c.clone()).collect();
        let lang_labels: Vec<SharedString> = lang_pairs.iter().map(|(_, n)| SharedString::from(n.clone())).collect();
        let lang_idx = lang_codes.iter().position(|c| c == &cfg.language).unwrap_or(0);
        let lang_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(lang_labels),
                Some(IndexPath::default().row(lang_idx)),
                window,
                cx,
            )
        });

        let theme_labels = vec![
            SharedString::from("Dark 🌙"),
            SharedString::from("Light ☀️"),
            SharedString::from("System Default 💻"),
        ];
        let theme_idx = match cfg.theme.as_str() {
            "light" => 1,
            "system" => 2,
            _ => 0,
        };
        let theme_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(theme_labels),
                Some(IndexPath::default().row(theme_idx)),
                window,
                cx,
            )
        });

        // Defer CPAL mic enumeration to background so UI window opens instantaneously
        let mut mic_devices = vec!["Default Microphone".to_string()];
        if !cfg.mic_device_name.is_empty() && cfg.mic_device_name != "default" {
            mic_devices.push(cfg.mic_device_name.clone());
        }
        let mic_labels: Vec<SharedString> = mic_devices.iter().map(|m| SharedString::from(m.clone())).collect();
        let mic_idx = if mic_devices.len() > 1 { 1 } else { 0 };
        let mic_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(mic_labels),
                Some(IndexPath::default().row(mic_idx)),
                window,
                cx,
            )
        });

        // Subscribe to sliders & selects
        cx.subscribe_in(&replay_volume_slider, window, |this, _, ev: &SliderEvent, _, cx| {
            let (SliderEvent::Change(val) | SliderEvent::Release(val)) = ev;
            let vol = match val {
                SliderValue::Single(v) => v.round() as u32,
                SliderValue::Range(_, v) => v.round() as u32,
            };
            this.cfg.replay_volume = vol;
            this.state.set_replay_volume(vol);
            cx.notify();
        })
        .detach();

        cx.subscribe_in(&vp_volume_slider, window, |this, _, ev: &SliderEvent, _, cx| {
            let (SliderEvent::Change(val) | SliderEvent::Release(val)) = ev;
            let vol = match val {
                SliderValue::Single(v) => v.round() as u32,
                SliderValue::Range(_, v) => v.round() as u32,
            };
            this.cfg.replay_volume = vol;
            this.state.set_replay_volume(vol);
            cx.notify();
        })
        .detach();

        cx.subscribe_in(&hud_opacity_slider, window, |this, _, ev: &SliderEvent, _, cx| {
            let (SliderEvent::Change(val) | SliderEvent::Release(val)) = ev;
            let pct = match val {
                SliderValue::Single(v) => *v,
                SliderValue::Range(_, v) => *v,
            };
            this.cfg.hud_opacity = (pct / 100.0).clamp(0.4, 1.0);
            let _ = this.cfg.save();
            cx.notify();
        })
        .detach();

        cx.subscribe_in(&lang_select, window, |this, _, ev: &SelectEvent<SearchableVec<SharedString>>, _, cx| {
            if let SelectEvent::Confirm(Some(idx)) = ev {
                if let Some(pos) = this.lang_codes.iter().position(|c| c == idx.as_ref()) {
                    let code = this.lang_codes[pos].clone();
                    this.set_language(&code, cx);
                } else {
                    // idx is the displayed label; find matching code
                    let labels = i18n::get_available_languages();
                    if let Some((code, _)) = labels.iter().find(|(_, name)| name.as_str() == idx.as_ref()) {
                        this.set_language(code, cx);
                    }
                }
            }
        })
        .detach();

        cx.subscribe_in(&theme_select, window, |this, _, ev: &SelectEvent<SearchableVec<SharedString>>, window, cx| {
            if let SelectEvent::Confirm(Some(val)) = ev {
                let new_theme = if val.as_ref().starts_with("Light") {
                    "light"
                } else if val.as_ref().starts_with("System") {
                    "system"
                } else {
                    "dark"
                };
                this.set_theme(new_theme, Some(window), cx);
            }
        })
        .detach();

        cx.subscribe_in(&mic_select, window, |this, _, ev: &SelectEvent<SearchableVec<SharedString>>, _, cx| {
            if let SelectEvent::Confirm(Some(val)) = ev {
                let mic_name = if val.as_ref() == "Default Microphone" {
                    "default".to_string()
                } else {
                    val.to_string()
                };
                this.cfg.mic_device_name = mic_name.clone();
                let _ = this.cfg.save();
                if !this.state.rec_active.load(Ordering::Relaxed) {
                    let target = if mic_name == "default" { None } else { Some(mic_name.as_str()) };
                    if let Ok(mut prev) = this.state.preview_capture.lock() {
                        let _ = prev.start_preview(target);
                    }
                }
                cx.notify();
            }
        })
        .detach();

        let onboarding_open = !cfg.onboarding_completed;
        let debug_panel_visible = false;
        let prev_unmuted_volume = if cfg.replay_volume > 0 { cfg.replay_volume } else { 80 };
        let app_icon = Arc::new(gpui_kit::Image::from_bytes(
            gpui_kit::ImageFormat::Png,
            include_bytes!("../../assets/icon.png").to_vec(),
        ));

        let now = std::time::Instant::now();
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let view = Self {
            state: state.clone(),
            tokio_handle: tokio_handle.clone(),
            cfg,
            theme,
            active_tab: ActiveTab::Log,
            focus_handle,
            health: SystemHealthDto::default(),
            is_recording: false,
            is_replay_sync: false,
            rec_status: "IDLE".to_string(),
            rec_detail: String::new(),
            rep_status: "IDLE".to_string(),
            rep_detail: String::new(),
            match_clock: None,
            discord_muted: false,
            discord_auth_pending: false,
            discord_auth_dismissed: false,
            smooth_app: 0.0,
            smooth_mic: 0.0,
            logs: vec![format!(
                "[{}] 🎮 League Voice Recorder initialized (gpui-fast native UI).",
                app_backend::get_timestamp()
            )],
            autoscroll: true,
            pending_log_scroll: true,
            log_scroll_handle: ScrollHandle::new(),
            debug_panel_visible,
            telemetry: TelemetryDto {
                app_version: format!("v{}", updater::CURRENT_VERSION),
                ..Default::default()
            },
            recordings_sub_tab: RecordingsSubTab::Audio,
            recordings: Vec::new(),
            pov_recordings: Vec::new(),
            remote_cache: Vec::new(),
            cloud_role: "unknown".to_string(),
            cloud_test_status: String::new(),
            active_patch: String::new(),
            is_syncing_remote: false,
            is_downloading_all: false,
            uploading_ids: std::collections::HashSet::new(),
            uploading_pov_files: std::collections::HashSet::new(),
            downloading_ids: std::collections::HashSet::new(),
            deleting_remote_ids: std::collections::HashSet::new(),
            is_testing_cloud: false,
            is_checking_updates: false,
            app_icon,
            update_available: false,
            update_dismissed: false,
            update_latest_version: String::new(),
            update_download_url: None,
            update_status_msg: String::new(),
            update_progress: None,
            prev_unmuted_volume,
            replay_volume_slider,
            hud_opacity_slider,
            vp_volume_slider,
            cfg_folder_input,
            cfg_volume_input,
            cfg_cloud_url_input,
            cfg_cloud_key_input,
            lang_select,
            theme_select,
            mic_select,
            lang_codes,
            mic_devices,
            edit_modal_open: false,
            edit_filename: String::new(),
            edit_game_id: String::new(),
            edit_recorded_at: String::new(),
            edit_team_input,
            edit_patch_input,
            edit_notes_input,
            vp_modal_open: false,
            vp_filename: String::new(),
            vp_state: PlaybackStateDto::default(),
            onboarding_open,
            onboarding_step: 0,
            startup_at: now,
            tab_switch_at: now,
            has_switched_tab: false,
            first_frame_rendered: false,
        };
        view.spawn_animation_burst(650, cx);
        view.start_background_loops(window, cx);
        view
    }

    fn start_background_loops(&self, window: &mut Window, cx: &mut Context<Self>) {
        // 1. Defer audio preview, mics, recordings scan, patch, health, role, and update check until after UI first frame
        self.state.start_background_preview();
        let state_startup = self.state.clone();
        let tokio = self.tokio_handle.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (mics, local_recs, cached_remote, patch, health, role) = tokio
                .spawn(async move {
                    let (mics, local_recs, cached_remote, h) = app_backend::blocking(|| {
                        let m = AudioCaptureManager::get_available_microphones();
                        let r = app_backend::get_local_recordings_sync();
                        let c = app_backend::load_remote_cache_sync();
                        let h = app_backend::get_system_health_sync();
                        (m, r, c, h)
                    })
                    .await
                    .unwrap_or_default();
                    let p = LcuCredentials::fetch_current_patch().await;
                    let r = app_backend::cloud_get_role_async().await;
                    (mics, local_recs, cached_remote, p, h, r)
                })
                .await
                .unwrap_or_default();

            let _ = this.update_in(cx, |view, window, cx| {
                let mut all_mics = vec!["Default Microphone".to_string()];
                all_mics.extend(mics);
                view.mic_devices = all_mics;
                let labels: Vec<SharedString> = view.mic_devices.iter().map(|m| SharedString::from(m.clone())).collect();
                let idx = if view.cfg.mic_device_name == "default" || view.cfg.mic_device_name.is_empty() {
                    0
                } else {
                    view.mic_devices.iter().position(|m| m == &view.cfg.mic_device_name).unwrap_or(0)
                };
                view.mic_select.update(cx, |s, cx| {
                    s.set_items(SearchableVec::new(labels), window, cx);
                    s.set_selected_index(Some(IndexPath::default().row(idx)), window, cx);
                });
                if !patch.is_empty() {
                    view.active_patch = patch.clone();
                    if let Ok(mut lk) = state_startup.active_game_patch.lock() {
                        *lk = Some(patch);
                    }
                }
                view.health = health;
                view.cloud_role = role;
                view.remote_cache = cached_remote;
                view.recordings = app_backend::merge_recordings(local_recs, &view.remote_cache, &view.active_patch);
                view.pov_recordings = app_backend::get_pov_recordings_sync(&view.remote_cache);
                cx.notify();
            });

            cx.background_executor().timer(Duration::from_secs(5)).await;
            if let Ok(Ok(info)) = tokio
                .spawn(async move { app_backend::check_for_updates_async(state_startup).await })
                .await
            {
                let _ = this.update(cx, |view, cx| {
                    if info.available {
                        view.update_available = true;
                        view.update_latest_version = info.latest_version;
                        view.update_download_url = info.download_url;
                        cx.notify();
                    }
                });
            }
        })
        .detach();

        // 2. Fast 60 FPS UI ticker (16ms for silky VU meters & live state, 60ms when silent/idle)
        cx.spawn_in(window, async move |this, cx| {
            let mut tick_count: u64 = 0;
            loop {
                let is_animating = this
                    .read_with(cx, |v, _| {
                        v.is_recording
                            || v.is_replay_sync
                            || v.vp_modal_open
                            || v.smooth_app > 0.001
                            || v.smooth_mic > 0.001
                    })
                    .unwrap_or(false);
                let sleep_ms = if is_animating { 16 } else { 50 };
                cx.background_executor().timer(Duration::from_millis(sleep_ms)).await;
                tick_count = tick_count.wrapping_add(1);

                let ok = this.update_in(cx, |view, window, cx| {
                    let mut changed = false;

                    // Sync external volume & lock changes (e.g. from HUD overlay or hotkey)
                    let state_vol = view
                        .state
                        .replay_volume
                        .lock()
                        .map(|v| (*v * 100.0).round() as u32)
                        .unwrap_or(view.cfg.replay_volume);
                    if state_vol != view.cfg.replay_volume {
                        view.cfg.replay_volume = state_vol;
                        view.replay_volume_slider.update(cx, |s, cx| {
                            s.set_value(SliderValue::Single(state_vol as f32), window, cx);
                        });
                        view.vp_volume_slider.update(cx, |s, cx| {
                            s.set_value(SliderValue::Single(state_vol as f32), window, cx);
                        });
                        view.cfg_volume_input.update(cx, |s, cx| {
                            s.set_value(state_vol.to_string(), window, cx);
                        });
                        changed = true;
                    }
                    let state_locked = view.state.hud_locked.load(Ordering::SeqCst);
                    if state_locked != view.cfg.hud_locked {
                        view.cfg.hud_locked = state_locked;
                        changed = true;
                    }

                    // Drain logs
                    let new_logs = view.state.drain_logs();
                    if !new_logs.is_empty() {
                        for l in new_logs {
                            view.logs.push(l);
                        }
                        if view.logs.len() > 1500 {
                            let excess = view.logs.len() - 1500;
                            view.logs.drain(..excess);
                        }
                        if view.autoscroll {
                            view.pending_log_scroll = true;
                            view.log_scroll_handle.scroll_to_bottom();
                        }
                        changed = true;
                    }

                    // Sync recording/replay state
                    let rec_a = view.state.rec_active.load(Ordering::SeqCst);
                    let rep_a = view.state.rep_active.load(Ordering::SeqCst);
                    let rec_st = view.state.rec_status.lock().map(|s| s.clone()).unwrap_or_default();
                    let rep_st = view.state.rep_status.lock().map(|s| s.clone()).unwrap_or_default();
                    let clk = view.state.match_time.lock().ok().and_then(|c| c.clone());
                    let muted = view.state.discord_voice.is_muted();
                    let auth_pend = view.state.discord_voice.is_auth_prompt_pending();
                    let prog = view.state.update_progress.lock().ok().and_then(|p| p.clone());

                    if rec_a != view.is_recording
                        || rep_a != view.is_replay_sync
                        || rec_st.0 != view.rec_status
                        || rep_st.0 != view.rep_status
                        || clk != view.match_clock
                        || muted != view.discord_muted
                        || auth_pend != view.discord_auth_pending
                        || prog.as_ref().map(|p| (p.percentage, p.downloaded, p.status.as_str()))
                            != view.update_progress.as_ref().map(|p| (p.percentage, p.downloaded, p.status.as_str()))
                    {
                        if view.is_recording && !rec_a {
                            view.refresh_recordings(cx);
                        }
                        view.is_recording = rec_a;
                        view.is_replay_sync = rep_a;
                        view.rec_status = rec_st.0;
                        view.rec_detail = rec_st.1;
                        view.rep_status = rep_st.0;
                        view.rep_detail = rep_st.1;
                        view.match_clock = clk;
                        view.discord_muted = muted;
                        view.discord_auth_pending = auth_pend;
                        if !auth_pend {
                            view.discord_auth_dismissed = false;
                        }
                        changed = true;
                    }
                    view.update_progress = prog;

                    // 60 FPS Live VU meters (both preview when idle and live during recording/replay)
                    let (mic, app) = view.state.audio_levels.lock().map(|l| *l).unwrap_or((0.0, 0.0));
                    let target_app = scale_vu(app);
                    let target_mic = scale_vu(mic);
                    let next_app = if target_app > view.smooth_app {
                        view.smooth_app * 0.55 + target_app * 0.45
                    } else {
                        let decayed = view.smooth_app * 0.91;
                        if decayed < 0.0015 { 0.0 } else { decayed }
                    };
                    let next_mic = if target_mic > view.smooth_mic {
                        view.smooth_mic * 0.55 + target_mic * 0.45
                    } else {
                        let decayed = view.smooth_mic * 0.91;
                        if decayed < 0.0015 { 0.0 } else { decayed }
                    };
                    if (next_app - view.smooth_app).abs() > 0.001 || (next_mic - view.smooth_mic).abs() > 0.001 {
                        view.smooth_app = next_app;
                        view.smooth_mic = next_mic;
                        changed = true;
                    }

                    // Voice player modal polling
                    if view.vp_modal_open {
                        view.vp_state = app_backend::get_playback_state_sync(&view.state);
                        changed = true;
                    }

                    // Debug telemetry every ~1s when panel visible
                    let mod_div = if is_animating { 60 } else { 20 };
                    if view.debug_panel_visible && view.active_tab == ActiveTab::Log && tick_count % mod_div == 0 {
                        view.telemetry = app_backend::get_telemetry_sync(&view.state);
                        changed = true;
                    }

                    // Health check every ~5s
                    let health_div = if is_animating { 300 } else { 100 };
                    if tick_count % health_div == 0 {
                        let tokio_h = view.tokio_handle.clone();
                        let weak = cx.entity().downgrade();
                        cx.spawn(async move |_, cx| {
                            let h = tokio_h
                                .spawn(async move {
                                    app_backend::blocking(app_backend::get_system_health_sync)
                                        .await
                                        .unwrap_or_default()
                                })
                                .await
                                .unwrap_or_default();
                            let _ = weak.update(cx, |v, cx| {
                                v.health = h;
                                cx.notify();
                            });
                        })
                        .detach();
                    }

                    if changed {
                        cx.notify();
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn spawn_animation_burst(&self, duration_ms: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let start = std::time::Instant::now();
            let total = Duration::from_millis(duration_ms + 32);
            while start.elapsed() < total {
                cx.background_executor().timer(Duration::from_millis(12)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn set_language(&mut self, code: &str, cx: &mut Context<Self>) {
        i18n::set_language(code);
        self.cfg.language = code.to_string();
        let _ = self.cfg.save();
        cx.notify();
    }

    pub fn set_theme(&mut self, theme_name: &str, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.cfg.theme = theme_name.to_string();
        let _ = self.cfg.save();
        let is_dark = theme_name != "light";
        self.theme = HextechTheme::from_dark(is_dark);
        Theme::change(
            if is_dark { ThemeMode::Dark } else { ThemeMode::Light },
            window,
            cx,
        );
        cx.notify();
    }

    pub fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = if self.theme.is_dark { "light" } else { "dark" };
        self.set_theme(next, Some(window), cx);
    }

    pub fn rebuild_recordings_list(&mut self) {
        let local = app_backend::get_local_recordings_sync();
        self.recordings = app_backend::merge_recordings(local, &self.remote_cache, &self.active_patch);
        self.pov_recordings = app_backend::get_pov_recordings_sync(&self.remote_cache);
    }

    pub fn refresh_recordings(&mut self, cx: &mut Context<Self>) {
        self.rebuild_recordings_list();
        cx.notify();
    }

    pub fn sync_remote(&mut self, cx: &mut Context<Self>) {
        if self.is_syncing_remote {
            return;
        }
        self.is_syncing_remote = true;
        cx.notify();
        let st = self.state.clone();
        let tokio = self.tokio_handle.clone();
        cx.spawn(async move |this, cx| {
            let res = tokio
                .spawn(async move { app_backend::cloud_sync_recordings_async(st).await })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |view, cx| {
                view.is_syncing_remote = false;
                if let Ok(items) = res {
                    view.remote_cache = items;
                    view.rebuild_recordings_list();
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn refresh_microphones(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut mics = vec!["Default Microphone".to_string()];
        mics.extend(AudioCaptureManager::get_available_microphones());
        self.mic_devices = mics;
        let labels: Vec<SharedString> = self.mic_devices.iter().map(|m| SharedString::from(m.clone())).collect();
        let idx = if self.cfg.mic_device_name == "default" || self.cfg.mic_device_name.is_empty() {
            0
        } else {
            self.mic_devices.iter().position(|m| m == &self.cfg.mic_device_name).unwrap_or(0)
        };
        self.mic_select.update(cx, |s, cx| {
            s.set_items(SearchableVec::new(labels), window, cx);
            s.set_selected_index(Some(IndexPath::default().row(idx)), window, cx);
        });
        cx.notify();
    }

    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        if self.cfg.replay_volume > 0 {
            self.prev_unmuted_volume = self.cfg.replay_volume;
            self.cfg.replay_volume = 0;
        } else {
            self.cfg.replay_volume = self.prev_unmuted_volume.max(10);
        }
        self.state.set_replay_volume(self.cfg.replay_volume);
        cx.notify();
    }

    pub fn save_settings_from_inputs(&mut self, cx: &App) {
        self.cfg.record_folder = std::path::PathBuf::from(self.cfg_folder_input.read(cx).value().to_string());
        if let Ok(v) = self.cfg_volume_input.read(cx).value().parse::<u32>() {
            self.cfg.replay_volume = v.clamp(0, 200);
            self.state.set_replay_volume(self.cfg.replay_volume);
        }
        self.cfg.remote_server_url = self.cfg_cloud_url_input.read(cx).value().trim().to_string();
        let key = self.cfg_cloud_key_input.read(cx).value().trim().to_string();
        if !key.is_empty() {
            self.cfg.remote_api_key = key;
        }
        self.state.hud_locked.store(self.cfg.hud_locked, Ordering::SeqCst);
        self.state.hud_overlay_enabled.store(self.cfg.hud_overlay_enabled, Ordering::SeqCst);
        let _ = self.cfg.save();
    }

    fn custom_btn(bg: Hsla, hover: Hsla, _border: Hsla, fg: Hsla, cx: &App) -> ButtonCustomVariant {
        ButtonCustomVariant::new(cx)
            .color(bg)
            .hover(hover)
            .active(hover)
            .foreground(fg)
    }

    fn ui_btn(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        bg: Hsla,
        hover: Hsla,
        border: Hsla,
        fg: Hsla,
        bold: bool,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .text_size(px(11.0))
            .font_weight(if bold { FontWeight::BOLD } else { FontWeight::SEMIBOLD })
            .text_color(fg)
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(label.into())
    }

    fn ui_btn_small(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        t: HextechTheme,
    ) -> Stateful<Div> {
        let bg: Hsla = if t.is_dark { rgb(0x0F1A36).into() } else { t.bg_card_inner };
        let hover: Hsla = if t.is_dark { rgb(0x1E2A4A).into() } else { t.bg_hover };
        Self::ui_btn(id, label, bg, hover, t.border, t.text_main, false)
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let is_dark = t.is_dark;

        let discord_text = if self.health.discord_running {
            if self.discord_muted {
                format!("{} Muted", tr("health.discord"))
            } else {
                format!("{} {}", tr("health.discord"), tr("health.ready"))
            }
        } else {
            format!("{} {}", tr("health.discord"), tr("health.offline"))
        };

        let league_text = if self.health.league_running {
            format!("{} {}", tr("health.league"), tr("health.running"))
        } else {
            format!("{} {}", tr("health.league"), tr("health.client_offline"))
        };

        let discord_dot = if !self.health.discord_running {
            rgb(0x64748B)
        } else if self.discord_muted {
            rgb(0xEF4444)
        } else {
            rgb(0x10B981)
        };

        let league_dot = if self.health.league_running {
            rgb(0x10B981)
        } else {
            rgb(0x64748B)
        };

        div()
            .flex()
            .items_center()
            .justify_between()
            .w_full()
            .px(px(14.0))
            .py(px(10.0))
            .rounded(px(12.0))
            .bg(t.bg_card)
            .border_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        img(self.app_icon.clone())
                            .w(px(42.0))
                            .h(px(42.0))
                            .rounded(px(8.0)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(17.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if t.is_dark { rgb(0xC89B3C) } else { rgb(0x9E7324) })
                                    .child(tr("app.title")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(t.text_muted)
                                    .child(tr("app.subtitle")),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(8.0))
                    .bg(t.bg_card_inner)
                    .border_1()
                    .border_color(t.border_inner)
                    .when(self.update_available, |d| {
                        d.child(
                            Self::ui_btn(
                                "hdr-update-btn",
                                format!("🚀 Update {}", self.update_latest_version),
                                rgb(0x059669).into(),
                                rgb(0x047857).into(),
                                rgb(0x10B981).into(),
                                rgb(0xFFFFFF).into(),
                                true,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(url) = this.update_download_url.clone() {
                                    let st = this.state.clone();
                                    let tokio = this.tokio_handle.clone();
                                    tokio.spawn(async move {
                                        let _ = app_backend::apply_update_async(url, st).await;
                                    });
                                    cx.notify();
                                }
                            })),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .px(px(6.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .child(div().w(px(7.0)).h(px(7.0)).rounded(px(4.0)).bg(discord_dot))
                            .child(div().text_size(px(11.0)).font_weight(FontWeight::BOLD).text_color(t.text_main).child(discord_text)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .px(px(6.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .child(div().w(px(7.0)).h(px(7.0)).rounded(px(4.0)).bg(league_dot))
                            .child(div().text_size(px(11.0)).font_weight(FontWeight::BOLD).text_color(t.text_main).child(league_text)),
                    )
                    .child(
                        Self::ui_btn(
                            "theme-toggle-btn",
                            if is_dark { "🌙" } else { "☀️" },
                            if t.is_dark { rgb(0x0F1A36).into() } else { t.bg_card_inner },
                            if t.is_dark { rgb(0x1E2A4A).into() } else { t.bg_hover },
                            t.border,
                            rgb(0xFBBF24).into(),
                            false,
                        )
                        .px(px(8.0))
                        .text_size(px(12.0))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_theme(window, cx);
                        })),
                    )
                    .child(
                        Self::ui_btn(
                            "refresh-health-btn",
                            tr("health.refresh"),
                            if t.is_dark { rgb(0x0F1A36).into() } else { t.bg_card_inner },
                            if t.is_dark { rgb(0x1E2A4A).into() } else { t.bg_hover },
                            t.border,
                            t.text_main,
                            true,
                        )
                        .px(px(8.0))
                        .on_click(cx.listener(|this, _, _, cx| {
                            let tokio = this.tokio_handle.clone();
                            cx.spawn(async move |view, cx| {
                                let h = tokio
                                    .spawn(async move {
                                        app_backend::blocking(app_backend::get_system_health_sync)
                                            .await
                                            .unwrap_or_default()
                                    })
                                    .await
                                    .unwrap_or_default();
                                let _ = view.update(cx, |v, cx| {
                                    v.health = h;
                                    cx.notify();
                                });
                            })
                            .detach();
                        })),
                    ),
            )
    }

    fn render_action_cards(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let rec_btn_label = if self.is_recording {
            tr("record.stop_btn")
        } else {
            tr("record.start_btn")
        };
        let rep_btn_label = if self.is_replay_sync {
            tr("replay.stop_btn")
        } else {
            tr("replay.start_btn")
        };

        let rec_pill_text = if !self.is_recording {
            tr("record.status_idle")
        } else if self.rec_status == "RECORDING" {
            format!("● RECORDING {}", self.match_clock.clone().unwrap_or_default())
        } else if self.rec_status == "PAUSED" {
            "⏸ PAUSED".to_string()
        } else {
            "● LISTENING: Waiting for match...".to_string()
        };

        let rep_pill_text = if !self.is_replay_sync {
            tr("replay.status_idle")
        } else if self.rep_status == "SYNCING" {
            format!("● SYNCING {}", self.match_clock.clone().unwrap_or_default())
        } else if self.rep_status == "PAUSED" {
            "⏸ PAUSED".to_string()
        } else {
            "● LISTENING: Waiting for replay...".to_string()
        };

        let (rec_pill_fg, rec_pill_bg, rec_pill_border): (Hsla, Hsla, Hsla) = if !self.is_recording {
            (t.text_muted, t.bg_card_inner, t.border_inner)
        } else if self.rec_status == "RECORDING" {
            (rgb(0xF43F5E).into(), rgba(0xF43F5E1F).into(), rgba(0xF43F5E66).into())
        } else if self.rec_status == "PAUSED" {
            (rgb(0xFBBF24).into(), rgba(0xFBBF241F).into(), rgba(0xFBBF2466).into())
        } else if self.rec_status == "SAVING" || self.rec_status == "SAVED" {
            (rgb(0xC084FC).into(), rgba(0xC084FC1F).into(), rgba(0xC084FC66).into())
        } else {
            (rgb(0x0AC8B9).into(), rgba(0x0AC8B91F).into(), rgba(0x0AC8B966).into())
        };

        let (rep_pill_fg, rep_pill_bg, rep_pill_border): (Hsla, Hsla, Hsla) = if !self.is_replay_sync {
            (t.text_muted, t.bg_card_inner, t.border_inner)
        } else if self.rep_status == "PAUSED" {
            (rgb(0xFBBF24).into(), rgba(0xFBBF241F).into(), rgba(0xFBBF2466).into())
        } else if self.rep_status == "SYNCING" {
            (rgb(0x38BDF8).into(), rgba(0x38BDF81F).into(), rgba(0x38BDF866).into())
        } else {
            (rgb(0x0AC8B9).into(), rgba(0x0AC8B91F).into(), rgba(0x0AC8B966).into())
        };

        let app_frac = self.smooth_app.clamp(0.0, 1.0);
        let mic_frac = if self.discord_muted { 1.0 } else { self.smooth_mic.clamp(0.0, 1.0) };

        div()
            .flex()
            .gap(px(12.0))
            .w_full()
            // Card 1: Scrim Recorder (1:1 ui/index.html)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .w_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(12.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_size(px(13.0)).font_weight(FontWeight::BOLD).text_color(t.red_text).child(tr("record.title")))
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .bg(rec_pill_bg)
                                    .border_1()
                                    .border_color(rec_pill_border)
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rec_pill_fg)
                                    .child(rec_pill_text),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-rec-toggle")
                            .w_full()
                            .h(px(42.0))
                            .rounded(px(8.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .cursor_pointer()
                            .bg(if self.is_recording { rgb(0x475569).into() } else { t.red_btn })
                            .border_1()
                            .border_color(if self.is_recording { rgb(0x64748B).into() } else { t.red_text })
                            .hover(|s| s.bg(if self.is_recording { rgb(0x334155).into() } else { t.red_hover }))
                            .child(rec_btn_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.is_recording {
                                    this.state.stop_recording();
                                } else {
                                    this.state.start_recording();
                                }
                                this.is_recording = this.state.rec_active.load(std::sync::atomic::Ordering::SeqCst);
                                this.is_replay_sync = this.state.rep_active.load(std::sync::atomic::Ordering::SeqCst);
                                cx.notify();
                            })),
                    )
                    .child({
                        let mode = self.cfg.recording_mode.clone();
                        let modes: [(&str, &str, &str); 3] = [
                            ("rec-mode-voice", "voice_only", "🎙️ Voice Only"),
                            ("rec-mode-screen", "screen_only", "🎥 Screen Only"),
                            ("rec-mode-both", "both", "🎬 Both"),
                        ];
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .p(px(3.0))
                            .rounded(px(8.0))
                            .bg(t.bg_card_inner)
                            .border_1()
                            .border_color(t.border_inner)
                            .children(modes.into_iter().map(|(id, val, label)| {
                                let active = mode == val;
                                div()
                                    .id(id)
                                    .flex_1()
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.0))
                                    .font_weight(if active { FontWeight::BOLD } else { FontWeight::MEDIUM })
                                    .text_color(if active { rgb(0xFFFFFF).into() } else { t.text_muted })
                                    .bg(if active { t.red_btn } else { gpui_kit::transparent_black() })
                                    .cursor_pointer()
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.cfg.recording_mode = val.to_string();
                                        let _ = this.cfg.save();
                                        cx.notify();
                                    }))
                            }))
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(8.0))
                            .bg(t.bg_card_inner)
                            .border_1()
                            .border_color(t.border_inner)
                            .child(div().flex_shrink_0().text_size(px(11.0)).text_color(t.text_muted).whitespace_nowrap().child(tr("record.mic_input")))
                            .child(div().flex_1().min_w_0().child(Select::new(&self.mic_select)))
                            .child(
                                Self::ui_btn_small("btn-refresh-mics-quick", "🔄", t)
                                    .px(px(6.0))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.refresh_microphones(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .p(px(8.0))
                            .rounded(px(8.0))
                            .bg(t.bg_card_inner)
                            .border_1()
                            .border_color(t.border_inner)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(div().w(px(95.0)).text_size(px(11.0)).text_color(t.text_muted).child(tr("record.app_sound")))
                                    .child(
                                        div()
                                            .flex_1()
                                            .h(px(7.0))
                                            .rounded(px(4.0))
                                            .bg(t.bg_input)
                                            .overflow_hidden()
                                            .child(div().h_full().w(gpui_kit::relative(app_frac)).rounded(px(4.0)).bg(t.teal_accent)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .w(px(95.0))
                                            .text_size(px(11.0))
                                            .text_color(if self.discord_muted { rgb(0xEF4444).into() } else { t.text_muted })
                                            .child(if self.discord_muted { "🔇 Mic (Muted):".to_string() } else { tr("record.microphone") }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .h(px(7.0))
                                            .rounded(px(4.0))
                                            .bg(t.bg_input)
                                            .overflow_hidden()
                                            .child(div().h_full().w(gpui_kit::relative(mic_frac)).rounded(px(4.0)).bg(if self.discord_muted { rgb(0xEF4444) } else { rgb(0x38BDF8) })),
                                    ),
                            ),
                    )
                    .child(div().text_size(px(11.0)).text_color(t.text_muted).child("🎯 Auto-detects match clock & pauses with sample accuracy")),
            )
            // Card 2: Replay Auto-Sync (1:1 ui/index.html)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .w_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(12.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_size(px(13.0)).font_weight(FontWeight::BOLD).text_color(t.teal_accent).child(tr("replay.title")))
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .bg(rep_pill_bg)
                                    .border_1()
                                    .border_color(rep_pill_border)
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rep_pill_fg)
                                    .child(rep_pill_text),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-rep-toggle")
                            .w_full()
                            .h(px(42.0))
                            .rounded(px(8.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .cursor_pointer()
                            .bg(if self.is_replay_sync { rgb(0x475569).into() } else { t.blue_btn })
                            .border_1()
                            .border_color(if self.is_replay_sync { rgb(0x64748B).into() } else { t.cyan_text })
                            .hover(|s| s.bg(if self.is_replay_sync { rgb(0x334155).into() } else { t.blue_hover }))
                            .child(rep_btn_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.is_replay_sync {
                                    this.state.stop_replay();
                                } else {
                                    this.state.start_replay();
                                }
                                this.is_recording = this.state.rec_active.load(std::sync::atomic::Ordering::SeqCst);
                                this.is_replay_sync = this.state.rep_active.load(std::sync::atomic::Ordering::SeqCst);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .bg(t.bg_card_inner)
                            .border_1()
                            .border_color(t.border_inner)
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(tr("replay.volume")))
                            .child(div().flex_1().child(Slider::new(&self.replay_volume_slider)))
                            .child(
                                div()
                                    .w(px(38.0))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.text_main)
                                    .child(format!("{}%", self.cfg.replay_volume)),
                            )
                            .child(
                                Self::ui_btn_small(
                                    "btn-quick-mute",
                                    if self.cfg.replay_volume == 0 { "🔇" } else { "🔊" },
                                    t,
                                )
                                .px(px(8.0))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_mute(cx);
                                })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .p(px(8.0))
                            .rounded(px(8.0))
                            .bg(t.bg_card_inner)
                            .border_1()
                            .border_color(t.border_inner)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(tr("settings.replay_api_title")))
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(2.0))
                                            .rounded(px(999.0))
                                            .bg(if self.health.replay_api_enabled { rgba(0x10B9811F) } else { rgba(0xF59E0B1F) })
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(if self.health.replay_api_enabled { t.green_text } else { t.amber_text })
                                            .child(if self.health.replay_api_enabled { "● Enabled ✓" } else { "● Disabled" }),
                                    ),
                            )
                            .when(!self.health.replay_api_enabled, |d| {
                                d.child(
                                    Self::ui_btn(
                                        "btn-fix-replay-api",
                                        tr("settings.enable_replay_api_btn"),
                                        t.blue_btn,
                                        t.blue_hover,
                                        t.cyan_text,
                                        rgb(0xFFFFFF).into(),
                                        true,
                                    )
                                    .py(px(2.0))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let _ = app_backend::enable_replay_api_sync(&this.state);
                                        this.health.replay_api_enabled = true;
                                        cx.notify();
                                    })),
                                )
                            }),
                    )
                    .child(div().text_size(px(11.0)).text_color(t.text_muted).child(tr("replay.hotkey_hint"))),
            )
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let tab_btn = |id: &'static str, label: String, tab: ActiveTab, cx: &mut Context<Self>| {
            let active = self.active_tab == tab;
            div()
                .id(id)
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .py(px(7.0))
                .px(px(12.0))
                .rounded(px(6.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::BOLD)
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(t.bg_card_inner)
                        .border_1()
                        .border_color(t.border_inner)
                        .text_color(if t.is_dark { rgb(0xC89B3C) } else { rgb(0x9E7324) })
                })
                .when(!active, |d| {
                    d.text_color(t.text_muted)
                        .hover(|s| s.text_color(t.text_main).bg(rgba(0xFFFFFF08)))
                })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.active_tab != tab {
                        this.active_tab = tab;
                        this.has_switched_tab = true;
                        this.tab_switch_at = std::time::Instant::now();
                        this.spawn_animation_burst(360, cx);
                        if tab == ActiveTab::Log && this.autoscroll {
                            this.pending_log_scroll = true;
                            this.log_scroll_handle.scroll_to_bottom();
                        }
                        if tab == ActiveTab::Recordings {
                            let tokio = this.tokio_handle.clone();
                            cx.spawn(async move |view, cx| {
                                let local = tokio
                                    .spawn(async move {
                                        app_backend::blocking(app_backend::get_local_recordings_sync)
                                            .await
                                            .unwrap_or_default()
                                    })
                                    .await
                                    .unwrap_or_default();
                                let _ = view.update(cx, |v, cx| {
                                    v.recordings = app_backend::merge_recordings(local, &v.remote_cache, &v.active_patch);
                                    v.pov_recordings = app_backend::get_pov_recordings_sync(&v.remote_cache);
                                    cx.notify();
                                });
                            })
                            .detach();
                        }
                        cx.notify();
                    }
                }))
        };

        div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(4.0))
            .p(px(3.0))
            .rounded(px(8.0))
            .bg(t.bg_card)
            .border_1()
            .border_color(t.border)
            .child(tab_btn("tab-log", tr("tabs.log"), ActiveTab::Log, cx))
            .child(tab_btn("tab-recordings", tr("tabs.recordings"), ActiveTab::Recordings, cx))
            .child(tab_btn("tab-settings", tr("tabs.settings"), ActiveTab::Settings, cx))
    }

    fn render_log_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_log_scroll && self.autoscroll {
            self.pending_log_scroll = false;
            self.log_scroll_handle.scroll_to_bottom();
        }
        let t = self.theme;
        let dbg = &self.telemetry;

        let dbg_row = |label: &'static str, val: String, col: Hsla| {
            div()
                .flex()
                .justify_between()
                .text_size(px(11.0))
                .child(div().text_color(t.text_muted).child(label))
                .child(div().font_weight(FontWeight::BOLD).text_color(col).child(val))
        };

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(10.0))
            .rounded(px(12.0))
            .bg(t.bg_card)
            .border_1()
            .border_color(t.border)
            .overflow_hidden()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap(px(8.0))
                    .overflow_hidden()
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .rounded(px(8.0))
                            .bg(t.bg_terminal)
                            .border_1()
                            .border_color(t.border_inner)
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("log-scroll-box")
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .p(px(10.0))
                                    .pr(px(14.0))
                                    .track_scroll(&self.log_scroll_handle)
                                    .overflow_y_scroll()
                                    .font_family("Consolas")
                                    .text_size(px(12.0))
                                    .text_color(t.text_main)
                                    .children(self.logs.iter().map(|line| {
                                        div().py(px(1.0)).child(line.clone())
                                    })),
                            )
                            .vertical_scrollbar(&self.log_scroll_handle),
                    )
                    .when(self.debug_panel_visible, |d| {
                        d.child(
                            div()
                                .id("debug-panel-scroll")
                                .w(px(350.0))
                                .p(px(10.0))
                                .rounded(px(8.0))
                                .bg(t.bg_card_inner)
                                .border_1()
                                .border_color(t.border_inner)
                                .overflow_y_scrollbar()
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(t.teal_accent)
                                        .child("🔬 Telemetry & Debug Panel"),
                                )
                                .child(
                                    div()
                                        .p(px(8.0))
                                        .rounded(px(8.0))
                                        .bg(t.bg_card)
                                        .border_1()
                                        .border_color(t.border_inner)
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.0))
                                        .child(div().text_size(px(11.0)).font_weight(FontWeight::BOLD).text_color(t.cyan_text).child("🎮 Match & Recorder Engine"))
                                        .child(dbg_row("Match State:", dbg.match_state.clone(), t.text_main))
                                        .child(dbg_row("Game Time:", dbg.game_time.clone(), t.teal_accent))
                                        .child(dbg_row("Base Time:", dbg.base_time.clone(), t.text_main))
                                        .child(dbg_row("Match Game ID:", dbg.game_id.clone(), t.text_main))
                                        .child(dbg_row("Game Patch:", dbg.game_patch.clone(), t.text_main))
                                        .child(dbg_row("Playing Champion:", dbg.active_champion.clone(), t.amber_text)),
                                )
                                .child(
                                    div()
                                        .p(px(8.0))
                                        .rounded(px(8.0))
                                        .bg(t.bg_card)
                                        .border_1()
                                        .border_color(t.border_inner)
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.0))
                                        .child(div().text_size(px(11.0)).font_weight(FontWeight::BOLD).text_color(t.amber_text).child("🎬 Replay Sync Engine"))
                                        .child(dbg_row("Active Replay:", dbg.replay_file.clone(), t.text_main))
                                        .child(dbg_row("Replay Time:", dbg.replay_time.clone(), t.amber_text))
                                        .child(dbg_row("Player Time:", dbg.player_time.clone(), t.text_main))
                                        .child(dbg_row("Sync Drift:", dbg.replay_drift.clone(), t.text_main))
                                        .child(dbg_row("Playback Speed:", dbg.replay_speed.clone(), t.text_main))
                                        .child(dbg_row("Matched Audio:", dbg.replay_audio.clone(), t.text_main)),
                                )
                                .child(
                                    div()
                                        .p(px(8.0))
                                        .rounded(px(8.0))
                                        .bg(t.bg_card)
                                        .border_1()
                                        .border_color(t.border_inner)
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.0))
                                        .child(div().text_size(px(11.0)).font_weight(FontWeight::BOLD).text_color(t.green_text).child("📊 System & Process Stats"))
                                        .child(dbg_row("RAM Usage:", dbg.ram_usage.clone(), t.text_main))
                                        .child(dbg_row("CPU Usage:", dbg.cpu_usage.clone(), t.text_main))
                                        .child(dbg_row("App Version:", dbg.app_version.clone(), t.cyan_text)),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                Checkbox::new("chk-autoscroll")
                                    .checked(self.autoscroll)
                                    .label(tr("log.autoscroll"))
                                    .on_click(cx.listener(|this, checked, _, cx| {
                                        this.autoscroll = *checked;
                                        if this.autoscroll {
                                            this.pending_log_scroll = true;
                                            this.log_scroll_handle.scroll_to_bottom();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("chk-debug")
                                    .checked(self.debug_panel_visible)
                                    .label(tr("log.show_debug"))
                                    .on_click(cx.listener(|this, checked, _, cx| {
                                        this.debug_panel_visible = *checked;
                                        this.cfg.show_debug_panel = *checked;
                                        let _ = this.cfg.save();
                                        if *checked {
                                            this.telemetry = app_backend::get_telemetry_sync(&this.state);
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Self::ui_btn_small("btn-copy-log", tr("log.copy"), t)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(this.logs.join("\n")));
                                    })),
                            )
                            .child(
                                Self::ui_btn_small("btn-clear-log", tr("log.clear"), t)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.logs.clear();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }

    fn render_recordings_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let local_count = self.recordings.iter().filter(|r| r.is_local).count();
        let remote_count = self.recordings.iter().filter(|r| r.is_remote).count();
        let missing_count = self.recordings.iter().filter(|r| !r.is_local && r.is_remote).count();
        let cloud_configured = !self.cfg.remote_server_url.is_empty() && !self.cfg.remote_api_key.is_empty();
        let can_upload = !cloud_configured || self.cloud_role == "admin" || self.cloud_role == "upload" || self.cloud_role == "unknown";
        let is_admin = self.cloud_role == "admin";
        let is_pov_tab = self.recordings_sub_tab == RecordingsSubTab::Pov;
        let pov_count = self.pov_recordings.len();

        let summary = if is_pov_tab {
            let ready_count = self.pov_recordings.iter().filter(|p| p.has_remote_mp3 && !p.pov_uploaded).count();
            if cloud_configured {
                format!("{} POV recording(s) ({} matched with server MP3)", pov_count, ready_count)
            } else {
                format!("{} POV recording(s)", pov_count)
            }
        } else if cloud_configured {
            format!("{} local, {} remote scrim(s)", local_count, remote_count)
        } else {
            format!("{} local scrim(s)", local_count)
        };

        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(12.0))
            .bg(t.bg_card)
            .border_1()
            .border_color(t.border)
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("subtab-recs-audio")
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::BOLD)
                            .cursor_pointer()
                            .bg(if !is_pov_tab { t.teal_accent } else { t.bg_card_inner })
                            .text_color(if !is_pov_tab { rgb(0x0F172A).into() } else { t.text_muted })
                            .border_1()
                            .border_color(if !is_pov_tab { t.teal_accent } else { t.border_inner })
                            .child(format!("🎵 Voice Recordings ({})", self.recordings.len()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.recordings_sub_tab = RecordingsSubTab::Audio;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("subtab-recs-pov")
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::BOLD)
                            .cursor_pointer()
                            .bg(if is_pov_tab { t.teal_accent } else { t.bg_card_inner })
                            .text_color(if is_pov_tab { rgb(0x0F172A).into() } else { t.text_muted })
                            .border_1()
                            .border_color(if is_pov_tab { t.teal_accent } else { t.border_inner })
                            .child(format!("🎬 POV Recordings ({})", pov_count))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.recordings_sub_tab = RecordingsSubTab::Pov;
                                this.rebuild_recordings_list();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(12.0)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child(summary))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when(!is_pov_tab && missing_count > 0, |d| {
                                let busy = self.is_downloading_all;
                                d.child(
                                    Self::ui_btn(
                                        "btn-dl-missing",
                                        if busy {
                                            tr("recordings.downloading")
                                        } else {
                                            format!("⬇ Download All Missing ({})", missing_count)
                                        },
                                        rgb(0x059669).into(),
                                        rgb(0x047857).into(),
                                        rgb(0x10B981).into(),
                                        rgb(0xFFFFFF).into(),
                                        true,
                                    )
                                    .when(busy, |b| b.opacity(0.65))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.is_downloading_all {
                                            return;
                                        }
                                        this.is_downloading_all = true;
                                        cx.notify();
                                        let st = this.state.clone();
                                        let tokio = this.tokio_handle.clone();
                                        cx.spawn(async move |view, cx| {
                                            let _ = tokio.spawn(async move { app_backend::cloud_download_all_async(st).await }).await;
                                            let _ = view.update(cx, |v, cx| {
                                                v.is_downloading_all = false;
                                                v.refresh_recordings(cx);
                                            });
                                        }).detach();
                                    })),
                                )
                            })
                            .when(cloud_configured, |d| {
                                let busy = self.is_syncing_remote;
                                d.child(
                                    Self::ui_btn(
                                        "btn-sync-remote",
                                        if busy { tr("recordings.syncing") } else { tr("recordings.sync_remote") },
                                        t.indigo_btn,
                                        t.indigo_hover,
                                        rgb(0x818CF8).into(),
                                        rgb(0xFFFFFF).into(),
                                        true,
                                    )
                                    .when(busy, |b| b.opacity(0.65))
                                    .on_click(cx.listener(|this, _, _, cx| this.sync_remote(cx))),
                                )
                            })
                            .child(
                                Self::ui_btn(
                                    "btn-open-folder",
                                    tr("recordings.open_folder"),
                                    rgb(0x0284C7).into(),
                                    rgb(0x0369A1).into(),
                                    rgb(0x38BDF8).into(),
                                    rgb(0xFFFFFF).into(),
                                    true,
                                )
                                .on_click(cx.listener(move |this, _, _, _| {
                                    let target_dir = if is_pov_tab {
                                        let p = this.cfg.record_folder.join("pov_record");
                                        let _ = std::fs::create_dir_all(&p);
                                        p
                                    } else {
                                        this.cfg.record_folder.clone()
                                    };
                                    let _ = std::process::Command::new("explorer").arg(target_dir).spawn();
                                })),
                            )
                            .child(
                                Self::ui_btn_small("btn-refresh-recs", tr("recordings.refresh"), t)
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh_recordings(cx))),
                            ),
                    ),
            )
            .child(if is_pov_tab {
                self.render_pov_recordings_list(cloud_configured, cx).into_any_element()
            } else {
                div()
                    .id("recordings-scroll")
                    .flex_1()
                    .overflow_y_scrollbar()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .when(self.recordings.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_1()
                                .flex()
                                .items_center()
                                .justify_center()
                                .py(px(40.0))
                                .text_size(px(13.0))
                                .text_color(t.text_muted)
                                .child(tr("recordings.empty")),
                        )
                    })
                    .children(self.recordings.iter().enumerate().map(|(idx, rec)| {
                        let fname = rec.filename.clone();
                        let gid = rec.game_id.clone();
                        let is_synced = rec.cloud_status == "synced";

                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px(px(12.0))
                            .py(px(9.0))
                            .rounded(px(8.0))
                            .bg(t.bg_card_inner)
                            .border_1()
                            .border_color(t.border_inner)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(if rec.is_local { t.text_main } else { t.cyan_text })
                                                    .child(format!("{} {}", if rec.is_local { "🎵" } else { "☁️" }, rec.filename)),
                                            )
                                            .when(!is_synced, |d| {
                                                d.child(
                                                    div()
                                                        .px(px(6.0))
                                                        .py(px(1.0))
                                                        .rounded(px(4.0))
                                                        .bg(rgba(0x38BDF81F))
                                                        .border_1()
                                                        .border_color(rgba(0x38BDF84D))
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(t.cyan_text)
                                                        .child(if rec.is_local { "[Local]" } else { "[Remote]" }),
                                                )
                                            })
                                            .when(rec.is_local && is_synced, |d| {
                                                d.child(
                                                    div()
                                                        .px(px(6.0))
                                                        .py(px(1.0))
                                                        .rounded(px(4.0))
                                                        .bg(rgba(0x10B9811F))
                                                        .border_1()
                                                        .border_color(rgba(0x10B9814D))
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(t.green_text)
                                                        .child("[Synced]"),
                                                )
                                            })
                                            .when(!rec.team_tag.is_empty(), |d| {
                                                d.child(
                                                    div()
                                                        .px(px(6.0))
                                                        .py(px(1.0))
                                                        .rounded(px(4.0))
                                                        .bg(rgba(0x38BDF81F))
                                                        .border_1()
                                                        .border_color(rgba(0x38BDF84D))
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(t.cyan_text)
                                                        .child(format!("• vs {}", rec.team_tag)),
                                                )
                                            })
                                            .when(!rec.game_patch.is_empty(), |d| {
                                                d.child(
                                                    div()
                                                        .px(px(6.0))
                                                        .py(px(1.0))
                                                        .rounded(px(4.0))
                                                        .bg(if rec.is_outdated { rgba(0xEF444433) } else { rgba(0x10B9811F) })
                                                        .border_1()
                                                        .border_color(if rec.is_outdated { rgb(0xEF4444).into() } else { rgba(0x10B9814D) })
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(if rec.is_outdated { t.red_text } else { t.green_text })
                                                        .child(if rec.is_outdated {
                                                            format!("⚠️ Patch {} (Outdated)", rec.game_patch)
                                                        } else {
                                                            format!("Patch {}", rec.game_patch)
                                                        }),
                                                )
                                            }),
                                    )
                                    .child(div().text_size(px(11.0)).text_color(t.text_muted).child(rec.meta_line.clone())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when(rec.is_local && can_upload, |d| {
                                        let r_idx = idx;
                                        d.child(
                                            Self::ui_btn(
                                                ("rec-details", idx),
                                                "📝 Details",
                                                t.blue_btn,
                                                t.blue_hover,
                                                rgb(0x38BDF8).into(),
                                                rgb(0xFFFFFF).into(),
                                                true,
                                            )
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if let Some(item) = this.recordings.get(r_idx).cloned() {
                                                    this.edit_filename = item.filename;
                                                    this.edit_game_id = item.game_id;
                                                    this.edit_recorded_at = item.recorded_at;
                                                    this.edit_team_input.update(cx, |s, cx| s.set_value(item.team_tag, window, cx));
                                                    this.edit_patch_input.update(cx, |s, cx| s.set_value(item.game_patch, window, cx));
                                                    this.edit_notes_input.update(cx, |s, cx| s.set_value(item.notes, window, cx));
                                                    this.edit_modal_open = true;
                                                    cx.notify();
                                                }
                                            })),
                                        )
                                    })
                                    .when(rec.is_local && can_upload && !is_synced && cloud_configured, |d| {
                                        let g = gid.clone();
                                        let busy = self.uploading_ids.contains(&gid);
                                        d.child(
                                            Self::ui_btn(
                                                ("rec-upload", idx),
                                                if busy { tr("recordings.uploading") } else { tr("recordings.upload") },
                                                t.indigo_btn,
                                                t.indigo_hover,
                                                rgb(0x818CF8).into(),
                                                rgb(0xFFFFFF).into(),
                                                true,
                                            )
                                            .when(busy, |b| b.opacity(0.65))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if this.uploading_ids.contains(&g) {
                                                    return;
                                                }
                                                this.uploading_ids.insert(g.clone());
                                                cx.notify();
                                                let st = this.state.clone();
                                                let tokio = this.tokio_handle.clone();
                                                let g2 = g.clone();
                                                let g3 = g.clone();
                                                cx.spawn(async move |view, cx| {
                                                    let _ = tokio.spawn(async move { app_backend::cloud_upload_recording_async(g2, st).await }).await;
                                                    let _ = view.update(cx, |v, cx| {
                                                        v.uploading_ids.remove(&g3);
                                                        v.sync_remote(cx);
                                                    });
                                                }).detach();
                                            })),
                                        )
                                    })
                                    .when(rec.is_local, |d| {
                                        let f = fname.clone();
                                        d.child(
                                            Self::ui_btn_small(("rec-play", idx), "▶ Play", t)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Ok(ps) = app_backend::play_recording_sync(&f, &this.state) {
                                                        this.vp_filename = f.clone();
                                                        this.vp_state = ps;
                                                        this.vp_modal_open = true;
                                                        cx.notify();
                                                    }
                                                })),
                                        )
                                    })
                                    .when(!rec.is_local && rec.is_remote, |d| {
                                        let g = gid.clone();
                                        let busy = self.downloading_ids.contains(&gid);
                                        d.child(
                                            Self::ui_btn(
                                                ("rec-dl", idx),
                                                if busy { tr("recordings.downloading") } else { tr("recordings.download") },
                                                rgb(0x0284C7).into(),
                                                rgb(0x0369A1).into(),
                                                rgb(0x38BDF8).into(),
                                                rgb(0xFFFFFF).into(),
                                                true,
                                            )
                                            .when(busy, |b| b.opacity(0.65))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if this.downloading_ids.contains(&g) {
                                                    return;
                                                }
                                                this.downloading_ids.insert(g.clone());
                                                cx.notify();
                                                let st = this.state.clone();
                                                let tokio = this.tokio_handle.clone();
                                                let g2 = g.clone();
                                                let g3 = g.clone();
                                                cx.spawn(async move |view, cx| {
                                                    let _ = tokio.spawn(async move { app_backend::cloud_download_recording_async(g2, st).await }).await;
                                                    let _ = view.update(cx, |v, cx| {
                                                        v.downloading_ids.remove(&g3);
                                                        v.refresh_recordings(cx);
                                                    });
                                                }).detach();
                                            })),
                                        )
                                    })
                                    .when(is_admin && rec.is_remote, |d| {
                                        let g = gid.clone();
                                        let busy = self.deleting_remote_ids.contains(&gid);
                                        d.child(
                                            Self::ui_btn(
                                                ("rec-del-remote", idx),
                                                if busy { tr("recordings.deleting") } else { tr("recordings.delete_remote") },
                                                t.red_btn,
                                                t.red_hover,
                                                t.red_text,
                                                rgb(0xFFFFFF).into(),
                                                true,
                                            )
                                            .when(busy, |b| b.opacity(0.65))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if this.deleting_remote_ids.contains(&g) {
                                                    return;
                                                }
                                                this.deleting_remote_ids.insert(g.clone());
                                                cx.notify();
                                                let st = this.state.clone();
                                                let tokio = this.tokio_handle.clone();
                                                let g2 = g.clone();
                                                let g3 = g.clone();
                                                cx.spawn(async move |view, cx| {
                                                    let _ = tokio.spawn(async move { app_backend::cloud_delete_recording_async(g2, st).await }).await;
                                                    let _ = view.update(cx, |v, cx| {
                                                        v.deleting_remote_ids.remove(&g3);
                                                        v.sync_remote(cx);
                                                    });
                                                }).detach();
                                            })),
                                        )
                                    })
                                    .when(rec.is_local, |d| {
                                        let f = fname.clone();
                                        d.child(
                                            Self::ui_btn(
                                                ("rec-del-local", idx),
                                                "🗑 Delete Local",
                                                rgba(0xEF44441F).into(),
                                                rgba(0xEF444440).into(),
                                                rgba(0xEF444459).into(),
                                                t.red_text,
                                                false,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let _ = app_backend::delete_recording_sync(&f, &this.state);
                                                this.refresh_recordings(cx);
                                            })),
                                        )
                                    }),
                            )
                    }))
                    .into_any_element()
            })
    }

    fn render_pov_recordings_list(&self, cloud_configured: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        div()
            .id("pov-recordings-scroll")
            .flex_1()
            .overflow_y_scrollbar()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .when(self.pov_recordings.is_empty(), |d| {
                d.child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .py(px(40.0))
                        .text_size(px(13.0))
                        .text_color(t.text_muted)
                        .child("No POV screen recordings found in pov_record/ yet."),
                )
            })
            .children(self.pov_recordings.iter().enumerate().map(|(idx, pov)| {
                let fname = pov.filename.clone();
                let fpath = pov.file_path.clone();
                let gid = pov.game_id.clone();
                let champ = pov.champion.clone();
                let is_uploading = self.uploading_pov_files.contains(&fname);
                let can_upload_pov = cloud_configured
                    && pov.has_remote_mp3
                    && !gid.is_empty()
                    && !champ.is_empty()
                    && !is_uploading;

                let (badge_bg, badge_border, badge_fg, badge_text) = if pov.pov_uploaded {
                    (
                        rgba(0x10B9811F),
                        rgba(0x10B9814D),
                        t.green_text,
                        "[POV Uploaded ✓]",
                    )
                } else if pov.has_remote_mp3 {
                    (
                        rgba(0x38BDF81F),
                        rgba(0x38BDF84D),
                        t.cyan_text,
                        "[Server MP3 Found • Ready]",
                    )
                } else {
                    (
                        rgba(0x94A3B81F),
                        rgba(0x94A3B840),
                        t.text_muted,
                        "[Waiting for Server MP3]",
                    )
                };

                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(8.0))
                    .bg(t.bg_card_inner)
                    .border_1()
                    .border_color(t.border_inner)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(t.text_main)
                                            .child(format!("🎬 {}", fname)),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(rgba(0x6366F11F))
                                            .border_1()
                                            .border_color(rgba(0x6366F14D))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(0xA5B4FC))
                                            .child(format!("Game #{}", gid)),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(rgba(0xF59E0B1F))
                                            .border_1()
                                            .border_color(rgba(0xF59E0B4D))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(t.amber_text)
                                            .child(format!("⚔️ {}", champ)),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(badge_bg)
                                            .border_1()
                                            .border_color(badge_border)
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(badge_fg)
                                            .child(badge_text),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(t.text_muted)
                                    .child(format!("{} • {}", pov.size_str, pov.date_str)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child({
                                let p = fpath.clone();
                                Self::ui_btn(
                                    ("pov-watch", idx),
                                    "▶ Watch",
                                    rgba(0x0284C726).into(),
                                    rgba(0x0284C745).into(),
                                    rgba(0x38BDF859).into(),
                                    t.cyan_text,
                                    false,
                                )
                                .on_click(cx.listener(move |_, _, _, _| {
                                    let _ = std::process::Command::new("cmd")
                                        .args(["/C", "start", "", &p.to_string_lossy()])
                                        .spawn();
                                }))
                            })
                            .when(cloud_configured && !(pov.pov_uploaded && pov.has_remote_mp3), |d| {
                                let fname_u = fname.clone();
                                let gid_u = gid.clone();
                                let champ_u = champ.clone();
                                let p_u = fpath.clone();
                                d.child(
                                    Self::ui_btn(
                                        ("pov-upload", idx),
                                        if is_uploading {
                                            "⏳ Uploading...".to_string()
                                        } else if pov.has_remote_mp3 {
                                            "⬆ Upload POV".to_string()
                                        } else {
                                            "⏳ Need Server MP3".to_string()
                                        },
                                        if can_upload_pov { t.indigo_btn } else { t.bg_card },
                                        if can_upload_pov { t.indigo_hover } else { t.bg_card },
                                        if can_upload_pov { rgb(0x818CF8).into() } else { t.border_inner },
                                        if can_upload_pov { rgb(0xFFFFFF).into() } else { t.text_muted },
                                        can_upload_pov,
                                    )
                                    .when(!can_upload_pov, |b| b.opacity(0.55))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !can_upload_pov {
                                            return;
                                        }
                                        this.uploading_pov_files.insert(fname_u.clone());
                                        cx.notify();
                                        let st = this.state.clone();
                                        let tokio = this.tokio_handle.clone();
                                        let g2 = gid_u.clone();
                                        let c2 = champ_u.clone();
                                        let p2 = p_u.clone();
                                        let f2 = fname_u.clone();
                                        cx.spawn(async move |view, cx| {
                                            let res = tokio
                                                .spawn(async move {
                                                    app_backend::cloud_upload_pov_async(g2, c2, p2, st).await
                                                })
                                                .await
                                                .unwrap_or_else(|e| Err(e.to_string()));
                                            if let Err(e) = res {
                                                let _ = view.update(cx, |v, _| {
                                                    v.state.log(&format!("❌ POV upload error: {}", e));
                                                });
                                            }
                                            let _ = view.update(cx, |v, cx| {
                                                v.uploading_pov_files.remove(&f2);
                                                v.refresh_recordings(cx);
                                            });
                                        })
                                        .detach();
                                    })),
                                )
                            })
                            .child({
                                let p_d = fpath.clone();
                                Self::ui_btn(
                                    ("pov-del-local", idx),
                                    "🗑 Delete",
                                    rgba(0xEF44441F).into(),
                                    rgba(0xEF444440).into(),
                                    rgba(0xEF444459).into(),
                                    t.red_text,
                                    false,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let _ = app_backend::delete_pov_recording_sync(&p_d);
                                    this.refresh_recordings(cx);
                                }))
                            }),
                    )
            }))
    }

    fn render_settings_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let card = |title: String, children: Vec<AnyElement>| {
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(10.0))
                .bg(t.bg_card_inner)
                .border_1()
                .border_color(t.border_inner)
                .child(div().text_size(px(13.0)).font_weight(FontWeight::BOLD).text_color(t.teal_accent).child(title))
                .children(children)
        };

        let row = |label: String, ctrl: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(div().w(px(195.0)).flex_shrink_0().text_size(px(12.0)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_setting_lbl).child(label))
                .child(ctrl)
        };

        div()
            .id("settings-scroll")
            .flex_1()
            .min_h_0()
            .p(px(10.0))
            .rounded(px(12.0))
            .bg(t.bg_card)
            .border_1()
            .border_color(t.border)
            .overflow_y_scrollbar()
            .flex()
            .flex_col()
            .gap(px(12.0))
            // Card 1: Paths & System
            .child(card(
                tr("settings.paths_title"),
                vec![
                    row(
                        tr("settings.rec_folder"),
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().flex_1().child(Input::new(&self.cfg_folder_input)))
                            .child(
                                Self::ui_btn_small("btn-browse-folder", tr("settings.browse"), t)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                                            let path_str = folder.to_string_lossy().to_string();
                                            this.cfg_folder_input.update(cx, |s, cx| s.set_value(path_str, window, cx));
                                            this.save_settings_from_inputs(cx);
                                            this.refresh_recordings(cx);
                                            cx.notify();
                                        }
                                    })),
                            )
                            .into_any_element(),
                    )
                    .into_any_element(),
                    row(
                        tr("settings.replay_volume"),
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().w(px(110.0)).child(Input::new(&self.cfg_volume_input)))
                            .child(
                                Self::ui_btn(
                                    "btn-save-paths",
                                    tr("settings.save_btn"),
                                    t.teal_btn,
                                    t.teal_hover,
                                    t.teal_accent,
                                    rgb(0xFFFFFF).into(),
                                    true,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.save_settings_from_inputs(cx);
                                    cx.notify();
                                })),
                            )
                            .into_any_element(),
                    )
                    .into_any_element(),
                ],
            ))
            // Card 2: Interface & Audio Input
            .child(card(
                tr("settings.interface_title"),
                vec![
                    row(tr("settings.language"), div().w(px(240.0)).child(Select::new(&self.lang_select)).into_any_element()).into_any_element(),
                    row(tr("settings.theme"), div().w(px(240.0)).child(Select::new(&self.theme_select)).into_any_element()).into_any_element(),
                    row(tr("settings.mic_device"), div().flex_1().child(Select::new(&self.mic_select)).into_any_element()).into_any_element(),
                    row(
                        "POV Video Quality:".to_string(),
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .children([4_u32, 6, 8].into_iter().map(|mbps| {
                                let active = self.cfg.pov_bitrate_mbps == mbps;
                                let label = if mbps == 4 {
                                    "4 Mbps ★ Recommended".to_string()
                                } else {
                                    format!("{} Mbps", mbps)
                                };
                                div()
                                    .id(format!("btn-pov-br-{}", mbps))
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .text_size(px(11.0))
                                    .font_weight(if active { FontWeight::BOLD } else { FontWeight::MEDIUM })
                                    .text_color(if active { rgb(0xFFFFFF).into() } else { t.text_muted })
                                    .bg(if active { t.blue_btn } else { t.bg_card_inner })
                                    .border_1()
                                    .border_color(if active { t.cyan_text } else { t.border_inner })
                                    .cursor_pointer()
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.cfg.pov_bitrate_mbps = mbps;
                                        let _ = this.cfg.save();
                                        cx.notify();
                                    }))
                            }))
                            .into_any_element(),
                    )
                    .into_any_element(),
                    row(
                        "POV Frame Rate:".to_string(),
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .children([30_u32, 60].into_iter().map(|fps| {
                                let active = (if self.cfg.pov_fps >= 45 { 60 } else { 30 }) == fps;
                                let label = if fps == 30 {
                                    "30 FPS ★ Recommended".to_string()
                                } else {
                                    format!("{} FPS", fps)
                                };
                                div()
                                    .id(format!("btn-pov-fps-{}", fps))
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .text_size(px(11.0))
                                    .font_weight(if active { FontWeight::BOLD } else { FontWeight::MEDIUM })
                                    .text_color(if active { rgb(0xFFFFFF).into() } else { t.text_muted })
                                    .bg(if active { t.blue_btn } else { t.bg_card_inner })
                                    .border_1()
                                    .border_color(if active { t.cyan_text } else { t.border_inner })
                                    .cursor_pointer()
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.cfg.pov_fps = fps;
                                        let _ = this.cfg.save();
                                        cx.notify();
                                    }))
                            }))
                            .into_any_element(),
                    )
                    .into_any_element(),
                ],
            ))
            // Card 3: Match Automation
            .child(card(
                tr("settings.automation_title"),
                vec![
                    row(
                        tr("settings.auto_start_champ_select"),
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                Switch::new("sw-auto-champ")
                                    .checked(self.cfg.auto_start_champ_select)
                                    .on_click(cx.listener(|this, checked, _, cx| {
                                        this.cfg.auto_start_champ_select = *checked;
                                        let _ = this.cfg.save();
                                        cx.notify();
                                    })),
                            )
                            .child(div().flex_1().min_w_0().text_size(px(11.0)).text_color(t.text_muted).child(tr("settings.auto_start_champ_select_info")))
                            .into_any_element(),
                    )
                    .into_any_element(),
                    row(
                        tr("settings.auto_start_replay"),
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                Switch::new("sw-auto-replay")
                                    .checked(self.cfg.auto_start_replay)
                                    .on_click(cx.listener(|this, checked, _, cx| {
                                        this.cfg.auto_start_replay = *checked;
                                        let _ = this.cfg.save();
                                        cx.notify();
                                    })),
                            )
                            .child(div().flex_1().min_w_0().text_size(px(11.0)).text_color(t.text_muted).child(tr("settings.auto_start_replay_info")))
                            .into_any_element(),
                    )
                    .into_any_element(),
                    row(
                        tr("settings.minimize_to_tray"),
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                Switch::new("sw-minimize-tray")
                                    .checked(self.cfg.minimize_to_tray)
                                    .on_click(cx.listener(|this, checked, _, cx| {
                                        this.cfg.minimize_to_tray = *checked;
                                        let _ = this.cfg.save();
                                        cx.notify();
                                    })),
                            )
                            .child(div().flex_1().min_w_0().text_size(px(11.0)).text_color(t.text_muted).child(tr("settings.minimize_to_tray_info")))
                            .into_any_element(),
                    )
                    .into_any_element(),
                ],
            ))
            // Card 4: In-Game HUD Overlay
            .child(card(
                tr("settings.hud_section_title"),
                vec![
                    row(
                        tr("settings.hud_overlay_enabled"),
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                Switch::new("sw-hud-enabled")
                                    .checked(self.cfg.hud_overlay_enabled)
                                    .on_click(cx.listener(|this, checked, _, cx| {
                                        this.cfg.hud_overlay_enabled = *checked;
                                        this.state.hud_overlay_enabled.store(*checked, Ordering::SeqCst);
                                        let _ = this.cfg.save();
                                        cx.notify();
                                    })),
                            )
                            .child(div().flex_1().min_w_0().text_size(px(11.0)).text_color(t.text_muted).child(tr("settings.hud_overlay_info")))
                            .into_any_element(),
                    )
                    .into_any_element(),
                    row(
                        tr("settings.hud_locked"),
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                Switch::new("sw-hud-locked")
                                    .checked(self.cfg.hud_locked)
                                    .on_click(cx.listener(|this, checked, _, cx| {
                                        this.cfg.hud_locked = *checked;
                                        this.state.hud_locked.store(*checked, Ordering::SeqCst);
                                        let _ = this.cfg.save();
                                        cx.notify();
                                    })),
                            )
                            .child(div().flex_1().min_w_0().text_size(px(11.0)).text_color(t.text_muted).child(tr("settings.hud_locked_info")))
                            .into_any_element(),
                    )
                    .into_any_element(),
                    row(
                        tr_params("settings.hud_opacity", &[("percent", &((self.cfg.hud_opacity * 100.0).round() as u32).to_string())]),
                        div().flex_1().child(Slider::new(&self.hud_opacity_slider)).into_any_element(),
                    )
                    .into_any_element(),
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Self::ui_btn_small("btn-preview-rec", tr("settings.hud_preview_rec_btn"), t)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Ok(mut pm) = this.state.hud_preview_mode.lock() {
                                        *pm = Some("RECORD".to_string());
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Self::ui_btn_small("btn-preview-rep", tr("settings.hud_preview_replay_btn"), t)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Ok(mut pm) = this.state.hud_preview_mode.lock() {
                                        *pm = Some("REPLAY".to_string());
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Self::ui_btn_small("btn-hide-preview", tr("settings.hud_hide_preview_btn"), t)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Ok(mut pm) = this.state.hud_preview_mode.lock() {
                                        *pm = None;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Self::ui_btn_small("btn-reset-hud", tr("settings.hud_reset_pos_btn"), t)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cfg.hud_x = -1;
                                    this.cfg.hud_y = -1;
                                    let _ = this.cfg.save();
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                ],
            ))
            // Card 5: Remote Scrim Server
            .child(card(
                tr("settings.cloud_title"),
                vec![
                    row(tr("settings.cloud_url"), div().flex_1().child(Input::new(&self.cfg_cloud_url_input)).into_any_element()).into_any_element(),
                    row(tr("settings.cloud_api_key"), div().flex_1().child(Input::new(&self.cfg_cloud_key_input).mask_toggle()).into_any_element()).into_any_element(),
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            Self::ui_btn(
                                "btn-cloud-test",
                                if self.is_testing_cloud { tr("settings.cloud_testing") } else { tr("settings.cloud_test_btn") },
                                t.indigo_btn,
                                t.indigo_hover,
                                rgb(0x818CF8).into(),
                                rgb(0xFFFFFF).into(),
                                true,
                            )
                            .px(px(14.0))
                            .py(px(5.0))
                            .when(self.is_testing_cloud, |b| b.opacity(0.65))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.is_testing_cloud {
                                    return;
                                }
                                this.save_settings_from_inputs(cx);
                                let url = this.cfg.remote_server_url.clone();
                                let key = this.cfg.remote_api_key.clone();
                                let st = this.state.clone();
                                let tokio = this.tokio_handle.clone();
                                this.is_testing_cloud = true;
                                this.cloud_test_status = tr("settings.cloud_testing");
                                cx.spawn(async move |view, cx| {
                                    let res = tokio
                                        .spawn(async move { app_backend::cloud_test_connection_async(url, key, st).await })
                                        .await
                                        .unwrap_or_else(|e| Err(e.to_string()));
                                    let _ = view.update(cx, |v, cx| {
                                        v.is_testing_cloud = false;
                                        match res {
                                            Ok(status) => {
                                                v.cloud_role = status.role.clone();
                                                v.cloud_test_status = format!("✓ Connected (Role: {})", status.role);
                                            }
                                            Err(e) => {
                                                v.cloud_test_status = format!("❌ {}", e);
                                            }
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                                cx.notify();
                            })),
                        )
                        .child(div().text_size(px(11.0)).text_color(t.text_muted).child(self.cloud_test_status.clone()))
                        .into_any_element(),
                ],
            ))
            // Card 6: Software & Updates
            .child(card(
                tr("settings.updates_title"),
                vec![
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(div().w(px(195.0)).text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_setting_lbl).child(tr("settings.app_version")))
                        .child(div().text_size(px(12.0)).font_weight(FontWeight::BOLD).text_color(t.text_muted).child(format!("v{}", updater::CURRENT_VERSION)))
                        .child(
                            Self::ui_btn_small(
                                "btn-check-updates",
                                if self.is_checking_updates { tr("settings.checking_updates") } else { tr("settings.check_updates_btn") },
                                t,
                            )
                            .when(self.is_checking_updates, |b| b.opacity(0.65))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.is_checking_updates {
                                    return;
                                }
                                let st = this.state.clone();
                                let tokio = this.tokio_handle.clone();
                                this.is_checking_updates = true;
                                this.update_status_msg = tr("settings.checking_updates");
                                cx.spawn(async move |view, cx| {
                                    let res = tokio
                                        .spawn(async move { app_backend::check_for_updates_async(st).await })
                                        .await
                                        .unwrap_or_else(|e| Err(e.to_string()));
                                    let _ = view.update(cx, |v, cx| {
                                        v.is_checking_updates = false;
                                        match res {
                                            Ok(info) => {
                                                if info.available {
                                                    v.update_available = true;
                                                    v.update_latest_version = info.latest_version.clone();
                                                    v.update_download_url = info.download_url;
                                                    v.update_status_msg = format!("🌟 Update available: {}", info.latest_version);
                                                } else {
                                                    v.update_status_msg = format!("✓ Latest version ({})", info.current_version);
                                                }
                                            }
                                            Err(e) => v.update_status_msg = format!("⚠️ {}", e),
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                                cx.notify();
                            })),
                        )
                        .child(
                            Self::ui_btn_small("btn-run-tour", tr("onboarding.replay_btn"), t)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.onboarding_step = 0;
                                    this.onboarding_open = true;
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                    if !self.update_status_msg.is_empty() || (self.update_available && self.update_download_url.is_some()) {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .when(!self.update_status_msg.is_empty(), |d| {
                                d.child(div().text_size(px(11.0)).text_color(t.text_muted).child(self.update_status_msg.clone()))
                            })
                            .when(self.update_available && self.update_download_url.is_some() && self.update_progress.is_none(), |d| {
                                d.child(
                                    Self::ui_btn(
                                        "btn-settings-apply-update",
                                        "⬇️ Download & Install Update",
                                        rgb(0x059669).into(),
                                        rgb(0x047857).into(),
                                        rgb(0x10B981).into(),
                                        rgb(0xFFFFFF).into(),
                                        true,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(url) = this.update_download_url.clone() {
                                            this.update_dismissed = false;
                                            let st = this.state.clone();
                                            let tokio = this.tokio_handle.clone();
                                            tokio.spawn(async move {
                                                let _ = app_backend::apply_update_async(url, st).await;
                                            });
                                            cx.notify();
                                        }
                                    })),
                                )
                            })
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    },
                    if let Some(ref prog) = self.update_progress {
                        let status_txt = if prog.status == "installing" {
                            "Installing update & restarting application...".to_string()
                        } else if prog.total > 0 {
                            let dl_mb = prog.downloaded as f64 / (1024.0 * 1024.0);
                            let tot_mb = prog.total as f64 / (1024.0 * 1024.0);
                            format!("Downloading update... {:.1} MB / {:.1} MB ({}%)", dl_mb, tot_mb, prog.percentage)
                        } else {
                            format!("Downloading update... {}%", prog.percentage)
                        };
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .pt(px(4.0))
                            .child(div().text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(t.teal_accent).child(status_txt))
                            .child(Progress::new("settings-update-progress").color(t.teal_accent).value(prog.percentage as f32))
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    },
                ],
            ))
    }

    fn render_modals(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = self.theme;
        let mut out = Vec::new();

        // 1. Edit Details Modal
        if self.edit_modal_open {
            let cloud_configured = !self.cfg.remote_server_url.is_empty() && !self.cfg.remote_api_key.is_empty();
            out.push(
                div()
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x000000B0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(480.0))
                            .p(px(18.0))
                            .rounded(px(12.0))
                            .bg(t.bg_card)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(div().text_size(px(16.0)).font_weight(FontWeight::BOLD).text_color(t.text_main).child(format!("📝 Scrim Details — {}", self.edit_filename)))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Opponent Team Tag"))
                                    .child(Input::new(&self.edit_team_input))
                                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Game Patch"))
                                    .child(Input::new(&self.edit_patch_input))
                                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Scrim Notes"))
                                    .child(Input::new(&self.edit_notes_input)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(px(8.0))
                                    .child(
                                        Button::new("edit-cancel")
                                            .small()
                                            .custom(Self::custom_btn(t.bg_card_inner, t.bg_hover, t.border, t.text_main, cx))
                                            .label("Cancel")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.edit_modal_open = false;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("edit-save-local")
                                            .small()
                                            .custom(Self::custom_btn(t.teal_btn, t.teal_hover, t.teal_accent, rgb(0xFFFFFF).into(), cx))
                                            .label("Save Details")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.submit_edit_modal(false, cx);
                                            })),
                                    )
                                    .when(cloud_configured, |d| {
                                        d.child(
                                            Button::new("edit-save-upload")
                                                .small()
                                                .custom(Self::custom_btn(t.indigo_btn, t.indigo_hover, t.indigo_btn, rgb(0xFFFFFF).into(), cx))
                                                .label("Save & Upload")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.submit_edit_modal(true, cx);
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .into_any_element(),
            );
        }

        // 2. Discord Auth Modal
        if self.discord_auth_pending && !self.discord_auth_dismissed {
            out.push(
                div()
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x000000B0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(440.0))
                            .p(px(18.0))
                            .rounded(px(12.0))
                            .bg(t.bg_card)
                            .border_1()
                            .border_color(t.indigo_btn)
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(div().text_size(px(16.0)).font_weight(FontWeight::BOLD).text_color(t.text_main).child("🎙️ Connect Discord Mute Sync?"))
                            .child(div().text_size(px(12.5)).text_color(t.text_muted).child("League Voice Recorder can sync your Discord Mute/Deafen state in real time so muted mic audio isn't recorded. Discord will show an authorization popup."))
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(px(8.0))
                                    .child(
                                        Button::new("discord-auth-later")
                                            .small()
                                            .custom(Self::custom_btn(t.bg_card_inner, t.bg_hover, t.border, t.text_main, cx))
                                            .label("Not Now")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.discord_auth_dismissed = true;
                                                app_backend::respond_discord_auth(&this.state, false);
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("discord-auth-allow")
                                            .small()
                                            .custom(Self::custom_btn(t.indigo_btn, t.indigo_hover, t.indigo_btn, rgb(0xFFFFFF).into(), cx))
                                            .label("Allow Discord Sync")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.discord_auth_dismissed = true;
                                                app_backend::respond_discord_auth(&this.state, true);
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .into_any_element(),
            );
        }

        // 3. Voice Player Modal
        if self.vp_modal_open {
            let dur = self.vp_state.duration_secs.max(1.0);
            let pos = self.vp_state.position_secs.min(dur);
            let pct = (pos / dur).clamp(0.0, 1.0) as f32;
            out.push(
                div()
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x000000B0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(500.0))
                            .p(px(18.0))
                            .rounded(px(12.0))
                            .bg(t.bg_card)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(div().text_size(px(15.0)).font_weight(FontWeight::BOLD).text_color(t.text_main).child(format!("🎵 {}", self.vp_filename)))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        Button::new("vp-play-pause")
                                            .small()
                                            .custom(Self::custom_btn(t.teal_btn, t.teal_hover, t.teal_accent, rgb(0xFFFFFF).into(), cx))
                                            .label(if self.vp_state.paused { "▶ Play" } else { "⏸ Pause" })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let _ = app_backend::toggle_playback_pause_sync(&this.state);
                                                this.vp_state = app_backend::get_playback_state_sync(&this.state);
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("vp-seek-bar")
                                            .flex_1()
                                            .h(px(10.0))
                                            .rounded(px(5.0))
                                            .bg(t.bg_input)
                                            .border_1()
                                            .border_color(t.border)
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                                let win_w = f32::from(window.bounds().size.width);
                                                let modal_left = (win_w - 500.0) / 2.0 + 18.0 + 75.0;
                                                let bar_w = 270.0_f32;
                                                let click_x = f32::from(ev.position.x);
                                                let frac = ((click_x - modal_left) / bar_w).clamp(0.0, 1.0) as f64;
                                                let target = frac * this.vp_state.duration_secs.max(1.0);
                                                let _ = app_backend::seek_playback_sync(target, &this.state);
                                                this.vp_state = app_backend::get_playback_state_sync(&this.state);
                                                cx.notify();
                                            }))
                                            .child(div().h_full().w(gpui_kit::relative(pct)).rounded(px(5.0)).bg(t.teal_accent)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_family("Consolas")
                                            .text_color(t.text_muted)
                                            .child(format!("{} / {}", fmt_mm_ss(pos), fmt_mm_ss(dur))),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(div().text_size(px(12.0)).text_color(t.text_muted).child("🔊 Volume:"))
                                    .child(div().flex_1().child(Slider::new(&self.vp_volume_slider)))
                                    .child(div().w(px(40.0)).text_size(px(12.0)).text_color(t.text_main).child(format!("{}%", self.cfg.replay_volume))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .child(
                                        Button::new("vp-close")
                                            .small()
                                            .custom(Self::custom_btn(t.bg_card_inner, t.bg_hover, t.border, t.text_main, cx))
                                            .label("Close")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                app_backend::stop_playback_sync(&this.state);
                                                this.vp_modal_open = false;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .into_any_element(),
            );
        }

        // 4. Onboarding Walkthrough Modal (7 steps + Step 1 Language Picker + Spotlight)
        if self.onboarding_open {
            let step = self.onboarding_step.min(6);
            let title_key = format!("onboarding.s{}_title", step + 1);
            let body_key = format!("onboarding.s{}_body", step + 1);
            let step_str = (step + 1).to_string();

            let card = div()
                .w(px(430.0))
                .p(px(18.0))
                .rounded(px(14.0))
                .bg(t.bg_card)
                .border_1()
                .border_color(t.teal_accent)
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(rgba(0x3DDCC420))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(t.teal_accent)
                                .child(tr_params("onboarding.step_badge", &[("current", &step_str), ("total", "7")])),
                        )
                        .child(
                            Self::ui_btn_small("ob-skip", tr("onboarding.skip"), t)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.onboarding_open = false;
                                    this.cfg.onboarding_completed = true;
                                    let _ = this.cfg.save();
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().text_size(px(16.0)).font_weight(FontWeight::BOLD).text_color(t.text_main).child(tr(&title_key)))
                .child(div().text_size(px(12.5)).text_color(t.text_muted).child(tr(&body_key)))
                .when(step == 0, |d| {
                    d.child(
                        div()
                            .flex()
                            .gap(px(8.0))
                            .children(self.lang_codes.iter().enumerate().map(|(l_idx, code)| {
                                let c = code.clone();
                                let active = self.cfg.language == *code;
                                let label = if code == "hu" { "Magyar" } else { "English" };
                                if active {
                                    Self::ui_btn(
                                        ("ob-lang", l_idx),
                                        label,
                                        t.teal_btn,
                                        t.teal_hover,
                                        t.teal_accent,
                                        rgb(0xFFFFFF).into(),
                                        true,
                                    )
                                } else {
                                    Self::ui_btn_small(("ob-lang", l_idx), label, t)
                                }
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_language(&c, cx);
                                }))
                            })),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .pt(px(6.0))
                        .child(
                            div()
                                .flex()
                                .gap(px(6.0))
                                .children((0..7).map(|i| {
                                    div()
                                        .w(px(8.0))
                                        .h(px(8.0))
                                        .rounded(px(4.0))
                                        .bg(if i == step { t.teal_accent } else { t.border })
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(8.0))
                                .when(step > 0, |d| {
                                    d.child(
                                        Self::ui_btn_small("ob-back", tr("onboarding.back"), t)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.onboarding_step = this.onboarding_step.saturating_sub(1);
                                                let next_tab = match this.onboarding_step {
                                                    4 => {
                                                        this.recordings_sub_tab = RecordingsSubTab::Audio;
                                                        ActiveTab::Recordings
                                                    }
                                                    5 => {
                                                        this.recordings_sub_tab = RecordingsSubTab::Pov;
                                                        ActiveTab::Recordings
                                                    }
                                                    6 => ActiveTab::Settings,
                                                    _ => ActiveTab::Log,
                                                };
                                                if this.active_tab != next_tab {
                                                    this.active_tab = next_tab;
                                                    this.has_switched_tab = true;
                                                    this.tab_switch_at = std::time::Instant::now();
                                                    this.spawn_animation_burst(560, cx);
                                                    if next_tab == ActiveTab::Recordings {
                                                        this.refresh_recordings(cx);
                                                    }
                                                }
                                                cx.notify();
                                            })),
                                    )
                                })
                                .child(
                                    Self::ui_btn(
                                        "ob-next",
                                        if step == 0 {
                                            tr("onboarding.start")
                                        } else if step == 6 {
                                            tr("onboarding.finish")
                                        } else {
                                            tr("onboarding.next")
                                        },
                                        t.teal_btn,
                                        t.teal_hover,
                                        t.teal_accent,
                                        rgb(0xFFFFFF).into(),
                                        true,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.onboarding_step >= 6 {
                                            this.onboarding_open = false;
                                            this.cfg.onboarding_completed = true;
                                            let _ = this.cfg.save();
                                            if this.active_tab != ActiveTab::Log {
                                                this.active_tab = ActiveTab::Log;
                                                this.has_switched_tab = true;
                                                this.tab_switch_at = std::time::Instant::now();
                                                this.spawn_animation_burst(300, cx);
                                            }
                                        } else {
                                            this.onboarding_step += 1;
                                            let next_tab = match this.onboarding_step {
                                                4 => {
                                                    this.recordings_sub_tab = RecordingsSubTab::Audio;
                                                    ActiveTab::Recordings
                                                }
                                                5 => {
                                                    this.recordings_sub_tab = RecordingsSubTab::Pov;
                                                    ActiveTab::Recordings
                                                }
                                                6 => ActiveTab::Settings,
                                                _ => ActiveTab::Log,
                                            };
                                            if this.active_tab != next_tab {
                                                this.active_tab = next_tab;
                                                this.has_switched_tab = true;
                                                this.tab_switch_at = std::time::Instant::now();
                                                this.spawn_animation_burst(560, cx);
                                                if next_tab == ActiveTab::Recordings {
                                                    this.refresh_recordings(cx);
                                                }
                                            }
                                        }
                                        cx.notify();
                                    })),
                                ),
                        ),
                );

            let spotlight = match step {
                1 => Some(
                    div()
                        .absolute()
                        .top(px(14.0))
                        .right(px(14.0))
                        .w(px(470.0))
                        .h(px(62.0))
                        .rounded(px(12.0))
                        .border_2()
                        .border_color(t.teal_accent),
                ),
                2 => Some(
                    div()
                        .absolute()
                        .top(px(88.0))
                        .left(px(14.0))
                        .w(gpui_kit::relative(0.485))
                        .h(px(230.0))
                        .rounded(px(12.0))
                        .border_2()
                        .border_color(t.teal_accent),
                ),
                3 => Some(
                    div()
                        .absolute()
                        .top(px(88.0))
                        .right(px(14.0))
                        .w(gpui_kit::relative(0.485))
                        .h(px(230.0))
                        .rounded(px(12.0))
                        .border_2()
                        .border_color(t.teal_accent),
                ),
                4 | 5 | 6 => Some(
                    div()
                        .absolute()
                        .top(px(368.0))
                        .left(px(14.0))
                        .right(px(14.0))
                        .bottom(px(38.0))
                        .rounded(px(12.0))
                        .border_2()
                        .border_color(t.teal_accent),
                ),
                _ => None,
            };

            let positioned_card = match step {
                1 => div().absolute().top(px(88.0)).right(px(20.0)).child(card),
                2 => div().absolute().top(px(330.0)).left(px(20.0)).child(card),
                3 => div().absolute().top(px(330.0)).right(px(20.0)).child(card),
                4 | 5 | 6 => div().absolute().top(px(120.0)).left(px(0.0)).right(px(0.0)).flex().justify_center().child(card),
                _ => div().absolute().inset_0().flex().items_center().justify_center().child(card),
            };

            out.push(
                div()
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x000000A8))
                    .when_some(spotlight, |d, sp| d.child(sp))
                    .child(positioned_card)
                    .into_any_element(),
            );
        }

        out
    }

    fn submit_edit_modal(&mut self, sync_to_cloud: bool, cx: &mut Context<Self>) {
        let meta = ScrimMetadata {
            game_id: self.edit_game_id.clone(),
            team_tag: self.edit_team_input.read(cx).value().trim().to_string(),
            notes: self.edit_notes_input.read(cx).value().trim().to_string(),
            game_patch: self.edit_patch_input.read(cx).value().trim().to_string(),
            recorded_at: self.edit_recorded_at.clone(),
        };
        let fname = self.edit_filename.clone();
        let st = self.state.clone();
        let tokio = self.tokio_handle.clone();
        self.edit_modal_open = false;
        cx.spawn(async move |view, cx| {
            let _ = tokio
                .spawn(async move {
                    app_backend::save_recording_metadata_async(fname, meta, sync_to_cloud, st).await
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                if sync_to_cloud {
                    v.sync_remote(cx);
                } else {
                    v.refresh_recordings(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for MainWindowView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let active_tab = self.active_tab;

        if !self.first_frame_rendered {
            self.first_frame_rendered = true;
            self.startup_at = std::time::Instant::now();
        }

        let startup_ms = self.startup_at.elapsed().as_secs_f32() * 1000.0;
        let (hdr_op, hdr_dy) = lvr_stream_in(startup_ms, 0.0, 380.0);
        let (act_op, act_dy) = lvr_stream_in(startup_ms, 45.0, 400.0);
        let (nav_op, nav_dy) = lvr_stream_in(startup_ms, 90.0, 400.0);
        let (ftr_op, ftr_dy) = lvr_stream_in(startup_ms, 175.0, 420.0);
        let (tab_op, tab_dy) = if self.has_switched_tab {
            let switch_ms = self.tab_switch_at.elapsed().as_secs_f32() * 1000.0;
            let (op, dy) = lvr_stream_in(switch_ms, 0.0, 320.0);
            (op, dy * 0.6)
        } else {
            lvr_stream_in(startup_ms, 135.0, 420.0)
        };

        div()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(14.0))
            .bg(t.bg_main)
            .text_color(t.text_main)
            .font_family("Segoe UI")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.eq_ignore_ascii_case("m")
                    && !this.edit_modal_open
                    && this.active_tab != ActiveTab::Settings
                {
                    this.toggle_mute(cx);
                    let vol = this.cfg.replay_volume;
                    this.replay_volume_slider.update(cx, |s, cx| {
                        s.set_value(SliderValue::Single(vol as f32), window, cx);
                    });
                    this.vp_volume_slider.update(cx, |s, cx| {
                        s.set_value(SliderValue::Single(vol as f32), window, cx);
                    });
                    this.cfg_volume_input.update(cx, |s, cx| {
                        s.set_value(vol.to_string(), window, cx);
                    });
                }
            }))
            .child(
                div()
                    .relative()
                    .top(px(hdr_dy))
                    .opacity(hdr_op)
                    .child(self.render_header(cx)),
            )
            .when(self.update_available && !self.update_dismissed, |d| {
                d.child(
                    div()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(t.bg_card)
                        .border_1()
                        .border_color(t.teal_accent)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(div().text_size(px(12.0)).font_weight(FontWeight::BOLD).text_color(t.text_main).child(format!("🚀 New Version Available: {} — An update is ready to install!", self.update_latest_version)))
                                        .when(self.update_download_url.is_some() && self.update_progress.is_none(), |d| {
                                            d.child(
                                                Self::ui_btn(
                                                    "btn-banner-update",
                                                    "⬇️ Download & Install Update",
                                                    rgb(0x059669).into(),
                                                    rgb(0x047857).into(),
                                                    rgb(0x10B981).into(),
                                                    rgb(0xFFFFFF).into(),
                                                    true,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(url) = this.update_download_url.clone() {
                                                        let st = this.state.clone();
                                                        let tokio = this.tokio_handle.clone();
                                                        tokio.spawn(async move {
                                                            let _ = app_backend::apply_update_async(url, st).await;
                                                        });
                                                        cx.notify();
                                                    }
                                                })),
                                            )
                                        }),
                                )
                                .child(
                                    Self::ui_btn_small("btn-banner-dismiss", "✕", t)
                                        .px(px(8.0))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.update_dismissed = true;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .when_some(self.update_progress.clone(), |b, prog| {
                            let prog_label = if prog.status == "installing" {
                                "Installing update & restarting...".to_string()
                            } else if prog.total > 0 {
                                let dl_mb = prog.downloaded as f64 / (1024.0 * 1024.0);
                                let tot_mb = prog.total as f64 / (1024.0 * 1024.0);
                                format!("⬇️ Downloading: {:.1} MB / {:.1} MB ({}%)", dl_mb, tot_mb, prog.percentage)
                            } else {
                                format!("⬇️ {}: {}%", prog.status, prog.percentage)
                            };
                            b.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.teal_accent).child(prog_label))
                                    .child(div().flex_1().child(Progress::new("update-dl-progress").color(t.teal_accent).value(prog.percentage as f32))),
                            )
                        }),
                )
            })
            .child(
                div()
                    .relative()
                    .top(px(act_dy))
                    .opacity(act_op)
                    .child(self.render_action_cards(cx)),
            )
            .child(
                div()
                    .relative()
                    .top(px(nav_dy))
                    .opacity(nav_op)
                    .child(self.render_tab_bar(cx)),
            )
            .child(
                div()
                    .relative()
                    .top(px(tab_dy))
                    .opacity(tab_op)
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(match active_tab {
                        ActiveTab::Log => self.render_log_tab(cx).into_any_element(),
                        ActiveTab::Recordings => self.render_recordings_tab(cx).into_any_element(),
                        ActiveTab::Settings => self.render_settings_tab(cx).into_any_element(),
                    }),
            )
            .child(
                div()
                    .relative()
                    .top(px(ftr_dy))
                    .opacity(ftr_op)
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(4.0))
                    .text_size(px(11.0))
                    .text_color(t.text_muted)
                    .child(format!(
                        "League Voice Recorder • Replay API: {}",
                        if self.health.replay_api_enabled { "Enabled ✓" } else { "Disabled" }
                    ))
                    .child(format!("v{}", updater::CURRENT_VERSION)),
            )
            .children(self.render_modals(cx))
    }
}
