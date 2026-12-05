use gpui_kit::{Hsla, rgb};
use league_voice_recorder::i18n;

#[derive(Clone, Copy)]
pub struct HextechTheme {
    pub is_dark: bool,
    pub bg_main: Hsla,
    pub bg_card: Hsla,
    pub bg_card_inner: Hsla,
    pub bg_terminal: Hsla,
    pub bg_input: Hsla,
    pub bg_hover: Hsla,
    pub border: Hsla,
    pub border_inner: Hsla,
    pub text_main: Hsla,
    pub text_muted: Hsla,
    pub text_setting_lbl: Hsla,
    pub teal_accent: Hsla,
    pub teal_btn: Hsla,
    pub teal_hover: Hsla,
    pub blue_btn: Hsla,
    pub blue_hover: Hsla,
    pub indigo_btn: Hsla,
    pub indigo_hover: Hsla,
    pub red_btn: Hsla,
    pub red_hover: Hsla,
    pub green_text: Hsla,
    pub amber_text: Hsla,
    pub red_text: Hsla,
    pub cyan_text: Hsla,
}

impl HextechTheme {
    pub fn from_dark(is_dark: bool) -> Self {
        if is_dark {
            Self {
                is_dark: true,
                bg_main: rgb(0x0B1120).into(),
                bg_card: rgb(0x131C31).into(),
                bg_card_inner: rgb(0x0F172A).into(),
                bg_terminal: rgb(0x070B14).into(),
                bg_input: rgb(0x0A101D).into(),
                bg_hover: rgb(0x1E293B).into(),
                border: rgb(0x1E293B).into(),
                border_inner: rgb(0x1E293B).into(),
                text_main: rgb(0xF1F5F9).into(),
                text_muted: rgb(0x94A3B8).into(),
                text_setting_lbl: rgb(0xCBD5E1).into(),
                teal_accent: rgb(0x3DDCC4).into(),
                teal_btn: rgb(0x0D9488).into(),
                teal_hover: rgb(0x0F766E).into(),
                blue_btn: rgb(0x2563EB).into(),
                blue_hover: rgb(0x1D4ED8).into(),
                indigo_btn: rgb(0x4F46E5).into(),
                indigo_hover: rgb(0x4338CA).into(),
                red_btn: rgb(0xDC2626).into(),
                red_hover: rgb(0xB91C1C).into(),
                green_text: rgb(0x10B981).into(),
                amber_text: rgb(0xFBBF24).into(),
                red_text: rgb(0xFCA5A5).into(),
                cyan_text: rgb(0x38BDF8).into(),
            }
        } else {
            Self {
                is_dark: false,
                bg_main: rgb(0xF1F5F9).into(),
                bg_card: rgb(0xFFFFFF).into(),
                bg_card_inner: rgb(0xF8FAFC).into(),
                bg_terminal: rgb(0xF8FAFC).into(),
                bg_input: rgb(0xFFFFFF).into(),
                bg_hover: rgb(0xE2E8F0).into(),
                border: rgb(0xCBD5E1).into(),
                border_inner: rgb(0xE2E8F0).into(),
                text_main: rgb(0x0F172A).into(),
                text_muted: rgb(0x64748B).into(),
                text_setting_lbl: rgb(0x334155).into(),
                teal_accent: rgb(0x0891B2).into(),
                teal_btn: rgb(0x0D9488).into(),
                teal_hover: rgb(0x0F766E).into(),
                blue_btn: rgb(0x2563EB).into(),
                blue_hover: rgb(0x1D4ED8).into(),
                indigo_btn: rgb(0x4F46E5).into(),
                indigo_hover: rgb(0x4338CA).into(),
                red_btn: rgb(0xDC2626).into(),
                red_hover: rgb(0xB91C1C).into(),
                green_text: rgb(0x059669).into(),
                amber_text: rgb(0xD97706).into(),
                red_text: rgb(0xDC2626).into(),
                cyan_text: rgb(0x0284C7).into(),
            }
        }
    }
}

pub fn tr(key: &str) -> String {
    i18n::t(key)
}

pub fn tr_params(key: &str, params: &[(&str, &str)]) -> String {
    i18n::t_with(key, params)
}
