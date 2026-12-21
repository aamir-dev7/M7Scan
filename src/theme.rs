use crate::settings::Appearance;
use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, Theme, ThemePreference};

#[derive(Clone, Copy)]
pub struct Palette {
    pub accent: Color32,
    pub accent_text: Color32,
    pub card_bg: Color32,
    pub card_border: Color32,
    pub muted: Color32,
    pub success: Color32,
    pub success_bg: Color32,
    pub warning: Color32,
    pub warning_bg: Color32,
    pub danger: Color32,
    pub danger_bg: Color32,
    pub diff_old_bg: Color32,
    pub diff_old_fg: Color32,
    pub diff_new_bg: Color32,
    pub diff_new_fg: Color32,
}

pub fn palette(ui: &egui::Ui) -> Palette {
    if ui.visuals().dark_mode {
        Palette {
            accent: Color32::from_rgb(20, 184, 166),
            accent_text: Color32::from_rgb(10, 22, 22),
            card_bg: Color32::from_rgb(22, 24, 28),
            card_border: Color32::from_rgb(44, 49, 58),
            muted: Color32::from_rgb(148, 156, 168),
            success: Color32::from_rgb(52, 211, 153),
            success_bg: Color32::from_rgb(16, 48, 38),
            warning: Color32::from_rgb(251, 191, 36),
            warning_bg: Color32::from_rgb(52, 40, 16),
            danger: Color32::from_rgb(248, 113, 113),
            danger_bg: Color32::from_rgb(56, 24, 24),
            diff_old_bg: Color32::from_rgb(76, 29, 29),
            diff_old_fg: Color32::from_rgb(254, 202, 202),
            diff_new_bg: Color32::from_rgb(20, 62, 44),
            diff_new_fg: Color32::from_rgb(187, 247, 208),
        }
    } else {
        Palette {
            accent: Color32::from_rgb(15, 118, 110),
            accent_text: Color32::WHITE,
            card_bg: Color32::WHITE,
            card_border: Color32::from_rgb(222, 226, 232),
            muted: Color32::from_rgb(98, 108, 122),
            success: Color32::from_rgb(21, 128, 61),
            success_bg: Color32::from_rgb(220, 252, 231),
            warning: Color32::from_rgb(180, 83, 9),
            warning_bg: Color32::from_rgb(254, 243, 199),
            danger: Color32::from_rgb(185, 28, 28),
            danger_bg: Color32::from_rgb(254, 226, 226),
            diff_old_bg: Color32::from_rgb(254, 226, 226),
            diff_old_fg: Color32::from_rgb(153, 27, 27),
            diff_new_bg: Color32::from_rgb(220, 252, 231),
            diff_new_fg: Color32::from_rgb(22, 101, 52),
        }
    }
}

pub fn apply_theme(ctx: &egui::Context, appearance: Appearance) {
    ctx.style_mut_of(Theme::Light, |style| {
        style.visuals = egui::Visuals::light();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        style.visuals.panel_fill = Color32::from_rgb(244, 246, 249);
        style.visuals.window_fill = Color32::from_rgb(250, 251, 253);
        style.visuals.extreme_bg_color = Color32::WHITE;
        style.visuals.faint_bg_color = Color32::from_rgb(235, 239, 245);
        style.visuals.selection.bg_fill = Color32::from_rgb(15, 118, 110);
        style.visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        style.visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
        style.visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
        style.visuals.widgets.active.corner_radius = CornerRadius::same(6);
    });
    ctx.style_mut_of(Theme::Dark, |style| {
        style.visuals = egui::Visuals::dark();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        style.visuals.panel_fill = Color32::from_rgb(15, 17, 20);
        style.visuals.window_fill = Color32::from_rgb(18, 20, 24);
        style.visuals.extreme_bg_color = Color32::from_rgb(11, 13, 16);
        style.visuals.faint_bg_color = Color32::from_rgb(26, 29, 35);
        style.visuals.selection.bg_fill = Color32::from_rgb(20, 184, 166);
        style.visuals.selection.stroke = Stroke::new(1.0, Color32::from_rgb(10, 22, 22));
        style.visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
        style.visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
        style.visuals.widgets.active.corner_radius = CornerRadius::same(6);
    });
    ctx.options_mut(|options| {
        options.theme_preference = match appearance {
            Appearance::System => ThemePreference::System,
            Appearance::Light => ThemePreference::Light,
            Appearance::Dark => ThemePreference::Dark,
        };
        options.fallback_theme = Theme::Light;
        options.sync_window_theme = true;
    });
}

pub fn card_frame(ui: &egui::Ui) -> egui::Frame {
    let p = palette(ui);
    egui::Frame::new()
        .fill(p.card_bg)
        .stroke(Stroke::new(1.0, p.card_border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::same(12))
}

pub fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().strong().color(fg));
        });
}

pub fn kpi_card(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    let p = palette(ui);
    egui::Frame::new()
        .fill(p.card_bg)
        .stroke(Stroke::new(1.0, p.card_border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_width(105.0);
            ui.label(RichText::new(label).small().color(p.muted));
            ui.label(RichText::new(value).size(18.0).strong().color(color));
        });
}

pub fn highlighted_diff_job(
    text: &str,
    terms: &[String],
    normal_color: Color32,
    hl_fg: Color32,
    hl_bg: Color32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let normal_fmt = egui::TextFormat {
        font_id: egui::FontId::monospace(12.0),
        color: normal_color,
        ..Default::default()
    };
    let hl_fmt = egui::TextFormat {
        font_id: egui::FontId::monospace(12.0),
        color: hl_fg,
        background: hl_bg,
        ..Default::default()
    };
    if terms.is_empty() || text.is_empty() {
        job.append(text, 0.0, normal_fmt);
        return job;
    }
    let mut cursor = 0usize;
    while cursor < text.len() {
        let mut best: Option<(usize, usize)> = None;
        for term in terms {
            if term.is_empty() {
                continue;
            }
            if let Some(rel) = text[cursor..].find(term.as_str()) {
                let start = cursor + rel;
                let end = start + term.len();
                match best {
                    None => best = Some((start, end)),
                    Some((bs, be)) if start < bs || (start == bs && end > be) => {
                        best = Some((start, end));
                    }
                    _ => {}
                }
            }
        }
        let Some((start, end)) = best else {
            job.append(&text[cursor..], 0.0, normal_fmt.clone());
            break;
        };
        if start > cursor {
            job.append(&text[cursor..start], 0.0, normal_fmt.clone());
        }
        job.append(&text[start..end], 0.0, hl_fmt.clone());
        cursor = end;
    }
    job
}
