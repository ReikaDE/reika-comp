// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Color: descriptions of what pixel values mean, the math to convert
//! between them, and each output's color state.
//!
//! - **A description** is primaries, a transfer function, and luminances.
//!   Every render element carries one: client surfaces through
//!   [`surface_description`] (sRGB until `wp_color_management_v1` sets
//!   another, Phase 3), and everything Reika draws (frames, title text, the
//!   snap preview, the cursor, fills) is sRGB, written out where it is made.
//! - **Conversion** maps reference white to reference white: SDR content
//!   keeps its look and, on an HDR signal, sits at the output's SDR white
//!   (203 cd/m² by default, BT.2408). Stages: decode the source transfer
//!   function to light relative to its reference white, convert primaries
//!   with one matrix, encode for the target. No tone or gamut mapping yet:
//!   values out of range are clipped.
//! - **An output's color state** says what its signal is and which space
//!   elements are blended in. SDR outputs blend in gamma-encoded sRGB, as
//!   KWin does, so translucent SDR content looks as on any other desktop,
//!   and sRGB elements need no conversion (the identity fast path).

pub mod element;

use std::sync::Mutex;

use smithay::{
    backend::renderer::element::Id, output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface, wayland::compositor,
};

/// Color primaries, all with the D65 white point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Primaries {
    /// sRGB and BT.709.
    Srgb,
    DisplayP3,
    Bt2020,
}

/// How encoded values map to light.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transfer {
    /// The sRGB curve (IEC 61966-2-1).
    Srgb,
    /// A pure 2.2 power.
    Gamma22,
    /// SMPTE ST 2084 (absolute, up to 10000 cd/m²).
    Pq,
    /// Linear, unbounded (Windows scRGB: 1.0 is reference white).
    ExtLinear,
}

/// Luminances, cd/m².
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Luminance {
    pub min: f32,
    pub max: f32,
    /// Reference white: SDR white for SDR content; what SDR white maps to
    /// on an HDR signal.
    pub reference: f32,
}

/// What pixel values mean.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Description {
    pub primaries: Primaries,
    pub transfer: Transfer,
    pub luminance: Luminance,
}

/// SDR white on an HDR signal (BT.2408).
pub const SDR_WHITE: f32 = 203.0;

impl Description {
    /// sRGB: the theme's colors, Reika's own drawing, and every client
    /// surface that has not said otherwise.
    pub const SRGB: Description = Description {
        primaries: Primaries::Srgb,
        transfer: Transfer::Srgb,
        luminance: Luminance {
            min: 0.2,
            max: 80.0,
            reference: 80.0,
        },
    };

    /// BT.2100 PQ, with SDR white at 203 cd/m².
    pub const BT2100_PQ: Description = Description {
        primaries: Primaries::Bt2020,
        transfer: Transfer::Pq,
        luminance: Luminance {
            min: 0.005,
            max: 10000.0,
            reference: SDR_WHITE,
        },
    };

    /// Whether drawing content of this description into `target` changes
    /// nothing (the identity fast path).
    pub fn same_as(&self, target: &Description) -> bool {
        self.primaries == target.primaries
            && self.transfer == target.transfer
            // Relative transfer functions map reference white to reference
            // white, so only absolute ones depend on the luminances.
            && (self.transfer != Transfer::Pq || self.luminance.reference == target.luminance.reference)
    }
}

/// Encoded values to light, relative to reference white (1.0).
pub fn decode(transfer: Transfer, reference: f32, c: f32) -> f32 {
    match transfer {
        Transfer::Srgb => {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        Transfer::Gamma22 => c.max(0.0).powf(2.2),
        Transfer::Pq => pq_decode(c) / reference,
        Transfer::ExtLinear => c,
    }
}

/// Light relative to reference white to encoded values, clipped to the
/// transfer function's range.
pub fn encode(transfer: Transfer, reference: f32, light: f32) -> f32 {
    match transfer {
        Transfer::Srgb => {
            let l = light.clamp(0.0, 1.0);
            if l <= 0.0031308 {
                l * 12.92
            } else {
                1.055 * l.powf(1.0 / 2.4) - 0.055
            }
        }
        Transfer::Gamma22 => light.clamp(0.0, 1.0).powf(1.0 / 2.2),
        Transfer::Pq => pq_encode(light * reference),
        Transfer::ExtLinear => light,
    }
}

const PQ_M1: f32 = 0.159_301_76;
const PQ_M2: f32 = 78.843_75;
const PQ_C1: f32 = 0.835_937_5;
const PQ_C2: f32 = 18.851_562;
const PQ_C3: f32 = 18.6875;

/// PQ code value (0 to 1) for an absolute luminance in cd/m².
pub fn pq_encode(nits: f32) -> f32 {
    let y = (nits / 10000.0).clamp(0.0, 1.0);
    let ym = y.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * ym) / (1.0 + PQ_C3 * ym)).powf(PQ_M2)
}

/// Absolute luminance in cd/m² for a PQ code value.
pub fn pq_decode(e: f32) -> f32 {
    let ep = e.clamp(0.0, 1.0).powf(1.0 / PQ_M2);
    let y = ((ep - PQ_C1).max(0.0) / (PQ_C2 - PQ_C3 * ep)).powf(1.0 / PQ_M1);
    y * 10000.0
}

type Mat3 = [[f64; 3]; 3];

impl Primaries {
    /// Red, green, and blue chromaticities.
    fn xy(self) -> [(f64, f64); 3] {
        match self {
            Primaries::Srgb => [(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)],
            Primaries::DisplayP3 => [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060)],
            Primaries::Bt2020 => [(0.708, 0.292), (0.170, 0.797), (0.131, 0.046)],
        }
    }

    /// Linear RGB to CIE XYZ (the normalized primary matrix).
    fn to_xyz(self) -> Mat3 {
        let xyz = |(x, y): (f64, f64)| [x / y, 1.0, (1.0 - x - y) / y];
        let [r, g, b] = self.xy().map(xyz);
        let p = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
        let white = xyz((0.3127, 0.3290));
        let s = mul_vec(&invert(&p), white);
        let mut m = p;
        for row in &mut m {
            for (i, v) in row.iter_mut().enumerate() {
                *v *= s[i];
            }
        }
        m
    }
}

/// Linear RGB in `from`'s primaries to linear RGB in `to`'s (rows).
pub fn primaries_matrix(from: Primaries, to: Primaries) -> [[f32; 3]; 3] {
    if from == to {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    }
    let m = mul(&invert(&to.to_xyz()), &from.to_xyz());
    m.map(|row| row.map(|v| v as f32))
}

fn mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

fn mul_vec(a: &Mat3, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| (0..3).map(|k| a[i][k] * v[k]).sum())
}

fn invert(m: &Mat3) -> Mat3 {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    [
        [
            (e * i - f * h) / det,
            (c * h - b * i) / det,
            (b * f - c * e) / det,
        ],
        [
            (f * g - d * i) / det,
            (a * i - c * g) / det,
            (c * d - a * f) / det,
        ],
        [
            (d * h - e * g) / det,
            (b * g - a * h) / det,
            (a * e - b * d) / det,
        ],
    ]
}

/// Converts one straight (not premultiplied) RGB color.
pub fn convert_rgb(from: &Description, to: &Description, rgb: [f32; 3]) -> [f32; 3] {
    if from.same_as(to) {
        return rgb;
    }
    let light = rgb.map(|c| decode(from.transfer, from.luminance.reference, c));
    let m = primaries_matrix(from.primaries, to.primaries);
    let mixed = [0, 1, 2].map(|i| (0..3).map(|k| m[i][k] * light[k]).sum::<f32>());
    mixed.map(|l| encode(to.transfer, to.luminance.reference, l))
}

/// Converts a straight RGBA color (alpha unchanged): solid fills, which
/// are converted on the CPU with the shader's math.
pub fn convert_rgba(from: &Description, to: &Description, c: [f32; 4]) -> [f32; 4] {
    let [r, g, b] = convert_rgb(from, to, [c[0], c[1], c[2]]);
    [r, g, b, c[3]]
}

/// Converts a premultiplied RGBA color, as textures hold them.
pub fn convert_premultiplied(from: &Description, to: &Description, c: [f32; 4]) -> [f32; 4] {
    if c[3] <= 0.0 {
        return [0.0; 4];
    }
    let straight = [c[0] / c[3], c[1] / c[3], c[2] / c[3], c[3]];
    let [r, g, b, a] = convert_rgba(from, to, straight);
    [r * a, g * a, b * a, a]
}

/// A surface's description, as its client set it.
#[derive(Default)]
struct SurfaceColor(Mutex<Option<Description>>);

/// The description of a client surface: what its client set, or sRGB.
pub fn surface_description(surface: &WlSurface) -> Description {
    compositor::with_states(surface, description_in)
}

fn description_in(states: &compositor::SurfaceData) -> Description {
    states
        .data_map
        .get::<SurfaceColor>()
        .and_then(|c| *c.0.lock().expect("surface color"))
        .unwrap_or(Description::SRGB)
}

/// Sets a surface's description (`wp_color_management_v1`, Phase 3;
/// tests). Takes effect from the next frame drawn.
pub fn set_surface_description(surface: &WlSurface, description: Option<Description>) {
    compositor::with_states(surface, |states| {
        let color = states.data_map.get_or_insert_threadsafe(SurfaceColor::default);
        *color.0.lock().expect("surface color") = description;
    });
}

/// The description of the surface a render element shows, by the element's
/// Id (Smithay's surface elements are identified by their surface), for
/// every surface in a tree: the root, its subsurfaces, and given popups.
pub fn tree_descriptions(roots: impl IntoIterator<Item = WlSurface>) -> Vec<(Id, Description)> {
    let mut out = Vec::new();
    for root in roots {
        compositor::with_surface_tree_downward(
            &root,
            (),
            |_, _, _| compositor::TraversalAction::DoChildren(()),
            // The walk holds each surface's state: read it from there.
            |surface, states, _| out.push((Id::from_wayland_resource(surface), description_in(states))),
            |_, _, _| true,
        );
    }
    out
}

/// The kinds of signal an output can carry (`[[outputs]] color-mode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    Sdr,
}

/// An output's color state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputColor {
    pub mode: Mode,
    /// What the signal to the monitor is.
    pub signal: Description,
    /// The space elements are converted to and blended in. Equal to the
    /// signal for SDR; an HDR signal (Phase 3) adds an encoding pass.
    pub blending: Description,
    /// Bits per channel of the scanout format.
    pub bit_depth: u8,
}

impl Default for OutputColor {
    fn default() -> Self {
        OutputColor {
            mode: Mode::Sdr,
            signal: Description::SRGB,
            blending: Description::SRGB,
            bit_depth: 8,
        }
    }
}

struct OutputColorData(Mutex<OutputColor>);

/// An output's color state (SDR sRGB at 8 bits until set).
pub fn output_color(output: &Output) -> OutputColor {
    output
        .user_data()
        .get::<OutputColorData>()
        .map(|d| *d.0.lock().expect("output color"))
        .unwrap_or_default()
}

impl crate::state::Reika {
    /// Changes an output's color state. Every element is drawn differently,
    /// though none of them changed: the whole output is drawn again.
    pub fn set_output_color(&mut self, output: &Output, color: OutputColor) {
        if output_color(output) == color {
            return;
        }
        if color.signal != color.blending {
            tracing::warn!(
                output = output.name(),
                ?color,
                "a signal other than the blending space needs an encoding pass (Phase 3); drawn as blended"
            );
        }
        set_output_color(output, color);
        self.backend.redraw_whole(output);
        self.needs_redraw = true;
    }
}

fn set_output_color(output: &Output, color: OutputColor) {
    let data = output
        .user_data()
        .get_or_insert_threadsafe(|| OutputColorData(Mutex::new(OutputColor::default())));
    *data.0.lock().expect("output color") = color;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    /// IEC 61966-2-1.
    #[test]
    fn srgb_curve() {
        assert!(close(decode(Transfer::Srgb, 80.0, 0.5), 0.214_041, 1e-5));
        assert!(close(decode(Transfer::Srgb, 80.0, 0.04), 0.04 / 12.92, 1e-7));
        for i in 0..=255 {
            let c = i as f32 / 255.0;
            let back = encode(Transfer::Srgb, 80.0, decode(Transfer::Srgb, 80.0, c));
            assert!(close(back, c, 1e-5), "{c}");
        }
    }

    /// BT.2100 and BT.2408: 100 cd/m² at 50.8 %, SDR white (203) at 58 %,
    /// 1000 at 75.2 %.
    #[test]
    fn pq_code_values() {
        assert!(close(pq_encode(100.0), 0.508, 1e-3));
        assert!(close(pq_encode(203.0), 0.580, 1e-3));
        assert!(close(pq_encode(1000.0), 0.752, 1e-3));
        assert!(close(pq_encode(10000.0), 1.0, 1e-6));
        assert_eq!(pq_encode(0.0), pq_encode(-5.0));
        for nits in [0.01, 1.0, 80.0, 203.0, 600.0, 4000.0] {
            assert!(close(pq_decode(pq_encode(nits)), nits, nits * 1e-3), "{nits}");
        }
    }

    /// BT.2087's BT.709 to BT.2020 matrix.
    #[test]
    fn bt709_to_bt2020() {
        let m = primaries_matrix(Primaries::Srgb, Primaries::Bt2020);
        let expected = [
            [0.6274, 0.3293, 0.0433],
            [0.0691, 0.9195, 0.0114],
            [0.0164, 0.0880, 0.8956],
        ];
        for i in 0..3 {
            for j in 0..3 {
                assert!(close(m[i][j], expected[i][j], 2e-4), "{i},{j}: {}", m[i][j]);
            }
            // White stays white.
            assert!(close(m[i].iter().sum(), 1.0, 1e-5));
        }
    }

    #[test]
    fn srgb_white_sits_at_sdr_white_on_pq() {
        let white = convert_rgb(&Description::SRGB, &Description::BT2100_PQ, [1.0; 3]);
        for c in white {
            assert!(close(c, pq_encode(203.0), 1e-4));
        }
        let black = convert_rgb(&Description::SRGB, &Description::BT2100_PQ, [0.0; 3]);
        for c in black {
            assert!(close(c, 0.0, 1e-5), "{c}");
        }
    }

    #[test]
    fn round_trips() {
        let p3 = Description {
            primaries: Primaries::DisplayP3,
            ..Description::SRGB
        };
        for rgb in [[0.2, 0.5, 0.8], [0.0, 0.9, 1.0], [0.5, 0.5, 0.5]] {
            for target in [p3, Description::BT2100_PQ] {
                let there = convert_rgb(&Description::SRGB, &target, rgb);
                let back = convert_rgb(&target, &Description::SRGB, there);
                for i in 0..3 {
                    assert!(close(back[i], rgb[i], 2e-3), "{rgb:?} via {target:?}: {back:?}");
                }
            }
        }
    }

    #[test]
    fn identity_and_premultiplied() {
        let c = [0.1, 0.2, 0.3, 0.5];
        assert_eq!(
            convert_premultiplied(&Description::SRGB, &Description::SRGB, c),
            c
        );
        assert_eq!(
            convert_premultiplied(&Description::SRGB, &Description::BT2100_PQ, [0.0; 4]),
            [0.0; 4]
        );
        let half_white =
            convert_premultiplied(&Description::SRGB, &Description::BT2100_PQ, [0.5, 0.5, 0.5, 0.5]);
        assert!(close(half_white[0], pq_encode(203.0) * 0.5, 1e-4));
        assert_eq!(half_white[3], 0.5);
        // SDR to SDR keeps reference white whatever the luminances say.
        let dim = Description {
            luminance: Luminance {
                min: 0.1,
                max: 300.0,
                reference: 300.0,
            },
            ..Description::SRGB
        };
        assert!(Description::SRGB.same_as(&dim));
        assert!(!Description::SRGB.same_as(&Description::BT2100_PQ));
    }
}
