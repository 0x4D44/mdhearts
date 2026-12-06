//! Visual style for panels and dialogs.

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, TextStyle, Visuals};

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, visuals());
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (
                TextStyle::Heading,
                FontId::new(22.0, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(15.0, FontFamily::Proportional)),
            (
                TextStyle::Monospace,
                FontId::new(14.0, FontFamily::Monospace),
            ),
            (
                TextStyle::Button,
                FontId::new(15.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Small,
                FontId::new(12.0, FontFamily::Proportional),
            ),
        ]
        .into();
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.item_spacing = egui::vec2(8.0, 7.0);
    });
}

fn visuals() -> Visuals {
    let mut v = Visuals::dark();
    v.panel_fill = Color32::from_rgb(24, 30, 27);
    v.window_fill = Color32::from_rgb(28, 36, 32);
    v.extreme_bg_color = Color32::from_rgb(16, 21, 18);
    v.window_corner_radius = CornerRadius::same(10);
    v.selection.bg_fill = Color32::from_rgb(40, 120, 70);
    v.hyperlink_color = Color32::from_rgb(120, 200, 255);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(52, 70, 60);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(38, 50, 44);
    v
}
