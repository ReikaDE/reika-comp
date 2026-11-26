// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Window titles through cosmic-text.

use std::cell::RefCell;

use cosmic_text::{Attrs, Buffer, Color as TextColor, Family, FontSystem, Metrics, Shaping, SwashCache};

use super::Bitmap;

struct Fonts {
    system: FontSystem,
    cache: SwashCache,
}

thread_local! {
    // Locale "ja", not "ja-JP": cosmic-text matches its CJK fallback on the
    // exact string, and "ja-JP" took kanji from the Simplified Chinese font
    // (previous attempt's S6 finding).
    static FONTS: RefCell<Fonts> = RefCell::new(Fonts {
        system: FontSystem::new_with_locale_and_db("ja".into(), {
            let mut db = cosmic_text::fontdb::Database::new();
            db.load_system_fonts();
            db
        }),
        cache: SwashCache::new(),
    });
}

fn attrs(family: &str) -> Attrs<'_> {
    Attrs::new().family(Family::Name(family))
}

fn width(fonts: &mut Fonts, text: &str, family: &str, px: f32) -> f32 {
    let mut buffer = Buffer::new(&mut fonts.system, Metrics::new(px, px * 1.4));
    buffer.set_size(None, None);
    buffer.set_text(text, &attrs(family), Shaping::Advanced, None);
    buffer.shape_until_scroll(&mut fonts.system, false);
    buffer.layout_runs().map(|r| r.line_w).fold(0.0, f32::max)
}

/// Renders one line, truncated with an ellipsis to `max_w` device pixels.
/// `color` is straight sRGB; the bitmap is premultiplied RGBA.
pub fn line(text: &str, family: &str, px: f32, line_h: f32, max_w: f32, color: [f32; 4]) -> Option<Bitmap> {
    if text.is_empty() || max_w < 1.0 {
        return None;
    }
    FONTS.with_borrow_mut(|fonts| render(fonts, text, family, px, line_h, max_w, color))
}

fn render(
    fonts: &mut Fonts,
    text: &str,
    family: &str,
    px: f32,
    line_h: f32,
    max_w: f32,
    color: [f32; 4],
) -> Option<Bitmap> {
    {
        // cosmic-text panics when shaping without any font; a system without
        // fonts gets frames without titles instead.
        if fonts.system.db().is_empty() {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("no fonts found; window titles are not drawn"));
            return None;
        }
        let mut shown = text.to_string();
        if width(fonts, &shown, family, px) > max_w {
            let mut chars: Vec<char> = text.chars().collect();
            shown.clear();
            while !chars.is_empty() {
                chars.pop();
                let candidate = chars.iter().collect::<String>().trim_end().to_string() + "…";
                if width(fonts, &candidate, family, px) <= max_w {
                    shown = candidate;
                    break;
                }
            }
            if shown.is_empty() {
                return None;
            }
        }
        let (w, h) = (max_w.ceil() as i32, line_h.ceil() as i32);
        let mut buffer = Buffer::new(&mut fonts.system, Metrics::new(px, line_h));
        buffer.set_size(Some(max_w + 2.0), Some(line_h));
        buffer.set_text(&shown, &attrs(family), Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut fonts.system, false);

        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let to8 = |v: f32| (v * 255.0).round() as u8;
        let ink = TextColor::rgba(to8(color[0]), to8(color[1]), to8(color[2]), 255);
        let Fonts { system, cache } = fonts;
        buffer.draw(system, cache, ink, |x, y, gw, gh, c| {
            let a = c.a() as f32 / 255.0 * color[3];
            if a <= 0.0 {
                return;
            }
            for yy in y.max(0)..(y + gh as i32).min(h) {
                for xx in x.max(0)..(x + gw as i32).min(w) {
                    let i = ((yy * w + xx) * 4) as usize;
                    for (k, v) in [c.r(), c.g(), c.b()].into_iter().enumerate() {
                        let src = v as f32 / 255.0 * a;
                        let dst = rgba[i + k] as f32 / 255.0;
                        rgba[i + k] = ((src + dst * (1.0 - a)) * 255.0).round() as u8;
                    }
                    let dst_a = rgba[i + 3] as f32 / 255.0;
                    rgba[i + 3] = ((a + dst_a * (1.0 - a)) * 255.0).round() as u8;
                }
            }
        });
        Some(Bitmap {
            width: w,
            height: h,
            rgba,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CI had no fonts, and shaping a title panicked inside cosmic-text.
    #[test]
    fn no_fonts_means_no_title_instead_of_a_panic() {
        let mut fonts = Fonts {
            system: FontSystem::new_with_locale_and_db("ja".into(), cosmic_text::fontdb::Database::new()),
            cache: SwashCache::new(),
        };
        assert!(render(&mut fonts, "title", "sans-serif", 14.0, 20.0, 200.0, [1.0; 4]).is_none());
    }
}
