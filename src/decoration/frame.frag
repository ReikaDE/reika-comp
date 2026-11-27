// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later
//
// Window frame (the design guidelines' `Window` component) in one pass:
// drop shadow, active glow, outline, title bar, active line, and client
// ground, with the 45° top-right chamfer cut into the frame and the inner
// surface. From spike S6b. Smithay pixel-shader contract: GLSL ES 1.00, no
// #version, `v_coords` 0..1 over the destination, `size` in device pixels,
// `alpha`, and DEBUG_FLAGS/tint.
precision highp float;

varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

// Geometry, device pixels, relative to this element's origin.
uniform vec4 u_rect;        // outer window rect x0, y0, x1, y1
uniform float u_chamfer;    // 0 when tiled or maximized
uniform float u_border;     // outline width (1 px up to 199 %, 2 px from 200 %)
uniform float u_title_bottom; // y where the title bar ends (outer coordinates)
uniform float u_line;       // active line thickness below the outline, 0 when inactive

// Colors: straight (not premultiplied) sRGB-encoded RGBA from the tokens.
uniform vec4 u_outline;
uniform vec4 u_title;
uniform vec4 u_client;
uniform vec4 u_line_color;
uniform vec4 u_glow;        // cyan-glow; a = 0 when inactive
uniform float u_glow_sigma;
uniform float u_glow_outside; // 1: glow and shadow only outside the shape
uniform vec4 u_shadow;      // shade
uniform vec2 u_shadow_offset;
uniform float u_shadow_sigma;

// Output encoding stage: 0 = sRGB (blend space is gamma-encoded sRGB, as on
// SDR outputs and in the browser), 1 = PQ BT.2020 with SDR white at
// u_sdr_white nits (the shader then also composites over u_backdrop so the
// result is opaque and can be encoded once).
uniform float u_encode;
uniform float u_sdr_white;
uniform vec4 u_backdrop;

// Signed distance to a rectangle [a, b] with its top-right corner cut by c.
float sd_chamfer_rect(vec2 p, vec2 a, vec2 b, float c) {
    vec2 center = 0.5 * (a + b);
    vec2 half_size = 0.5 * (b - a);
    vec2 q = abs(p - center) - half_size;
    float d_box = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0);
    if (c <= 0.0) return d_box;
    // Half-plane through (b.x - c, a.y) and (b.x, a.y + c); inside when below-left.
    float d_cut = ((p.x - (b.x - c)) - (p.y - a.y)) * 0.70710678;
    return max(d_box, d_cut);
}

float coverage(float d) { return clamp(0.5 - d, 0.0, 1.0); }

// Gaussian falloff of a blurred edge (CSS drop-shadow blur radius = 2 sigma).
float blurred(float d, float sigma) {
    // 0.5 * erfc(d / (sigma * sqrt 2)), with a smooth erf approximation.
    float x = d / (sigma * 1.41421356);
    float t = 1.0 / (1.0 + 0.5 * abs(x));
    float erfc_abs = t * exp(-x * x - 1.26551223 + t * (1.00002368 + t * (0.37409196 + t * (0.09678418 +
        t * (-0.18628806 + t * (0.27886807 + t * (-1.13520398 + t * (1.48851587 +
        t * (-0.82215223 + t * 0.17087277)))))))));
    float erfc_v = x >= 0.0 ? erfc_abs : 2.0 - erfc_abs;
    return 0.5 * erfc_v;
}

vec4 over(vec4 top, vec4 under) { return top + under * (1.0 - top.a); } // premultiplied
vec4 premul(vec4 c, float a) { return vec4(c.rgb * c.a * a, c.a * a); }

// --- color stages --------------------------------------------------------
vec3 srgb_decode(vec3 c) {
    vec3 lo = c / 12.92;
    vec3 hi = pow((c + 0.055) / 1.055, vec3(2.4));
    return mix(lo, hi, step(vec3(0.04045), c));
}
vec3 bt709_to_bt2020(vec3 c) {
    return mat3(0.6274, 0.0691, 0.0164,
                0.3293, 0.9195, 0.0880,
                0.0433, 0.0114, 0.8956) * c;
}
vec3 pq_encode(vec3 nits) {
    vec3 y = clamp(nits / 10000.0, 0.0, 1.0);
    float m1 = 0.1593017578125, m2 = 78.84375, c1 = 0.8359375, c2 = 18.8515625, c3 = 18.6875;
    vec3 ym = pow(y, vec3(m1));
    return pow((c1 + c2 * ym) / (1.0 + c3 * ym), vec3(m2));
}

void main() {
    vec2 p = v_coords * size;
    vec2 a = u_rect.xy;
    vec2 b = u_rect.zw;

    float d_outer = sd_chamfer_rect(p, a, b, u_chamfer);
    float d_inner = sd_chamfer_rect(p, a + vec2(u_border), b - vec2(u_border), u_chamfer);
    float d_shadow = sd_chamfer_rect(p - u_shadow_offset, a, b, u_chamfer);

    vec4 col = vec4(0.0);
    // Shadow, then glow (CSS: drop-shadow(glow) drop-shadow(shadow) on the shell).
    col = over(premul(u_glow, blurred(d_outer, u_glow_sigma)), premul(u_shadow, blurred(d_shadow, u_shadow_sigma)));

    // Frame: outline color where the inner surface is not.
    float frame_cov = coverage(d_outer);
    // The snap preview's glow falls outside it only (CSS box-shadow), so its
    // translucent inside is not tinted by its own glow. Windows are opaque
    // inside and keep the drop-shadow look of the design.
    col *= 1.0 - frame_cov * u_glow_outside;
    float inner_cov = coverage(d_inner);
    vec4 surface = p.y < u_title_bottom ? u_title : u_client;
    if (p.y >= a.y + u_border && p.y < a.y + u_border + u_line) surface = u_line_color;
    vec4 inner = premul(surface, inner_cov);
    vec4 ring = premul(u_outline, max(frame_cov - inner_cov, 0.0));
    vec4 shape = inner + ring;            // disjoint coverage, so a sum
    col = over(shape, col);

    if (u_encode > 0.5) {
        vec4 o = over(col, vec4(u_backdrop.rgb, 1.0));
        vec3 nits = srgb_decode(o.rgb) * u_sdr_white;
        gl_FragColor = vec4(pq_encode(bt709_to_bt2020(nits)), 1.0);
        return;
    }

    gl_FragColor = col * alpha;
#if defined(DEBUG_FLAGS)
    if (tint == 1.0) gl_FragColor = vec4(0.0, 0.2, 0.0, 0.2) + gl_FragColor * 0.8;
#endif
}
