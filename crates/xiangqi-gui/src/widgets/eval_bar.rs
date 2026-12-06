//! Red-relative heuristic evaluation, with placement following board orientation.

use eframe::egui::{self, pos2, vec2, Align2, FontId, Rect, Response, Sense, Stroke};
use xiangqi_engine::ScoreBound;

use crate::analysis::RedScore;
use crate::theme;

/// A narrow evaluation bar for a horizontal layout alongside the chessboard.
/// Unknown is deliberately neutral and carries no invented 50% evaluation.
pub fn show(ui: &mut egui::Ui, score: Option<RedScore>, flipped: bool) -> Response {
    let available = ui.available_size();
    let height = if available.y.is_finite() {
        available.y.max(0.0)
    } else {
        650.0
    };
    let width = if available.x.is_finite() {
        available.x.clamp(0.0, 50.0)
    } else {
        50.0
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let description = accessible_label(score, flipped);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Other, ui.is_enabled(), &description)
    });
    if ui.is_rect_visible(rect) && rect.width() > 0.0 && rect.height() > 0.0 {
        let painter = ui.painter_at(rect);
        let top_margin = rect.height().min(28.0);
        let bottom_margin = (rect.height() - top_margin).min(42.0);
        let bar = Rect::from_min_max(
            pos2(
                rect.center().x - width.min(22.0) / 2.0,
                rect.top() + top_margin,
            ),
            pos2(
                rect.center().x + width.min(22.0) / 2.0,
                rect.bottom() - bottom_margin,
            ),
        );
        if bar.height() > 0.0 {
            let rounding = 3.0_f32.min(bar.width() / 2.0).min(bar.height() / 2.0);
            painter.rect_filled(
                bar.translate(vec2(1.0, 2.0)),
                rounding,
                theme::SHADOW.gamma_multiply(0.08),
            );
            if let Some(score) = score {
                painter.rect_filled(bar, rounding, theme::CONTROL_BLACK);
                let red = red_segment(bar, score.red_probability(), flipped);
                if red.height() > 0.0 {
                    // Round only the rail ends; the score boundary stays level.
                    let top = if red.top() == bar.top() {
                        rounding
                    } else {
                        0.0
                    };
                    let bottom = if red.bottom() == bar.bottom() {
                        rounding
                    } else {
                        0.0
                    };
                    painter.rect_filled(
                        red,
                        egui::Rounding {
                            nw: top,
                            ne: top,
                            sw: bottom,
                            se: bottom,
                        },
                        theme::CONTROL_RED,
                    );
                }
                let mid_y = bar.center().y;
                painter.line_segment(
                    [pos2(bar.left(), mid_y), pos2(bar.right(), mid_y)],
                    Stroke::new(1.0, theme::SURFACE.gamma_multiply(0.5)),
                );
            } else {
                painter.rect_filled(bar, rounding, theme::BACKGROUND);
                painter.text(
                    bar.center(),
                    Align2::CENTER_CENTER,
                    "?",
                    FontId::proportional(18.0),
                    theme::MUTED,
                );
            }
            painter.rect_stroke(bar, rounding, Stroke::new(1.0, theme::BORDER));
        }
        let label = score.map_or_else(|| "未知".to_owned(), RedScore::label);
        let label_size = (width / (label.chars().count().max(1) as f32 * 0.65)).clamp(7.0, 14.0);
        painter.text(
            pos2(rect.center().x, rect.top() + top_margin / 2.0),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(label_size),
            theme::INK,
        );
        if rect.height() >= 70.0 {
            let percentage = score.map_or_else(
                || "待分析".to_owned(),
                |score| {
                    format!(
                        "红{}{:.0}%",
                        bound_prefix(score),
                        score.red_probability() * 100.0
                    )
                },
            );
            painter.text(
                pos2(rect.center().x, rect.bottom() - 28.0),
                Align2::CENTER_CENTER,
                percentage,
                FontId::proportional(11.0),
                theme::INK,
            );
            painter.text(
                pos2(rect.center().x, rect.bottom() - 11.0),
                Align2::CENTER_CENTER,
                "启发式",
                FontId::proportional(10.0),
                theme::MUTED,
            );
        }
    }
    response.on_hover_text(description)
}

fn red_segment(bar: Rect, probability: f64, flipped: bool) -> Rect {
    let height = bar.height() * probability.clamp(0.0, 1.0) as f32;
    if flipped {
        Rect::from_min_max(bar.min, pos2(bar.right(), bar.top() + height))
    } else {
        Rect::from_min_max(pos2(bar.left(), bar.bottom() - height), bar.max)
    }
}

fn bound_prefix(score: RedScore) -> &'static str {
    match score.bound {
        ScoreBound::Exact => "",
        ScoreBound::Lower => "≥",
        ScoreBound::Upper => "≤",
    }
}

fn accessible_label(score: Option<RedScore>, flipped: bool) -> String {
    let placement = if flipped {
        "红方在上"
    } else {
        "红方在下"
    };
    match score {
        Some(score) => format!(
            "红方视角评分 {}；红方启发式胜率 {}{:.1}%；{placement}。\n\
             厘兵值 cp 按 1 / (1 + exp(-cp / 400)) 换算；杀棋按红方胜负填满或清空。\n\
             这是评分的启发式映射，不是经统计校准的实际胜率；≥/≤ 表示引擎给出的界限。",
            score.label(),
            bound_prefix(score),
            score.red_probability() * 100.0
        ),
        None => format!("评分未知，等待当前局面的引擎评分；{placement}。尚无胜率估算。"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xiangqi_core::Color;
    use xiangqi_engine::Score;

    #[test]
    fn red_segment_tracks_board_orientation_without_changing_probability() {
        let rect = Rect::from_min_max(pos2(10.0, 20.0), pos2(30.0, 420.0));
        let normal = red_segment(rect, 0.75, false);
        let flipped = red_segment(rect, 0.75, true);
        assert_eq!(normal.height(), 300.0);
        assert_eq!(flipped.height(), 300.0);
        assert_eq!(normal.bottom(), rect.bottom());
        assert_eq!(normal.top(), 120.0);
        assert_eq!(flipped.top(), rect.top());
        assert_eq!(flipped.bottom(), 320.0);
        for flipped in [false, true] {
            assert_eq!(red_segment(rect, 0.0, flipped).height(), 0.0);
            assert_eq!(red_segment(rect, 1.0, flipped), rect);
        }
    }

    #[test]
    fn accessible_labels_identify_unknown_bounds_and_heuristic_mapping() {
        let unknown = accessible_label(None, false);
        assert!(unknown.contains("评分未知"));
        assert!(!unknown.contains('%'));
        let score = RedScore::from_engine(Score::Cp(400), ScoreBound::Lower, Color::Black);
        let normal = accessible_label(Some(score), false);
        let flipped = accessible_label(Some(score), true);
        assert!(normal.contains("≤-4.00"));
        assert!(normal.contains("≤26.9%"));
        assert!(normal.contains("启发式"));
        assert!(normal.contains("exp(-cp / 400)"));
        assert!(normal.contains("红方在下"));
        assert!(flipped.contains("红方在上"));
        assert!(flipped.contains("≤26.9%"));
    }

    #[test]
    fn widget_uses_available_height_and_a_narrow_width() {
        for score in [
            None,
            Some(RedScore::from_engine(
                Score::Mate(0),
                ScoreBound::Exact,
                Color::Black,
            )),
        ] {
            let ctx = egui::Context::default();
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 500.0))),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let available_height = ui.available_height();
                        let response = show(ui, score, false);
                        assert_eq!(response.rect.width(), 50.0);
                        assert_eq!(response.rect.height(), available_height);
                    });
                },
            );
        }
    }
}
