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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use eframe::egui::{Context, FontFamily, FontId};

    /// Every non-ASCII character in the UI's string literals must have a glyph on
    /// desktop, where there is no browser font fallback (a missing one draws as a box).
    #[test]
    fn desktop_fonts_cover_every_symbol_the_ui_draws() {
        let mut symbols = std::collections::BTreeSet::new();
        let mut dirs = vec![std::path::PathBuf::from("src")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(path).unwrap();
                    for literal in text.split('"').skip(1).step_by(2) {
                        symbols.extend(literal.chars().filter(|c| !c.is_ascii()));
                    }
                }
            }
        }
        assert!(symbols.contains(&'♥'));
        let ctx = Context::default();
        super::apply(&ctx);
        ctx.run_ui(Default::default(), |_| {})
            .textures_delta
            .clear();
        let missing: Vec<char> = ctx.fonts_mut(|f| {
            symbols
                .iter()
                .copied()
                .filter(|&c| !f.has_glyph(&FontId::new(15.0, FontFamily::Proportional), c))
                .collect()
        });
        assert!(missing.is_empty(), "no glyph for {missing:?}");
    }
}
