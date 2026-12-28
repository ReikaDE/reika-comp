// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Render elements with a color description.
//!
//! [`ColorElement`] wraps a textured element (a client surface, the
//! cursor) with the description of what it shows. Drawn into a blending
//! space it matches, it draws as it is; otherwise its textures go through
//! the conversion shader, and it is never put on a scanout plane of its
//! own (the plane would show it unconverted). Reika's own shaders (window
//! frames) take the same stages as [`Conversion::uniforms`].

use smithay::{
    backend::renderer::{
        element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
        gles::{
            GlesError, GlesFrame, GlesRenderer, GlesTexProgram, Uniform, UniformName, UniformType,
            UniformValue,
        },
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    utils::{Buffer, Physical, Point, Rectangle, Scale, Transform},
};

use super::{Description, Transfer, primaries_matrix};

/// The shared stages, for shaders that include `//_COLOR_STAGES_`.
pub const STAGES: &str = include_str!("stages.glsl");

/// A shader's source with the color stages put in.
pub fn with_stages(source: &str) -> String {
    source.replace("//_COLOR_STAGES_", STAGES)
}

/// Uniform declarations for the stages, for `compile_custom_*_shader`.
pub fn stage_uniforms() -> [UniformName<'static>; 6] {
    use UniformType::*;
    let u = UniformName::new;
    [
        u("u_cs_on", _1f),
        u("u_cs_src_tf", _1f),
        u("u_cs_src_ref", _1f),
        u("u_cs_matrix", Matrix3x3),
        u("u_cs_dst_tf", _1f),
        u("u_cs_dst_ref", _1f),
    ]
}

/// How content of one description is drawn into a blending space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Conversion {
    pub from: Description,
    pub to: Description,
}

fn tf_index(t: Transfer) -> f32 {
    match t {
        Transfer::Srgb => 0.0,
        Transfer::Gamma22 => 1.0,
        Transfer::Pq => 2.0,
        Transfer::ExtLinear => 3.0,
    }
}

impl Conversion {
    pub fn new(from: Description, to: Description) -> Conversion {
        Conversion { from, to }
    }

    pub fn is_identity(&self) -> bool {
        self.from.same_as(&self.to)
    }

    /// Values for the stages' uniforms.
    pub fn uniforms(&self) -> Vec<Uniform<'static>> {
        let m = primaries_matrix(self.from.primaries, self.to.primaries);
        // Column major.
        let cols = [
            m[0][0], m[1][0], m[2][0], m[0][1], m[1][1], m[2][1], m[0][2], m[1][2], m[2][2],
        ];
        vec![
            Uniform::new("u_cs_on", if self.is_identity() { 0.0f32 } else { 1.0 }),
            Uniform::new("u_cs_src_tf", tf_index(self.from.transfer)),
            Uniform::new("u_cs_src_ref", self.from.luminance.reference),
            Uniform::new(
                "u_cs_matrix",
                UniformValue::Matrix3x3 {
                    matrices: vec![cols],
                    transpose: false,
                },
            ),
            Uniform::new("u_cs_dst_tf", tf_index(self.to.transfer)),
            Uniform::new("u_cs_dst_ref", self.to.luminance.reference),
        ]
    }

    /// A straight RGBA fill color, converted on the CPU.
    pub fn fill(&self, c: [f32; 4]) -> [f32; 4] {
        super::convert_rgba(&self.from, &self.to, c)
    }
}

/// The conversion texture shader, compiled once per EGL context.
#[derive(Clone)]
struct ConvertProgram(GlesTexProgram);

pub fn texture_program(renderer: &mut GlesRenderer) -> Result<GlesTexProgram, GlesError> {
    if let Some(p) = renderer.egl_context().user_data().get::<ConvertProgram>() {
        return Ok(p.0.clone());
    }
    let source = with_stages(include_str!("convert.frag"));
    let program = renderer.compile_custom_texture_shader(source, &stage_uniforms())?;
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| ConvertProgram(program.clone()));
    Ok(program)
}

/// The texture shader for previews, compiled once per EGL context.
#[derive(Clone)]
struct PreviewProgram(GlesTexProgram);

fn preview_program(renderer: &mut GlesRenderer) -> Result<GlesTexProgram, GlesError> {
    if let Some(p) = renderer.egl_context().user_data().get::<PreviewProgram>() {
        return Ok(p.0.clone());
    }
    let source = with_stages(include_str!("preview.frag"));
    let mut uniforms = stage_uniforms().to_vec();
    uniforms.push(UniformName::new("u_taps", UniformType::_1f));
    let program = renderer.compile_custom_texture_shader(source, &uniforms)?;
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| PreviewProgram(program.clone()));
    Ok(program)
}

/// The most samples per axis `preview.frag` takes.
const MOST_TAPS: f64 = 8.0;

/// A textured element and the description of what it shows.
#[derive(Debug)]
pub struct ColorElement<E> {
    inner: E,
    conversion: Conversion,
    /// Set when a conversion is needed, or it is drawn much smaller.
    program: Option<GlesTexProgram>,
    /// Samples per axis for each pixel, with the preview shader.
    taps: Option<f32>,
}

impl<E> ColorElement<E> {
    /// `inner` shows content of `description`, drawn into `blending`.
    pub fn new(
        renderer: &mut GlesRenderer,
        inner: E,
        description: Description,
        blending: Description,
    ) -> ColorElement<E> {
        let conversion = Conversion::new(description, blending);
        let program = if conversion.is_identity() {
            None
        } else {
            match texture_program(renderer) {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::warn!("color conversion shader: {e:?}; drawn unconverted");
                    None
                }
            }
        };
        ColorElement {
            inner,
            conversion,
            program,
            taps: None,
        }
    }

    /// Like `new`, for an element drawn at `scale` of its size: made
    /// smaller by more than half, every pixel averages all it covers.
    /// (Linear filtering alone looks at four, so text flickers and breaks.)
    pub fn reduced(
        renderer: &mut GlesRenderer,
        inner: E,
        description: Description,
        blending: Description,
        scale: f64,
    ) -> ColorElement<E> {
        let taps = (0.5 / scale).ceil().clamp(1.0, MOST_TAPS);
        if taps > 1.0 {
            match preview_program(renderer) {
                Ok(program) => {
                    return ColorElement {
                        inner,
                        conversion: Conversion::new(description, blending),
                        program: Some(program),
                        taps: Some(taps as f32),
                    };
                }
                Err(e) => tracing::warn!("preview shader: {e:?}; drawn without it"),
            }
        }
        ColorElement::new(renderer, inner, description, blending)
    }

    pub fn conversion(&self) -> &Conversion {
        &self.conversion
    }

    pub fn inner(&self) -> &E {
        &self.inner
    }
}

impl<E: Element> Element for ColorElement<E> {
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.inner.src()
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }

    fn damage_since(&self, scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.inner.opaque_regions(scale)
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }

    fn is_framebuffer_effect(&self) -> bool {
        self.inner.is_framebuffer_effect()
    }
}

impl<E: RenderElement<GlesRenderer>> RenderElement<GlesRenderer> for ColorElement<E> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        let Some(program) = &self.program else {
            return self.inner.draw(frame, src, dst, damage, opaque_regions, cache);
        };
        let mut uniforms = self.conversion.uniforms();
        uniforms.extend(self.taps.map(|taps| Uniform::new("u_taps", taps)));
        frame.override_default_tex_program(program.clone(), uniforms);
        let result = self.inner.draw(frame, src, dst, damage, opaque_regions, cache);
        frame.clear_tex_program_override();
        result
    }

    fn underlying_storage(&self, renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        if self.program.is_some() {
            return None;
        }
        self.inner.underlying_storage(renderer)
    }

    fn capture_framebuffer(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &smithay::utils::user_data::UserDataMap,
    ) -> Result<(), GlesError> {
        self.inner.capture_framebuffer(frame, src, dst, cache)
    }
}
