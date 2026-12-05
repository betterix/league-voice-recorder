use std::sync::Arc;

use gpui_kit::*;

use crate::app_backend;

pub struct TrayToastView {
    pub title: String,
    pub subtitle: String,
    pub icon: Arc<gpui_kit::Image>,
}

impl TrayToastView {
    pub fn new() -> Self {
        let icon = Arc::new(gpui_kit::Image::from_bytes(
            gpui_kit::ImageFormat::Png,
            include_bytes!("../../assets/icon.png").to_vec(),
        ));
        Self {
            title: league_voice_recorder::i18n::t("app.title"),
            subtitle: league_voice_recorder::i18n::t("tray.minimized_notification"),
            icon,
        }
    }
}

impl Render for TrayToastView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("tray-toast-card")
            .w(px(360.0))
            .h(px(76.0))
            .rounded(px(12.0))
            .bg(rgb(0x0B1120))
            .border_1()
            .border_color(rgb(0xC89B3C))
            .px(px(14.0))
            .py(px(12.0))
            .font_family("Segoe UI")
            .flex()
            .items_center()
            .gap(px(12.0))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, window, _| {
                #[cfg(windows)]
                {
                    let main_h = app_backend::MAIN_HWND.load(std::sync::atomic::Ordering::SeqCst);
                    app_backend::show_or_hide_hwnd(main_h, true);
                }
                window.remove_window();
            })
            .child(
                img(self.icon.clone())
                    .w(px(36.0))
                    .h(px(36.0))
                    .rounded(px(8.0)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(3.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xC89B3C))
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgb(0xCBD5E1))
                            .child(self.subtitle.clone()),
                    ),
            )
    }
}
