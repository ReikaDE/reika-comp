// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Server-side window frames, drawn by the S6b pixel shader with the title
//! bar's text and glyphs on top.
//!
//! Device-pixel rules from the previous attempt's S6: the frame is built
//! outward from the client's device-pixel rectangle; lengths round to the
//! nearest device pixel; the outline is floor(scale), at least 1. The
//! diagonal is antialiased in the shader. Glow and shadow extend beyond the
//! frame: they are in the element (and so in damage) but never in input.

mod glyphs;
mod text;

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Color32F, ImportMem,
            element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
            gles::{
                GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, GlesTexture, Uniform,
                UniformName, UniformType,
            },
            utils::CommitCounter,
        },
    },
    utils::{Buffer as BufferCoords, Physical, Point, Rectangle, Scale, Transform, user_data::UserDataMap},
};

use crate::{
    color::{Description, element::Conversion},
    shell::FramePart,
    theme::{Color, Theme},
};
use glyphs::Glyph;

/// Premultiplied RGBA pixels.
pub struct Bitmap {
    pub width: i32,
    pub height: i32,
    pub rgba: Vec<u8>,
}

/// Title bar controls, left to right (minimize, maximize, close), as
/// `(x, y, w, h)` from the frame's top-left. `rd` turns design pixels into
/// the unit wanted (logical for hit testing, device pixels for drawing).
pub fn controls(
    width: i32,
    border: i32,
    rd: impl Fn(f64) -> i32,
    screens: bool,
) -> Vec<((i32, i32, i32, i32), FramePart)> {
    // 26×22 buttons, 2 apart, 10 from the right edge, 4 below the top:
    // the screens button (with more than one screen), minimize, maximize,
    // close.
    let right = width - border - rd(10.0);
    let (w, h, gap, y) = (rd(26.0), rd(22.0), rd(2.0), border + rd(4.0));
    let mut parts = vec![FramePart::Minimize, FramePart::Maximize, FramePart::Close];
    if screens {
        parts.insert(0, FramePart::Screens);
    }
    let n = parts.len() as i32;
    parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            let from_right = n - i as i32;
            ((right - from_right * w - (from_right - 1) * gap, y, w, h), part)
        })
        .collect()
}

/// Theme values a frame is drawn with; straight sRGB colors.
#[derive(Debug, Clone)]
pub struct FrameStyle {
    pub titlebar_height: i32,
    pub chamfer: i32,
    /// Logical pixels the shadow reaches beyond the frame.
    pub margin: i32,
    outline_active: [f32; 4],
    outline_inactive: [f32; 4],
    title: [f32; 4],
    client: [f32; 4],
    glow: [f32; 4],
    glow_sigma: f32,
    shadow: [f32; 4],
    shadow_offset: [f32; 2],
    shadow_sigma: f32,
    ink: [f32; 4],
    ink_muted: [f32; 4],
    on_neon: [f32; 4],
    hover: [f32; 4],
    close_hover: [f32; 4],
    haze: [f32; 4],
    font: String,
    text_px: f32,
    line_px: f32,
}

fn straight(c: Color) -> [f32; 4] {
    [c.r, c.g, c.b, c.a]
}

impl FrameStyle {
    pub fn from_theme(theme: &Theme) -> FrameStyle {
        let e = theme.elevation;
        FrameStyle {
            titlebar_height: theme.titlebar_height,
            chamfer: theme.chamfer,
            // Offset plus three standard deviations, rounded up (104 for Night).
            margin: (e.y.abs().max(e.x.abs()) + 3.0 * e.sigma).ceil() as i32 + 2,
            outline_active: straight(theme.color("cyan")),
            outline_inactive: straight(theme.color("line-strong")),
            title: straight(theme.color("surface-300")),
            client: straight(theme.color("surface-200")),
            glow: straight(theme.color("cyan-glow")),
            glow_sigma: theme.glow.sigma as f32,
            shadow: straight(theme.color("shade")),
            shadow_offset: [e.x as f32, e.y as f32],
            shadow_sigma: e.sigma as f32,
            ink: straight(theme.color("ink")),
            ink_muted: straight(theme.color("ink-muted")),
            on_neon: straight(theme.color("on-neon")),
            hover: straight(theme.color("surface-400")),
            close_hover: straight(theme.color("danger")),
            haze: straight(theme.color("cyan-haze")),
            font: theme
                .ui_fonts
                .first()
                .cloned()
                .unwrap_or_else(|| "sans-serif".into()),
            text_px: theme.body.size as f32,
            line_px: theme.body.line_height as f32,
        }
    }
}

/// What a frame looks like this frame.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameInput {
    /// The client's window geometry in device pixels, on the output.
    pub client: Rectangle<i32, Physical>,
    /// The part of it the client's surfaces cover, from its top-left corner:
    /// nothing of the frame is drawn there. (An X11 window that is resized
    /// can be larger than its last buffer.)
    pub contents: Rectangle<i32, Physical>,
    pub scale: f64,
    pub active: bool,
    /// Maximized or tiled: no chamfer.
    pub square: bool,
    pub hover: Option<FramePart>,
    pub title: String,
    /// The button that moves the window to another screen.
    pub screens: bool,
}

/// Per-window state that keeps damage tracking and texture uploads to changes.
#[derive(Debug)]
pub struct FrameCache {
    id: Id,
    commit: CommitCounter,
    /// Everything but the position, to detect changes.
    key: Option<FrameInput>,
    textures: Vec<(GlesTexture, Rectangle<i32, Physical>)>,
    hover: Option<(Rectangle<i32, Physical>, [f32; 4])>,
}

impl Default for FrameCache {
    fn default() -> Self {
        FrameCache {
            id: Id::new(),
            commit: CommitCounter::default(),
            key: None,
            textures: Vec::new(),
            hover: None,
        }
    }
}

/// The compiled frame shader, kept with the renderer's EGL context.
#[derive(Clone)]
struct FrameProgram(GlesPixelProgram);

fn program(renderer: &mut GlesRenderer) -> Result<GlesPixelProgram, GlesError> {
    if let Some(p) = renderer.egl_context().user_data().get::<FrameProgram>() {
        return Ok(p.0.clone());
    }
    use UniformType::*;
    let u = UniformName::new;
    let mut uniforms = vec![
        u("u_rect", _4f),
        u("u_chamfer", _1f),
        u("u_border", _1f),
        u("u_title_bottom", _1f),
        u("u_hole", _4f),
        u("u_line", _1f),
        u("u_outline", _4f),
        u("u_title", _4f),
        u("u_client", _4f),
        u("u_line_color", _4f),
        u("u_glow", _4f),
        u("u_glow_sigma", _1f),
        u("u_glow_outside", _1f),
        u("u_shadow", _4f),
        u("u_shadow_offset", _2f),
        u("u_shadow_sigma", _1f),
    ];
    uniforms.extend(crate::color::element::stage_uniforms());
    let program = renderer.compile_custom_pixel_shader(
        crate::color::element::with_stages(include_str!("frame.frag")),
        &uniforms,
    )?;
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| FrameProgram(program.clone()));
    Ok(program)
}

/// One window's frame: shader, hover background, glyphs, and title.
#[derive(Debug)]
pub struct FrameElement {
    id: Id,
    commit: CommitCounter,
    geometry: Rectangle<i32, Physical>,
    program: GlesPixelProgram,
    uniforms: Vec<Uniform<'static>>,
    /// The theme's sRGB to the output's blending space: the shader's
    /// stages, the title textures' shader, and the hover fill on the CPU.
    conversion: Conversion,
    texture_program: Option<GlesTexProgram>,
    /// Relative to `geometry`'s origin.
    textures: Vec<(GlesTexture, Rectangle<i32, Physical>)>,
    hover: Option<(Rectangle<i32, Physical>, [f32; 4])>,
}

/// Builds the frame element, uploading title bar textures when they changed.
pub fn frame_element(
    renderer: &mut GlesRenderer,
    style: &FrameStyle,
    cache: &mut FrameCache,
    input: FrameInput,
) -> Result<FrameElement, GlesError> {
    let program = program(renderer)?;
    let s = input.scale;
    let rd = |v: f64| (v * s).round() as i32;
    let b = (s.floor() as i32).max(1);
    let title_h = rd(style.titlebar_height as f64);
    let c = input.client;
    let outer = Rectangle::<i32, Physical>::new(
        (c.loc.x - b, c.loc.y - b - title_h).into(),
        (c.size.w + 2 * b, c.size.h + 2 * b + title_h).into(),
    );
    let m = (style.margin as f64 * s).ceil() as i32;
    let geometry = Rectangle::new(
        (outer.loc.x - m, outer.loc.y - m).into(),
        (outer.size.w + 2 * m, outer.size.h + 2 * m).into(),
    );

    let key = FrameInput {
        client: Rectangle::from_size(c.size),
        ..input.clone()
    };
    if cache.key.as_ref() != Some(&key) {
        cache.commit.increment();
        let (textures, hover) = titlebar(renderer, style, &input, outer.size.w, b, title_h)?;
        cache.textures = textures;
        cache.hover = hover;
        cache.key = Some(key);
    }

    let outline = if input.active {
        style.outline_active
    } else {
        style.outline_inactive
    };
    let mut glow = style.glow;
    if !input.active {
        glow[3] = 0.0;
    }
    let sf = s as f32;
    // The client area starts inside the margin, the outline, and the title bar.
    let hole = Rectangle::new(
        input.contents.loc + Point::new(m + b, m + b + title_h),
        input.contents.size,
    );
    let uniforms = vec![
        Uniform::new(
            "u_rect",
            [
                m as f32,
                m as f32,
                (m + outer.size.w) as f32,
                (m + outer.size.h) as f32,
            ],
        ),
        Uniform::new(
            "u_chamfer",
            if input.square {
                0.0
            } else {
                rd(style.chamfer as f64) as f32
            },
        ),
        Uniform::new("u_border", b as f32),
        Uniform::new("u_title_bottom", (m + b + title_h) as f32),
        Uniform::new(
            "u_hole",
            [
                hole.loc.x as f32,
                hole.loc.y as f32,
                (hole.loc.x + hole.size.w) as f32,
                (hole.loc.y + hole.size.h) as f32,
            ],
        ),
        Uniform::new("u_line", if input.active { rd(2.0) as f32 } else { 0.0 }),
        Uniform::new("u_outline", outline),
        Uniform::new("u_title", style.title),
        Uniform::new("u_client", style.client),
        Uniform::new("u_line_color", style.outline_active),
        Uniform::new("u_glow", glow),
        Uniform::new("u_glow_sigma", style.glow_sigma * sf),
        Uniform::new("u_glow_outside", 0.0f32),
        Uniform::new("u_shadow", style.shadow),
        Uniform::new(
            "u_shadow_offset",
            [style.shadow_offset[0] * sf, style.shadow_offset[1] * sf],
        ),
        Uniform::new("u_shadow_sigma", style.shadow_sigma * sf),
    ];
    let offset = |r: Rectangle<i32, Physical>| Rectangle::new((r.loc.x + m, r.loc.y + m).into(), r.size);
    Ok(FrameElement {
        id: cache.id.clone(),
        commit: cache.commit,
        geometry,
        program,
        uniforms,
        conversion: Conversion::new(Description::SRGB, Description::SRGB),
        texture_program: None,
        textures: cache
            .textures
            .iter()
            .map(|(t, r)| (t.clone(), offset(*r)))
            .collect(),
        hover: cache.hover.map(|(r, c)| (offset(r), c)),
    })
}

/// Identity of the snap preview between frames, for damage tracking.
#[derive(Debug)]
pub struct PreviewCache {
    id: Id,
    commit: CommitCounter,
    key: Option<(Rectangle<i32, Physical>, u64)>,
}

impl Default for PreviewCache {
    fn default() -> Self {
        PreviewCache {
            id: Id::new(),
            commit: CommitCounter::default(),
            key: None,
        }
    }
}

/// The snap preview: a `cyan-haze` box with a 2 px `cyan` edge and
/// `cyan-glow` (design guidelines, "Snap and tiling"), drawn by the frame
/// shader with no title bar, chamfer, or shadow. `rect` is the box in
/// device pixels on the output.
pub fn preview_element(
    renderer: &mut GlesRenderer,
    style: &FrameStyle,
    cache: &mut PreviewCache,
    rect: Rectangle<i32, Physical>,
    scale: f64,
) -> Result<FrameElement, GlesError> {
    let program = program(renderer)?;
    let b = ((2.0 * scale).round() as i32).max(1);
    let m = (style.glow_sigma as f64 * scale * 3.0).ceil() as i32;
    let geometry = Rectangle::new(
        (rect.loc.x - m, rect.loc.y - m).into(),
        (rect.size.w + 2 * m, rect.size.h + 2 * m).into(),
    );
    let key = (rect, scale.to_bits());
    if cache.key != Some(key) {
        cache.commit.increment();
        cache.key = Some(key);
    }
    let sf = scale as f32;
    let uniforms = vec![
        Uniform::new(
            "u_rect",
            [
                m as f32,
                m as f32,
                (m + rect.size.w) as f32,
                (m + rect.size.h) as f32,
            ],
        ),
        Uniform::new("u_chamfer", 0.0f32),
        Uniform::new("u_border", b as f32),
        Uniform::new("u_title_bottom", (m + b) as f32),
        Uniform::new("u_hole", [0.0f32; 4]),
        Uniform::new("u_line", 0.0f32),
        Uniform::new("u_outline", style.outline_active),
        Uniform::new("u_title", style.haze),
        Uniform::new("u_client", style.haze),
        Uniform::new("u_line_color", style.outline_active),
        Uniform::new("u_glow", style.glow),
        Uniform::new("u_glow_sigma", style.glow_sigma * sf),
        Uniform::new("u_glow_outside", 1.0f32),
        Uniform::new("u_shadow", [0.0f32; 4]),
        Uniform::new("u_shadow_offset", [0.0f32; 2]),
        Uniform::new("u_shadow_sigma", 1.0f32),
    ];
    Ok(FrameElement {
        id: cache.id.clone(),
        commit: cache.commit,
        geometry,
        program,
        uniforms,
        conversion: Conversion::new(Description::SRGB, Description::SRGB),
        texture_program: None,
        textures: Vec::new(),
        hover: None,
    })
}

type TitlebarContent = (
    Vec<(GlesTexture, Rectangle<i32, Physical>)>,
    Option<(Rectangle<i32, Physical>, [f32; 4])>,
);

/// Icon, control glyphs, and title, positioned from the frame's top-left.
fn titlebar(
    renderer: &mut GlesRenderer,
    style: &FrameStyle,
    input: &FrameInput,
    width: i32,
    b: i32,
    title_h: i32,
) -> Result<TitlebarContent, GlesError> {
    let s = input.scale;
    let rd = |v: f64| (v * s).round() as i32;
    let rect = |x, y, w, h| Rectangle::<i32, Physical>::new((x, y).into(), (w, h).into());
    let mut out = Vec::new();
    let mut upload = |renderer: &mut GlesRenderer, bitmap: &Bitmap, at: Rectangle<i32, Physical>| {
        let texture = renderer.import_memory(
            &bitmap.rgba,
            Fourcc::Abgr8888,
            (bitmap.width, bitmap.height).into(),
            false,
        )?;
        out.push((texture, at));
        Ok::<_, GlesError>(())
    };

    // Window icon: 16 px, 12 from the left, centered in the 30 px bar.
    let icon_size = rd(16.0);
    let icon_color = if input.active {
        style.outline_active
    } else {
        style.ink_muted
    };
    let icon_y = b + (title_h - icon_size) / 2;
    let icon = glyphs::render(Glyph::Window, icon_size, icon_color);
    upload(renderer, &icon, rect(b + rd(12.0), icon_y, icon_size, icon_size))?;

    // Controls: 14 px glyphs centered in their buttons.
    let buttons = controls(width, b, rd, input.screens);
    let glyph_size = rd(14.0);
    let mut hover = None;
    for &((x, y, w, h), part) in &buttons {
        let glyph = match part {
            FramePart::Screens => Glyph::Screens,
            FramePart::Minimize => Glyph::Minimize,
            FramePart::Maximize => Glyph::Maximize,
            _ => Glyph::Close,
        };
        let hovered = input.hover == Some(part);
        let color = if hovered && part == FramePart::Close {
            style.on_neon
        } else {
            style.ink_muted
        };
        if hovered {
            let bg = if part == FramePart::Close {
                style.close_hover
            } else {
                style.hover
            };
            hover = Some((rect(x, y, w, h), bg));
        }
        let bitmap = glyphs::render(glyph, glyph_size, color);
        upload(
            renderer,
            &bitmap,
            rect(
                x + (w - glyph_size) / 2,
                y + (h - glyph_size) / 2,
                glyph_size,
                glyph_size,
            ),
        )?;
    }

    // Title: body type, 8 after the icon, up to 8 before the controls,
    // vertically centered on its line height.
    let text_x = b + rd(12.0) + icon_size + rd(8.0);
    let max_w = (buttons[0].0.0 - rd(8.0) - text_x) as f32;
    let color = if input.active { style.ink } else { style.ink_muted };
    let line_h = style.line_px * s as f32;
    if let Some(bitmap) = text::line(
        &input.title,
        &style.font,
        style.text_px * s as f32,
        line_h,
        max_w,
        color,
    ) {
        let y = b + (title_h - bitmap.height) / 2;
        upload(renderer, &bitmap, rect(text_x, y, bitmap.width, bitmap.height))?;
    }
    Ok((out, hover))
}

impl FrameElement {
    /// Draws into an output's blending space (sRGB, the theme's, until set).
    pub fn convert_to(&mut self, renderer: &mut GlesRenderer, blending: Description) {
        self.conversion = Conversion::new(Description::SRGB, blending);
        self.texture_program = if self.conversion.is_identity() {
            None
        } else {
            crate::color::element::texture_program(renderer)
                .inspect_err(|e| tracing::warn!("color conversion shader: {e:?}"))
                .ok()
        };
    }

    pub fn conversion(&self) -> &Conversion {
        &self.conversion
    }
}

impl Element for FrameElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        Rectangle::from_size((self.geometry.size.w as f64, self.geometry.size.h as f64).into())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geometry
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

/// Damage rectangles (relative to `dst`) that fall in `target` (relative to
/// `dst`), made relative to `target`.
fn clip(
    damage: &[Rectangle<i32, Physical>],
    target: Rectangle<i32, Physical>,
) -> Vec<Rectangle<i32, Physical>> {
    damage
        .iter()
        .filter_map(|d| d.intersection(target))
        .map(|r| Rectangle::new((r.loc.x - target.loc.x, r.loc.y - target.loc.y).into(), r.size))
        .collect()
}

impl RenderElement<GlesRenderer> for FrameElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
        _cache: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        let mut uniforms = self.uniforms.clone();
        uniforms.extend(self.conversion.uniforms());
        frame.render_pixel_shader_to(
            &self.program,
            src,
            dst,
            (dst.size.w, dst.size.h).into(),
            Some(damage),
            1.0,
            &uniforms,
        )?;
        let absolute = |r: Rectangle<i32, Physical>| {
            Rectangle::new((dst.loc.x + r.loc.x, dst.loc.y + r.loc.y).into(), r.size)
        };
        if let Some((rect, color)) = self.hover {
            let local = clip(damage, rect);
            if !local.is_empty() {
                let color = self.conversion.fill(color);
                let c = Color32F::new(
                    color[0] * color[3],
                    color[1] * color[3],
                    color[2] * color[3],
                    color[3],
                );
                frame.draw_solid(absolute(rect), &local, c)?;
            }
        }
        for (texture, rect) in &self.textures {
            let local = clip(damage, *rect);
            if local.is_empty() {
                continue;
            }
            let src = Rectangle::from_size((rect.size.w as f64, rect.size.h as f64).into());
            let uniforms = if self.texture_program.is_some() {
                self.conversion.uniforms()
            } else {
                Vec::new()
            };
            frame.render_texture_from_to(
                texture,
                src,
                absolute(*rect),
                &local,
                &[],
                Transform::Normal,
                1.0,
                self.texture_program.as_ref(),
                &uniforms,
            )?;
        }
        Ok(())
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}
