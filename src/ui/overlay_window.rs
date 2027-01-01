use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;

use crate::app_backend::{self, AppState, HudDataDto};

pub struct HudOverlayView {
    pub state: Arc<AppState>,
    pub hud: HudDataDto,
    pub smooth_mic: f32,
    pub smooth_discord: f32,
    pub phase: f32,
    pub last_applied_opacity: f32,
    pub is_dragging_vol: bool,
    pub last_pos: Option<(i32, i32)>,
    pub pending_pos_save: Option<(i32, i32, std::time::Instant)>,
}

fn scale_audio(peak: f32) -> f32 {
    if peak <= 0.0015 {
        0.0
    } else {
        ((peak - 0.0015) * 4.5).clamp(0.0, 1.0).powf(0.42)
    }
}

impl HudOverlayView {
    pub fn new(state: Arc<AppState>, cx: &mut Context<Self>) -> Self {
        let hud = app_backend::get_hud_data_sync(&state);
        #[cfg(windows)]
        {
            let hwnd = app_backend::OVERLAY_HWND.load(Ordering::SeqCst);
            app_backend::set_overlay_opacity(hwnd, hud.opacity);
        }
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            let ok = this.update(cx, |view, cx| {
                view.hud = app_backend::get_hud_data_sync(&view.state);
                let is_replay = view.hud.mode == "REPLAY";
                #[cfg(windows)]
                {
                    let hwnd = app_backend::OVERLAY_HWND.load(Ordering::SeqCst);
                    if (view.hud.opacity - view.last_applied_opacity).abs() > 0.005 {
                        view.last_applied_opacity = view.hud.opacity;
                        app_backend::set_overlay_opacity(hwnd, view.hud.opacity);
                    }
                    app_backend::update_overlay_click_through_for_cursor(
                        hwnd,
                        view.hud.locked,
                        is_replay,
                    );
                    if !view.hud.locked {
                        if let Some(pos) = app_backend::get_window_top_left(hwnd) {
                            if view.last_pos != Some(pos) {
                                view.last_pos = Some(pos);
                                view.pending_pos_save = Some((pos.0, pos.1, std::time::Instant::now()));
                            }
                        }
                    }
                    if let Some((x, y, since)) = view.pending_pos_save {
                        if since.elapsed() >= Duration::from_millis(350) {
                            view.pending_pos_save = None;
                            if let Ok(mut cfg) = league_voice_recorder::config::AppConfig::load() {
                                cfg.hud_x = x;
                                cfg.hud_y = y;
                                let _ = cfg.save();
                            }
                        }
                    }
                }
                let tm = scale_audio(view.hud.mic_level);
                let td = scale_audio(view.hud.discord_level);
                view.smooth_mic = if tm > view.smooth_mic {
                    view.smooth_mic * 0.55 + tm * 0.45
                } else {
                    let decayed = view.smooth_mic * 0.91;
                    if decayed < 0.0015 { 0.0 } else { decayed }
                };
                view.smooth_discord = if td > view.smooth_discord {
                    view.smooth_discord * 0.55 + td * 0.45
                } else {
                    let decayed = view.smooth_discord * 0.91;
                    if decayed < 0.0015 { 0.0 } else { decayed }
                };
                view.phase = (view.phase + 0.08) % (std::f32::consts::TAU);
                cx.notify();
            });
            if ok.is_err() {
                break;
            }
        })
        .detach();

        let init_op = hud.opacity;
        Self {
            state,
            hud,
            smooth_mic: 0.0,
            smooth_discord: 0.0,
            phase: 0.0,
            last_applied_opacity: init_op,
            is_dragging_vol: false,
            last_pos: None,
            pending_pos_save: None,
        }
    }

    fn update_vol_from_x(&mut self, click_x: f32, save_to_disk: bool) {
        let frac = ((click_x - 82.0) / 154.0).clamp(0.0, 1.0);
        let new_vol = (frac * 200.0).round() as u32;
        self.hud.volume = new_vol;
        if save_to_disk {
            self.state.set_replay_volume(new_vol);
        } else {
            self.state.set_replay_volume_live(new_vol);
        }
    }
}

impl Render for HudOverlayView {
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let h = &self.hud;
        let is_replay = h.mode == "REPLAY";
        let bg_card = rgba(0x0E1116EC);
        let border_col = if h.locked { rgb(0x232B37) } else { rgb(0x3DDCC4) };

        let mic_lvl = self.smooth_mic;
        let disc_lvl = self.smooth_discord;
        let phase = self.phase;
        let progress = (h.current_time / h.total_duration.max(1.0)).clamp(0.0, 1.0) as f32;
        let vol_pct = (h.volume as f32 / 200.0).clamp(0.0, 1.0);
        let status_dot = if is_replay {
            rgb(0x3DDCC4)
        } else if h.is_paused {
            rgb(0xF59E0B)
        } else {
            rgb(0xEB6372)
        };
        let status_lbl = if is_replay {
            if h.is_paused { "PAUSED" } else { "REPLAY" }
        } else if h.is_paused {
            "PAUSED"
        } else {
            "REC"
        };

        div()
            .id("hud-overlay-root")
            .w(px(350.0))
            .h(px(76.0))
            .rounded(px(10.0))
            .bg(bg_card)
            .border_1()
            .border_color(border_col)
            .font_family("Segoe UI")
            .flex()
            .items_center()
            .on_mouse_down(MouseButton::Right, |_, _, _| {
                // Never allow right-click on overlay
            })
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, window, _cx| {
                if this.hud.locked {
                    return;
                }
                let x = f32::from(ev.position.x);
                let y = f32::from(ev.position.y);
                let in_lock = x >= 306.0 && y <= 36.0;
                let in_vol = is_replay && x >= 72.0 && x <= 246.0 && y >= 38.0;
                if !in_lock && !in_vol {
                    window.start_window_move();
                }
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.is_dragging_vol {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        this.update_vol_from_x(f32::from(ev.position.x), false);
                        cx.notify();
                    } else {
                        this.is_dragging_vol = false;
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                if this.is_dragging_vol {
                    this.is_dragging_vol = false;
                    this.update_vol_from_x(f32::from(ev.position.x), true);
                    cx.notify();
                }
            }))
            // Left column (248px): Dual GradeX waveforms or Replay timeline + sound slider
            .child(
                div()
                    .w(px(248.0))
                    .h_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(6.0))
                    .child(if !is_replay {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            // Row 1: Discord 36-bar GradeX teal waveform
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .w(px(52.0))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0x9CA3AF))
                                            .child("Discord"),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .h(px(22.0))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(2.0))
                                            .children((0..36usize).map(|i| {
                                                let t = i as f32 / 36.0;
                                                let env = 1.0 - (t - 0.5).abs() * 0.65;
                                                let w1 = (t * 15.0 + phase * 1.4).sin() * 0.5 + 0.5;
                                                let w2 = (t * 7.0 - phase * 0.9).cos() * 0.35 + 0.65;
                                                let harmonic = (w1 * w2 * env).clamp(0.15, 1.0);
                                                let h_px = (3.0 + disc_lvl * harmonic * 19.0).clamp(3.0, 22.0);
                                                div().flex_1().h(px(h_px)).rounded(px(1.5)).bg(rgb(0x3DDCC4))
                                            })),
                                    ),
                            )
                            // Row 2: Mic 36-bar GradeX periwinkle/red waveform
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .w(px(52.0))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if h.is_discord_muted { rgb(0xEB6372) } else { rgb(0x9CA3AF) })
                                            .child(if h.is_discord_muted { "Muted" } else { "Mic" }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .h(px(22.0))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(2.0))
                                            .children((0..36usize).map(|i| {
                                                let t = i as f32 / 36.0;
                                                let env = 1.0 - (t - 0.5).abs() * 0.65;
                                                let w1 = (t * 17.0 + phase * 1.6).cos() * 0.5 + 0.5;
                                                let w2 = (t * 8.0 - phase * 1.1).sin() * 0.35 + 0.65;
                                                let harmonic = (w1 * w2 * env).clamp(0.15, 1.0);
                                                let lvl = if h.is_discord_muted { 0.0 } else { mic_lvl };
                                                let h_px = (3.0 + lvl * harmonic * 19.0).clamp(3.0, 22.0);
                                                let col = if h.is_discord_muted { rgb(0xEB6372) } else { rgb(0x8B93FF) };
                                                div().flex_1().h(px(h_px)).rounded(px(1.5)).bg(col)
                                            })),
                                    ),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            // 52-bar GradeX needle waveform
                            .child(
                                div()
                                    .h(px(24.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(1.5))
                                    .children((0..52usize).map(|i| {
                                        let frac = i as f32 / 52.0;
                                        let shape = (((i as f32 * 0.47).sin().abs() * 0.65) + 0.35).clamp(0.25, 1.0);
                                        let h_px = (4.0 + shape * 18.0).clamp(4.0, 22.0);
                                        let played = frac <= progress;
                                        div()
                                            .flex_1()
                                            .h(px(h_px))
                                            .rounded(px(1.5))
                                            .bg(if played { rgb(0x3DDCC4) } else { rgb(0x3C4655) })
                                    })),
                            )
                            // Sound label + interactive draggable volume slider
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .w(px(62.0))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if h.volume == 0 { rgb(0xEB6372) } else { rgb(0x9CA3AF) })
                                            .child(if h.volume == 0 {
                                                "Muted".to_string()
                                            } else {
                                                format!("Sound: {}%", h.volume)
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("hud-vol-slider")
                                            .flex_1()
                                            .h(px(12.0))
                                            .flex()
                                            .items_center()
                                            .cursor_pointer()
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                                this.is_dragging_vol = true;
                                                this.update_vol_from_x(f32::from(ev.position.x), true);
                                                cx.notify();
                                            }))
                                            .child(
                                                div()
                                                    .w_full()
                                                    .h(px(6.0))
                                                    .rounded(px(3.0))
                                                    .bg(rgb(0x232B37))
                                                    .child(div().h_full().w(gpui_kit::relative(vol_pct)).rounded(px(3.0)).bg(rgb(0x3DDCC4))),
                                            ),
                                    ),
                            )
                            .into_any_element()
                    }),
            )
            // Vertical divider (x = 250)
            .child(div().w(px(1.0)).h(px(54.0)).bg(rgb(0x232B37)))
            // Right column (~100px): Status pill + Lock toggle + Large timer
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .px(px(10.0))
                    .py(px(8.0))
                    .flex()
                    .flex_col()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(div().w(px(7.0)).h(px(7.0)).rounded(px(4.0)).bg(status_dot))
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(status_dot)
                                            .child(status_lbl),
                                    ),
                            )
                            .child(
                                div()
                                    .id("hud-lock-btn")
                                    .px(px(4.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .text_size(px(11.0))
                                    .text_color(rgb(0xCBD5E1))
                                    .cursor_pointer()
                                    .child(if h.locked { "🔒" } else { "🔓" })
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                        let next = !this.hud.locked;
                                        this.state.hud_locked.store(next, Ordering::SeqCst);
                                        if let Ok(mut cfg) = league_voice_recorder::config::AppConfig::load() {
                                            cfg.hud_locked = next;
                                            let _ = cfg.save();
                                        }
                                        #[cfg(windows)]
                                        {
                                            use raw_window_handle::HasWindowHandle;
                                            if let Ok(wh) = HasWindowHandle::window_handle(window) {
                                                if let raw_window_handle::RawWindowHandle::Win32(h) = wh.as_raw() {
                                                    app_backend::apply_overlay_win32_styles(h.hwnd.get(), next);
                                                }
                                            }
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .justify_center()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xF2F5F9))
                            .child(h.time_str.clone()),
                    ),
            )
    }
}
