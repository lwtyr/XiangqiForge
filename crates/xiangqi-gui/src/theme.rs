//! Shared warm ivory, cinnabar and ink styling for the app and vector board.

use eframe::egui::{self, Color32, FontId, RichText, Stroke};

pub(crate) const BACKGROUND: Color32 = Color32::from_rgb(246, 241, 232);
pub(crate) const SURFACE: Color32 = Color32::from_rgb(255, 252, 245);
pub(crate) const INK: Color32 = Color32::from_rgb(54, 46, 39);
pub(crate) const MUTED: Color32 = Color32::from_rgb(112, 99, 83);
pub(crate) const BORDER: Color32 = Color32::from_rgb(211, 196, 176);
pub(crate) const ACCENT: Color32 = Color32::from_rgb(155, 62, 46);
pub(crate) const GREEN: Color32 = Color32::from_rgb(44, 108, 85);
pub(crate) const ERROR: Color32 = Color32::from_rgb(177, 50, 43);

// The same side colors identify controls, pieces and evaluation segments.
pub(crate) const CONTROL_RED: Color32 = ACCENT;
pub(crate) const CONTROL_BLACK: Color32 = Color32::from_rgb(52, 51, 49);
pub(crate) const PV_PRIMARY: Color32 = GREEN;
pub(crate) const PV_SECONDARY: Color32 = Color32::from_rgb(64, 101, 119);
pub(crate) const PV_TERTIARY: Color32 = Color32::from_rgb(139, 103, 50);

pub(crate) const BOARD_FRAME: Color32 = Color32::from_rgb(104, 69, 46);
pub(crate) const BOARD_TRIM: Color32 = Color32::from_rgb(173, 130, 84);
pub(crate) const BOARD_WOOD: Color32 = Color32::from_rgb(237, 215, 179);
pub(crate) const BOARD_LIGHT: Color32 = Color32::from_rgb(250, 231, 198);
pub(crate) const BOARD_GRAIN: Color32 = Color32::from_rgb(136, 93, 52);
pub(crate) const BOARD_INK: Color32 = Color32::from_rgb(111, 77, 47);
pub(crate) const BOARD_LAST_MOVE: Color32 = PV_SECONDARY;
pub(crate) const BOARD_SELECTION: Color32 = GREEN;
pub(crate) const BOARD_CHECK: Color32 = ERROR;

pub(crate) const PIECE_FACE: Color32 = Color32::from_rgb(255, 245, 221);
pub(crate) const PIECE_LIGHT: Color32 = Color32::from_rgb(255, 252, 240);
pub(crate) const PIECE_BEVEL: Color32 = Color32::from_rgb(229, 202, 157);
pub(crate) const PIECE_EDGE: Color32 = Color32::from_rgb(201, 166, 115);
pub(crate) const PIECE_RIM: Color32 = Color32::from_rgb(145, 104, 62);
pub(crate) const PIECE_RED: Color32 = CONTROL_RED;
pub(crate) const PIECE_BLACK: Color32 = CONTROL_BLACK;
pub(crate) const SHADOW: Color32 = Color32::from_rgb(54, 37, 25);

const CONTROL_FILL: Color32 = Color32::from_rgb(243, 235, 222);
const CONTROL_HOVER: Color32 = Color32::from_rgb(237, 223, 202);
const CONTROL_ACTIVE: Color32 = Color32::from_rgb(226, 204, 175);
const SELECTED_FILL: Color32 = Color32::from_rgb(235, 214, 188);

pub(crate) fn install_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::light();
    // Let selected widgets use their foreground color instead of overriding it.
    style.visuals.override_text_color = None;
    style.visuals.panel_fill = BACKGROUND;
    style.visuals.window_fill = SURFACE;
    style.visuals.extreme_bg_color = SURFACE;
    style.visuals.faint_bg_color = BACKGROUND;
    style.visuals.code_bg_color = CONTROL_FILL;
    style.visuals.hyperlink_color = ACCENT;
    style.visuals.warn_fg_color = ACCENT;
    style.visuals.error_fg_color = ERROR;
    style.visuals.selection.bg_fill = SELECTED_FILL;
    style.visuals.selection.stroke = Stroke::new(1.5, ACCENT);
    style.visuals.window_rounding = egui::Rounding::same(8.0);
    style.visuals.menu_rounding = egui::Rounding::same(6.0);
    style.visuals.window_stroke = Stroke::new(1.0, BORDER);
    style.visuals.window_shadow = egui::epaint::Shadow {
        offset: egui::vec2(0.0, 3.0),
        blur: 12.0,
        spread: 0.0,
        color: SHADOW.gamma_multiply(0.14),
    };
    style.visuals.popup_shadow = egui::epaint::Shadow {
        offset: egui::vec2(0.0, 2.0),
        blur: 8.0,
        spread: 0.0,
        color: SHADOW.gamma_multiply(0.12),
    };
    for visual in [
        &mut style.visuals.widgets.noninteractive,
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
        &mut style.visuals.widgets.open,
    ] {
        visual.rounding = egui::Rounding::same(6.0);
        visual.bg_stroke = Stroke::new(1.0, BORDER);
        visual.fg_stroke.color = INK;
        visual.bg_fill = CONTROL_FILL;
        visual.weak_bg_fill = CONTROL_FILL;
        visual.expansion = 0.0;
    }
    // egui fades disabled paint halfway toward this tone. A deeper neutral
    // retains readable labels and distinguishes disabled controls from ivory.
    style.visuals.widgets.noninteractive.weak_bg_fill = Color32::from_rgb(180, 160, 135);
    style.visuals.widgets.hovered.bg_fill = CONTROL_HOVER;
    style.visuals.widgets.hovered.weak_bg_fill = CONTROL_HOVER;
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, MUTED);
    style.visuals.widgets.active.bg_fill = CONTROL_ACTIVE;
    style.visuals.widgets.active.weak_bg_fill = CONTROL_ACTIVE;
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.5, ACCENT);
    style.visuals.widgets.open.bg_fill = SELECTED_FILL;
    style.visuals.widgets.open.weak_bg_fill = SELECTED_FILL;
    style.visuals.widgets.open.bg_stroke = Stroke::new(1.0, ACCENT);
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.interact_size.y = 33.0;
    style.spacing.slider_width = 130.0;
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(15.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(12.0));
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, FontId::monospace(12.5));
    // eframe queues the OS theme until the first frame, after app creation.
    // set_style only replaces the active slot (initially the dark fallback).
    // Keep this app's warm palette and sizing in both slots so system or
    // explicit theme changes cannot select egui's untouched default style.
    ctx.set_style_of(egui::Theme::Light, style.clone());
    ctx.set_style_of(egui::Theme::Dark, style);
}

pub(crate) fn card() -> egui::Frame {
    egui::Frame::none()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .rounding(8.0)
        .inner_margin(12.0)
        .shadow(egui::epaint::Shadow {
            offset: egui::vec2(0.0, 1.0),
            blur: 4.0,
            spread: 0.0,
            color: SHADOW.gamma_multiply(0.06),
        })
}

pub(crate) fn primary_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).color(SURFACE))
        .fill(ACCENT)
        .min_size(egui::vec2(0.0, 33.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Theme, ThemePreference};

    #[test]
    fn warm_style_survives_native_system_theme_startup_and_later_switches() {
        let ctx = egui::Context::default();
        // The app creator installs before eframe delivers its first RawInput.
        assert_eq!(ctx.system_theme(), None);
        assert_eq!(ctx.theme(), Theme::Dark);
        install_style(&ctx);

        for (preference, system_theme, expected_theme) in [
            (ThemePreference::System, Some(Theme::Light), Theme::Light),
            (ThemePreference::System, Some(Theme::Dark), Theme::Dark),
            (ThemePreference::System, Some(Theme::Light), Theme::Light),
            (ThemePreference::Dark, Some(Theme::Light), Theme::Dark),
            (ThemePreference::Light, Some(Theme::Dark), Theme::Light),
            (ThemePreference::System, None, Theme::Dark),
        ] {
            ctx.set_theme(preference);
            let _ = ctx.run(
                egui::RawInput {
                    system_theme,
                    ..Default::default()
                },
                |ctx| {
                    assert_eq!(ctx.theme(), expected_theme);
                    let style = ctx.style();
                    assert!(!style.visuals.dark_mode);
                    assert_eq!(style.visuals.panel_fill, BACKGROUND);
                    assert_eq!(style.visuals.selection.bg_fill, SELECTED_FILL);
                    assert_eq!(style.visuals.selection.stroke.color, ACCENT);
                    assert_eq!(style.visuals.widgets.inactive.weak_bg_fill, CONTROL_FILL);
                    assert_eq!(style.spacing.interact_size.y, 33.0);
                    assert_eq!(
                        style.text_styles[&egui::TextStyle::Body],
                        FontId::proportional(15.0),
                    );
                    assert_eq!(
                        style.text_styles[&egui::TextStyle::Button],
                        FontId::proportional(14.0),
                    );
                },
            );
        }
    }
}
