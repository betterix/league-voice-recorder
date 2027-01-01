#![windows_subsystem = "windows"]

mod app_backend;
mod ui;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use league_voice_recorder::config::AppConfig;
use league_voice_recorder::lcu::LcuCredentials;
use league_voice_recorder::replay::RoflProcessDetector;
use tracing::info;
use tracing_subscriber::prelude::*;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{MouseButton as TrayMouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

use crate::app_backend::{
    AppLogLayer, AppState, DORMANT_PREWARM, MAIN_HWND, OVERLAY_HWND, TRAY_TOAST_PENDING,
};
use crate::ui::main_window::MainWindowView;
use crate::ui::overlay_window::HudOverlayView;
use crate::ui::toast_window::TrayToastView;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "hotpath")]
    let _hotpath_guard = hotpath::HotpathGuardBuilder::new("league-voice-recorder").build();

    if !app_backend::check_single_instance_or_focus() {
        return Ok(());
    }

    let args: Vec<String> = std::env::args().collect();
    let is_prewarm = args.iter().any(|arg| arg == "--prewarm");
    let is_headless = args.iter().any(|arg| arg == "--headless" || arg == "--cli");
    if is_prewarm {
        DORMANT_PREWARM.store(true, Ordering::SeqCst);
    }

    #[cfg(windows)]
    if !is_prewarm && !is_headless {
        app_backend::create_startup_placeholder();
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let tokio_handle = rt.handle().clone();

    let state = rt.block_on(async {
        let state = Arc::new(AppState::default());

        let log_layer = AppLogLayer {
            queue: state.log_queue.clone(),
        };
        let env_filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            tracing_subscriber::EnvFilter::new(
                "league_voice_recorder=info,main=info,hyper=warn,reqwest=warn,rustls=warn,h2=warn",
            )
        });

        let _ = tracing_subscriber::registry()
            .with(env_filter)
            .with(tracing_subscriber::fmt::layer())
            .with(log_layer)
            .try_init();

        info!("🎮 League Voice Recorder v{}", env!("CARGO_PKG_VERSION"));
        state
    });

    if is_headless {
        return rt.block_on(app_backend::run_headless_mode());
    }

    let app_state = state;
    let app_tokio = tokio_handle;
    let _rt_guard = rt.enter();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
        gpui_kit::init(cx);

        let bounds = Bounds::centered(None, size(px(1100.0), px(860.0)), cx);
        let main_opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("League Voice Recorder & Replay Synchronizer".into()),
                ..Default::default()
            }),
            is_resizable: false,
            is_minimizable: true,
            ..Default::default()
        };

        let st_main = app_state.clone();
        let th_main = app_tokio.clone();
        let main_window_task = gpui_kit::open_window(main_opts, cx, move |window, cx| {
            #[cfg(windows)]
            {
                use raw_window_handle::HasWindowHandle;
                if let Ok(wh) = HasWindowHandle::window_handle(window) {
                    if let raw_window_handle::RawWindowHandle::Win32(h) = wh.as_raw() {
                        app_backend::install_main_window_hook(h.hwnd.get());
                    }
                }
            }
            cx.new(|cx| MainWindowView::new(st_main, th_main, window, cx))
        });

        // Spawn Background Auto-Detection Loop AFTER UI window is created (UI opens first!)
        let auto_state = app_state.clone();
        app_tokio.spawn(async move {
            let mut last_phase = String::new();
            let replay_client = league_voice_recorder::replay::ReplayApiClient::default();
            while !auto_state.shutdown_signal.load(Ordering::Relaxed) {
                tokio::time::sleep(tokio::time::Duration::from_millis(1000)).await;

                if DORMANT_PREWARM.load(Ordering::SeqCst) {
                    continue;
                }
                if auto_state.rec_active.load(Ordering::SeqCst) || auto_state.rep_active.load(Ordering::SeqCst) {
                    continue;
                }

                let auto_champ = auto_state.auto_start_champ_select.load(Ordering::Relaxed);
                let auto_replay = auto_state.auto_start_replay.load(Ordering::Relaxed);
                if !auto_champ && !auto_replay {
                    continue;
                }

                let client_running = LcuCredentials::is_client_running();
                let game_running = LcuCredentials::is_game_process_running();
                if !client_running && !game_running {
                    last_phase.clear();
                    continue;
                }

                let rofl_detected = RoflProcessDetector::detect_running_rofl().is_some();
                let replay_api_active = if !rofl_detected && game_running {
                    replay_client.get_playback_state().await.ok().flatten().is_some()
                } else {
                    false
                };

                let mut lcu_phase = String::new();
                if client_running {
                    if auto_state.active_game_patch.lock().map(|p| p.is_none()).unwrap_or(false) {
                        let patch = LcuCredentials::fetch_current_patch().await;
                        if !patch.is_empty() {
                            if let Ok(mut lk) = auto_state.active_game_patch.lock() {
                                *lk = Some(patch);
                            }
                        }
                    }
                    if let Some(creds) = LcuCredentials::find_active() {
                        if let Ok(p) = creds.get_gameflow_phase().await {
                            lcu_phase = p;
                        }
                    }
                }

                let is_replay_mode = rofl_detected || replay_api_active || lcu_phase == "WatchInProgress";
                if is_replay_mode {
                    if auto_replay && !auto_state.rep_active.load(Ordering::SeqCst) {
                        auto_state.log("▶ Auto-detect: League replay detected! Auto-starting replay auto-sync...");
                        auto_state.start_replay();
                    }
                } else if auto_champ {
                    if (lcu_phase == "ChampSelect" || lcu_phase == "InProgress") && lcu_phase != last_phase {
                        auto_state.log(&format!("🎮 Auto-detect: League entered {}! Auto-starting recording watcher...", lcu_phase));
                        last_phase = lcu_phase.clone();
                        auto_state.start_recording();
                    } else if lcu_phase == "None" || lcu_phase == "Lobby" || lcu_phase == "EndOfGame" {
                        last_phase = lcu_phase.clone();
                    } else if game_running && !auto_state.rec_active.load(Ordering::SeqCst) {
                        auto_state.log("🎮 Auto-detect: Live match process running! Auto-starting recording watcher...");
                        auto_state.start_recording();
                    }
                }
            }
        });

        // In-Game Replay Mute Hotkey ('M') watcher (active only while Replay Sync is running & League is focused)
        let hotkey_state = app_state.clone();
        app_tokio.spawn(async move {
            let mut prev_unmuted_vol: u32 = 80;
            let mut m_was_down = false;
            while !hotkey_state.shutdown_signal.load(Ordering::Relaxed) {
                let rep_active = hotkey_state.rep_active.load(Ordering::SeqCst);
                if rep_active && app_backend::is_league_foreground() {
                    let m_down = app_backend::is_m_key_pressed();
                    if m_down && !m_was_down {
                        hotkey_state.toggle_replay_mute(&mut prev_unmuted_vol);
                    }
                    m_was_down = m_down;
                    tokio::time::sleep(tokio::time::Duration::from_millis(40)).await;
                } else {
                    m_was_down = false;
                    tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;
                }
            }
        });

        // Coordinator task: Tray setup (deferred until window opens), Tray events, Tray Toast, and On-Demand HUD Overlay
        let coord_state = app_state;
        let mut overlay_handle: Option<AnyWindowHandle> = None;
        let mut last_tooltip = String::from("League Voice Recorder: Idle");

        cx.spawn(async move |cx| {
            let Ok((main_handle, _)) = main_window_task.await else {
                #[cfg(windows)]
                app_backend::destroy_startup_placeholder();
                coord_state.shutdown_signal.store(true, Ordering::SeqCst);
                let _ = cx.update(|cx| cx.quit());
                return;
            };
            #[cfg(windows)]
            {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                app_backend::destroy_startup_placeholder();
            }

            let open_item = MenuItem::with_id("open", league_voice_recorder::i18n::t("tray.open"), true, None);
            let status_item = MenuItem::with_id("status", league_voice_recorder::i18n::t("tray.status_idle"), false, None);
            let exit_item = MenuItem::with_id("exit", league_voice_recorder::i18n::t("tray.exit"), true, None);
            let tray_menu = Menu::with_items(&[&open_item, &status_item, &exit_item]).ok();

            let mut tray_builder = TrayIconBuilder::new()
                .with_tooltip(league_voice_recorder::i18n::t("tray.tooltip_idle"))
                .with_menu_on_left_click(false);
            if let Some(menu) = tray_menu {
                tray_builder = tray_builder.with_menu(Box::new(menu));
            }
            if let Some(icon) = app_backend::load_tray_icon() {
                tray_builder = tray_builder.with_icon(icon);
            }
            let _keep_tray = tray_builder.build().ok();
            let _keep_status_item = status_item;

            loop {
            cx.background_executor().timer(Duration::from_millis(30)).await;

            // 1. Update Tray tooltip & status item
            let tip = coord_state.tray_tooltip_text();
            if tip != last_tooltip {
                if let Some(ref tray) = _keep_tray {
                    let _ = tray.set_tooltip(Some(&tip));
                }
                _keep_status_item.set_text(&tip);
                last_tooltip = tip;
            }

            // 2. Tray menu & left-click events
            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                match ev.id().as_ref() {
                    "open" => {
                        #[cfg(windows)]
                        app_backend::show_or_hide_hwnd(MAIN_HWND.load(Ordering::SeqCst), true);
                    }
                    "exit" => {
                        coord_state.shutdown_signal.store(true, Ordering::SeqCst);
                        let _ = cx.update(|cx| cx.quit());
                        return;
                    }
                    _ => {}
                }
            }

            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                if let TrayIconEvent::Click {
                    button: TrayMouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = ev
                {
                    #[cfg(windows)]
                    {
                        let hwnd = MAIN_HWND.load(Ordering::SeqCst);
                        app_backend::show_or_hide_hwnd(hwnd, true);
                    }
                }
            }

            // 3. Tray Toast on minimize (bottom-right of main screen)
            if TRAY_TOAST_PENDING.swap(false, Ordering::SeqCst) {
                let toast_task = cx.update(|cx| {
                    let (screen_w, screen_h) = cx
                        .primary_display()
                        .map(|d| (f32::from(d.bounds().size.width), f32::from(d.bounds().size.height)))
                        .unwrap_or((1920.0, 1080.0));
                    let toast_x = (screen_w - 360.0 - 20.0).max(20.0);
                    let toast_y = (screen_h - 76.0 - 60.0).max(20.0);
                    let toast_bounds = Bounds::new(point(px(toast_x), px(toast_y)), size(px(360.0), px(76.0)));
                    let toast_opts = WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(toast_bounds)),
                        titlebar: None,
                        kind: WindowKind::PopUp,
                        window_background: WindowBackgroundAppearance::Transparent,
                        is_resizable: false,
                        focus: false,
                        show: true,
                        ..Default::default()
                    };
                    gpui_kit::open_window(toast_opts, cx, |window, cx| {
                        #[cfg(windows)]
                        {
                            use raw_window_handle::HasWindowHandle;
                            if let Ok(wh) = HasWindowHandle::window_handle(window) {
                                if let raw_window_handle::RawWindowHandle::Win32(h) = wh.as_raw() {
                                    app_backend::apply_toast_win32_styles(h.hwnd.get());
                                }
                            }
                        }
                        cx.new(|_| TrayToastView::new())
                    })
                });
                cx.spawn(async move |cx| {
                    if let Ok((th, _)) = toast_task.await {
                        cx.background_executor().timer(Duration::from_secs(4)).await;
                        let _ = cx.update(|cx| {
                            let _ = th.update(cx, |_, w, _| w.remove_window());
                        });
                    }
                })
                .detach();
            }

            // 4. On-Demand HUD Overlay lifecycle (only spawned when active/previewing!)
            let hud_enabled = coord_state.hud_overlay_enabled.load(Ordering::SeqCst);
            let hud_data = app_backend::get_hud_data_sync(&coord_state);
            let wants_overlay = (hud_enabled || hud_data.is_preview) && hud_data.visible;

            if wants_overlay && overlay_handle.is_none() {
                let st_ov = coord_state.clone();
                let ov_task = cx.update(|cx| {
                    let cfg = AppConfig::load().unwrap_or_default();
                    let ov_bounds = if cfg.hud_x >= 0 && cfg.hud_y >= 0 {
                        Bounds::new(
                            point(px(cfg.hud_x as f32), px(cfg.hud_y as f32)),
                            size(px(350.0), px(76.0)),
                        )
                    } else {
                        let screen_w = cx
                            .primary_display()
                            .map(|d| f32::from(d.bounds().size.width))
                            .unwrap_or(1920.0);
                        let default_x = (screen_w - 350.0 - 24.0).max(24.0);
                        Bounds::new(point(px(default_x), px(24.0)), size(px(350.0), px(76.0)))
                    };
                    let ov_opts = WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(ov_bounds)),
                        titlebar: None,
                        kind: WindowKind::PopUp,
                        window_background: WindowBackgroundAppearance::Transparent,
                        is_resizable: false,
                        focus: false,
                        show: true,
                        ..Default::default()
                    };
                    gpui_kit::open_window(ov_opts, cx, move |window, cx| {
                        #[cfg(windows)]
                        {
                            use raw_window_handle::HasWindowHandle;
                            if let Ok(wh) = HasWindowHandle::window_handle(window) {
                                if let raw_window_handle::RawWindowHandle::Win32(h) = wh.as_raw() {
                                    app_backend::install_overlay_window_hook(h.hwnd.get());
                                    app_backend::apply_overlay_win32_styles(
                                        h.hwnd.get(),
                                        st_ov.hud_locked.load(Ordering::SeqCst),
                                    );
                                }
                            }
                        }
                        cx.new(|cx| HudOverlayView::new(st_ov, cx))
                    })
                });
                if let Ok((handle, _)) = ov_task.await {
                    overlay_handle = Some(handle);
                }
            } else if !wants_overlay {
                if let Some(handle) = overlay_handle.take() {
                    OVERLAY_HWND.store(0, Ordering::SeqCst);
                    let _ = cx.update(|cx| {
                        let _ = handle.update(cx, |_, window, _| {
                            window.remove_window();
                        });
                    });
                }
            }

            // 5. Quit when main window is closed (X button)
            let main_alive = cx.update(|cx| main_handle.update(cx, |_, _, _| {}).is_ok());
            if !main_alive {
                coord_state.shutdown_signal.store(true, Ordering::SeqCst);
                let _ = cx.update(|cx| cx.quit());
                return;
            }
        }
        })
        .detach();
    });

    Ok(())
}
