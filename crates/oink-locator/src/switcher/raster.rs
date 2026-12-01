// SPDX-License-Identifier: GPL-3.0-only

//! 任务切换器 HUD 面板的纯 Rust CPU 光栅化器（支持系统字体、高亮选中环与实况 JPEG 缩略图嵌绘）。

use oink_foundation::Rect;

use super::{Frame, SwitcherCard, SwitcherThumbnail, SwitcherView};
use crate::raster::{Canvas, Color};
use crate::text::{Pen, TextRaster, width};

const MAX_VISIBLE_CARDS: usize = 5;

fn visible_window(total: usize, selected: usize) -> (usize, usize) {
    if total <= MAX_VISIBLE_CARDS {
        return (0, total);
    }
    let clamped = selected.min(total - 1);
    let half = MAX_VISIBLE_CARDS / 2;
    let start = clamped.saturating_sub(half).min(total - MAX_VISIBLE_CARDS);
    (start, start + MAX_VISIBLE_CARDS)
}

fn truncate_text(font: &dyn TextRaster, cap: f64, bold: bool, text: &str, max_width: f64) -> String {
    if width(font, cap, text, bold) <= max_width {
        return text.to_owned();
    }
    let mut out = String::new();
    let ellipsis = "...";
    let ellipsis_w = width(font, cap, ellipsis, bold);
    for ch in text.chars() {
        out.push(ch);
        if width(font, cap, &out, bold) + ellipsis_w > max_width {
            out.pop();
            break;
        }
    }
    out.push_str(ellipsis);
    out
}

fn blit_thumbnail(
    canvas: &mut Canvas,
    thumb: &SwitcherThumbnail,
    dst_x: f64,
    dst_y: f64,
    dst_w: f64,
    dst_h: f64,
    radius: f64,
) {
    if thumb.width == 0 || thumb.height == 0 || thumb.pixels.is_empty() || dst_w <= 1.0 || dst_h <= 1.0 {
        return;
    }
    // 等比适应填充预览框，保留完整远端桌面画面。
    let src_aspect = f64::from(thumb.width) / f64::from(thumb.height);
    let dst_aspect = dst_w / dst_h;
    let (fit_w, fit_h) = if src_aspect > dst_aspect {
        (dst_w, dst_w / src_aspect)
    } else {
        (dst_h * src_aspect, dst_h)
    };
    let fit_x = dst_x + (dst_w - fit_w) * 0.5;
    let fit_y = dst_y + (dst_h - fit_h) * 0.5;

    let x0 = (fit_x.floor().max(0.0) as usize).min(canvas.w);
    let y0 = (fit_y.floor().max(0.0) as usize).min(canvas.h);
    let x1 = ((fit_x + fit_w).ceil().max(0.0) as usize).min(canvas.w);
    let y1 = ((fit_y + fit_h).ceil().max(0.0) as usize).min(canvas.h);

    let r = radius.min(dst_w * 0.5).min(dst_h * 0.5).max(0.0);
    let cx = dst_x + dst_w * 0.5;
    let cy = dst_y + dst_h * 0.5;
    let hx = dst_w * 0.5 - r;
    let hy = dst_h * 0.5 - r;

    for y in y0..y1 {
        let py = y as f64 + 0.5;
        let v = ((py - fit_y) / fit_h).clamp(0.0, 0.9999);
        let sy = (v * f64::from(thumb.height)) as usize;
        let src_row = &thumb.pixels[sy * usize::from(thumb.width)..];
        for x in x0..x1 {
            let px = x as f64 + 0.5;
            let qx = (px - cx).abs() - hx;
            let qy = (py - cy).abs() - hy;
            let sd = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
            if sd > 0.0 {
                continue;
            }
            let u = ((px - fit_x) / fit_w).clamp(0.0, 0.9999);
            let sx = (u * f64::from(thumb.width)) as usize;
            canvas.px[y * canvas.w + x] = src_row[sx];
        }
    }
}

struct CardStyle {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    unit: f64,
    selected: bool,
    dark: bool,
    accent: Color,
}

fn draw_card(canvas: &mut Canvas, font: &dyn TextRaster, card: &SwitcherCard, st: &CardStyle) {
    let CardStyle {
        x,
        y,
        w: card_w,
        h: card_h,
        unit,
        selected,
        dark,
        accent,
    } = *st;
    let radius = 12.0 * unit;
    if selected {
        canvas.round_rect(
            x - 2.5 * unit,
            y - 2.5 * unit,
            card_w + 5.0 * unit,
            card_h + 5.0 * unit,
            radius + 2.5 * unit,
            accent.alpha(0.95),
        );
    }
    let card_bg = if dark {
        if selected {
            Color::rgb(46.0, 52.0, 66.0).alpha(0.96)
        } else {
            Color::rgb(34.0, 37.0, 46.0).alpha(0.92)
        }
    } else if selected {
        Color::rgb(255.0, 255.0, 255.0).alpha(0.98)
    } else {
        Color::rgb(236.0, 239.0, 245.0).alpha(0.92)
    };
    canvas.round_rect(x, y, card_w, card_h, radius, card_bg);

    let inner_pad = 10.0 * unit;
    let thumb_x = x + inner_pad;
    let thumb_y = y + inner_pad;
    let thumb_w = card_w - inner_pad * 2.0;
    let thumb_h = 84.0 * unit;
    let thumb_r = 8.0 * unit;
    let well_bg = if dark {
        Color::rgb(16.0, 18.0, 24.0)
    } else {
        Color::rgb(28.0, 32.0, 42.0)
    };
    canvas.round_rect(thumb_x, thumb_y, thumb_w, thumb_h, thumb_r, well_bg);

    if let Some(thumb) = &card.thumbnail {
        blit_thumbnail(canvas, thumb, thumb_x, thumb_y, thumb_w, thumb_h, thumb_r);
    } else {
        // 无缩略图时绘制极简显示器占位框。
        let monitor_w = thumb_w * 0.44;
        let monitor_h = thumb_h * 0.48;
        let mx = thumb_x + (thumb_w - monitor_w) * 0.5;
        let my = thumb_y + (thumb_h - monitor_h) * 0.45;
        canvas.round_rect(
            mx,
            my,
            monitor_w,
            monitor_h,
            4.0 * unit,
            Color::rgb(52.0, 58.0, 74.0).alpha(0.9),
        );
        canvas.round_rect(
            mx + 3.0 * unit,
            my + 3.0 * unit,
            monitor_w - 6.0 * unit,
            monitor_h - 6.0 * unit,
            2.5 * unit,
            accent.alpha(0.28),
        );
        canvas.round_rect(
            thumb_x + thumb_w * 0.5 - 12.0 * unit,
            my + monitor_h + 4.0 * unit,
            24.0 * unit,
            3.0 * unit,
            1.5 * unit,
            Color::rgb(110.0, 118.0, 136.0).alpha(0.85),
        );
    }

    // 右上角模式胶囊徽标。
    if !card.mode_badge.is_empty() {
        let badge_cap = 9.0 * unit;
        let badge_text = truncate_text(font, badge_cap, true, &card.mode_badge, thumb_w * 0.65);
        let tw = width(font, badge_cap, &badge_text, true);
        let bw = tw + 12.0 * unit;
        let bh = 18.0 * unit;
        let bx = thumb_x + thumb_w - bw - 6.0 * unit;
        let by = thumb_y + 6.0 * unit;
        canvas.round_rect(
            bx,
            by,
            bw,
            bh,
            bh * 0.5,
            Color::rgb(14.0, 16.0, 22.0).alpha(0.84),
        );
        let mut pen = Pen::new(canvas, font);
        pen.centered(
            bx + bw * 0.5,
            by + (bh - badge_cap) * 0.5,
            badge_cap,
            &badge_text,
            true,
            Color::rgb(245.0, 247.0, 252.0),
        );
    }

    // 当前活跃焦点绿/主色指示点。
    if card.active {
        canvas.disc(
            thumb_x + 11.0 * unit,
            thumb_y + 11.0 * unit,
            4.5 * unit,
            |_, _, _| accent,
        );
    }

    let name_cap = 11.5 * unit;
    let label = truncate_text(font, name_cap, selected, &card.name, thumb_w);
    let label_color = if dark {
        Color::rgb(242.0, 245.0, 250.0)
    } else {
        Color::rgb(24.0, 28.0, 36.0)
    };
    let label_y = thumb_y + thumb_h + 12.0 * unit;
    let mut pen = Pen::new(canvas, font);
    pen.centered(
        x + card_w * 0.5,
        label_y,
        name_cap,
        &label,
        selected,
        label_color,
    );
}

/// 将 [`SwitcherView`] 光栅化为单一居中的顶层透明帧；屏幕无效或无卡片时返回 `None`。
pub(super) fn raster(view: &SwitcherView, font: &dyn TextRaster) -> Option<Frame> {
    if view.cards.is_empty()
        || !view.screen.w.is_finite()
        || !view.screen.h.is_finite()
        || view.screen.w <= 0.0
        || view.screen.h <= 0.0
    {
        return None;
    }

    let ppu = view.pixels_per_unit.max(1.0);
    let base_unit = super::platform::annotation_unit(view.screen);
    let (start, end) = visible_window(view.cards.len(), view.selected);
    let visible = &view.cards[start..end];
    let n = visible.len();

    let raw_w = 20.0 * 2.0 + (n as f64) * 168.0 + ((n.saturating_sub(1)) as f64) * 12.0;
    let fit_scale = ((view.screen.w * 0.88) / (raw_w * base_unit)).min(1.0);
    let unit = base_unit * fit_scale;

    let card_w = 168.0 * unit;
    let card_h = 130.0 * unit;
    let gap = 12.0 * unit;
    let pad = 20.0 * unit;
    let shadow_pad = 8.0 * unit;
    let footer_h = if view.footer_hint.is_empty() {
        26.0 * unit
    } else {
        38.0 * unit
    };

    let box_w = pad * 2.0 + (n as f64) * card_w + ((n.saturating_sub(1)) as f64) * gap;
    let box_h = pad + card_h + footer_h + pad * 0.45;
    let total_w = (box_w + shadow_pad * 2.0).min(view.screen.w);
    let total_h = (box_h + shadow_pad * 2.0).min(view.screen.h);

    let bx = (view.screen.center().x - total_w * 0.5)
        .max(view.screen.x)
        .min(view.screen.x + view.screen.w - total_w);
    let by = (view.screen.y + view.screen.h * 0.42 - total_h * 0.5)
        .max(view.screen.y)
        .min(view.screen.y + view.screen.h - total_h);
    let bounds = Rect::new(bx, by, total_w, total_h);

    let px_w = (total_w * ppu).round().max(1.0) as usize;
    let px_h = (total_h * ppu).round().max(1.0) as usize;
    let mut canvas = Canvas::new(px_w, px_h);

    let s = px_w as f64 / total_w;
    let accent = Color::rgb(
        f64::from(view.accent[0]),
        f64::from(view.accent[1]),
        f64::from(view.accent[2]),
    );
    let border = if view.dark {
        Color::rgb(255.0, 255.0, 255.0).alpha(0.16)
    } else {
        Color::rgb(20.0, 25.0, 38.0).alpha(0.14)
    };
    let panel_bg = if view.dark {
        Color::rgb(22.0, 24.0, 31.0).alpha(0.94)
    } else {
        Color::rgb(247.0, 248.0, 251.0).alpha(0.95)
    };

    canvas.round_rect(
        (shadow_pad - 1.5 * unit) * s,
        (shadow_pad - 1.5 * unit) * s,
        (box_w + 3.0 * unit) * s,
        (box_h + 3.0 * unit) * s,
        19.5 * unit * s,
        border,
    );
    canvas.round_rect(
        shadow_pad * s,
        shadow_pad * s,
        box_w * s,
        box_h * s,
        18.0 * unit * s,
        panel_bg,
    );

    let cards_y = (shadow_pad + pad) * s;
    for (idx, card) in visible.iter().enumerate() {
        let global_idx = start + idx;
        let cx = (shadow_pad + pad + (idx as f64) * (card_w + gap)) * s;
        draw_card(
            &mut canvas,
            font,
            card,
            &CardStyle {
                x: cx,
                y: cards_y,
                w: card_w * s,
                h: card_h * s,
                unit: unit * s,
                selected: global_idx == view.selected.min(view.cards.len() - 1),
                dark: view.dark,
                accent,
            },
        );
    }

    let sel = &view.cards[view.selected.min(view.cards.len() - 1)];
    let summary = if sel.mode_badge.is_empty() {
        sel.name.clone()
    } else {
        format!("{} - {}", sel.name, sel.mode_badge)
    };
    let footer_text = if view.footer_hint.is_empty() {
        summary
    } else {
        format!("{summary}   |   {}", view.footer_hint)
    };
    let footer_cap = 11.0 * unit * s;
    let footer_clipped = truncate_text(font, footer_cap, false, &footer_text, (box_w - pad * 1.5) * s);
    let footer_color = if view.dark {
        Color::rgb(200.0, 206.0, 218.0)
    } else {
        Color::rgb(78.0, 86.0, 102.0)
    };
    let mut pen = Pen::new(&mut canvas, font);
    pen.centered(
        px_w as f64 * 0.5,
        (shadow_pad + pad + card_h + 12.0 * unit) * s,
        footer_cap,
        &footer_clipped,
        false,
        footer_color,
    );

    Some(Frame {
        bounds,
        width: px_w,
        height: px_h,
        pixels: canvas.px,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::StrokeText;
    use std::sync::Arc;

    #[test]
    fn rasters_centered_panel_with_cards_selection_and_thumbnail() {
        let thumb = SwitcherThumbnail {
            width: 32,
            height: 18,
            pixels: Arc::from(vec![0xFF20_A0F0; 32 * 18]),
        };
        assert!(format!("{thumb:?}").contains("32x18"));
        assert!(!format!("{thumb:?}").contains("20A0F0"));

        let base_view = SwitcherView {
            cards: vec![
                SwitcherCard {
                    name: "LOCAL MAC".into(),
                    mode_badge: "LOCAL".into(),
                    active: true,
                    thumbnail: None,
                },
                SwitcherCard {
                    name: "STUDIO PRO".into(),
                    mode_badge: "PROJECTED".into(),
                    active: false,
                    thumbnail: Some(thumb),
                },
            ],
            selected: 0,
            footer_hint: "RELEASE TO SWITCH".into(),
            screen: Rect::new(0.0, 0.0, 1920.0, 1080.0),
            pixels_per_unit: 1.0,
            dark: true,
            accent: [255, 107, 142],
        };

        let f0 = raster(&base_view, &StrokeText).expect("raster card 0");
        assert!(f0.width > 200 && f0.height > 120);
        assert!(f0.bounds.x >= 0.0 && f0.bounds.right() <= 1920.0);
        assert!(f0.bounds.y >= 0.0 && f0.bounds.bottom() <= 1080.0);
        assert!(f0.pixels.iter().any(|&p| (p >> 24) > 0));
        // 实况缩略图蓝色像素应出现在右侧卡片内。
        assert!(f0.pixels.contains(&0xFF20_A0F0));

        let mut next_view = base_view;
        next_view.selected = 1;
        let f1 = raster(&next_view, &StrokeText).expect("raster card 1");
        assert_ne!(f0.pixels, f1.pixels);

        let empty = SwitcherView::default();
        assert!(raster(&empty, &StrokeText).is_none());
    }
}
