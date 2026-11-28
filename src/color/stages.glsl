// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Color conversion stages, shared by every shader that draws (src/color).
// Decode the source transfer function to light relative to reference
// white, convert primaries with one matrix, encode for the target. A new
// transfer function is a case in cs_decode and cs_encode, not a new shader.
// Transfer functions: 0 sRGB, 1 gamma 2.2, 2 PQ, 3 extended linear (as
// color::Transfer). u_cs_on is 0 for the identity: nothing is touched.

uniform float u_cs_on;
uniform float u_cs_src_tf;
uniform float u_cs_src_ref;
uniform mat3 u_cs_matrix;
uniform float u_cs_dst_tf;
uniform float u_cs_dst_ref;

const float CS_M1 = 0.1593017578125;
const float CS_M2 = 78.84375;
const float CS_C1 = 0.8359375;
const float CS_C2 = 18.8515625;
const float CS_C3 = 18.6875;

vec3 cs_decode(vec3 c, float tf, float ref) {
    if (tf < 0.5) {
        vec3 lo = c / 12.92;
        vec3 hi = pow((c + 0.055) / 1.055, vec3(2.4));
        return mix(lo, hi, step(vec3(0.04045), c));
    }
    if (tf < 1.5) return pow(max(c, 0.0), vec3(2.2));
    if (tf < 2.5) {
        vec3 ep = pow(clamp(c, 0.0, 1.0), vec3(1.0 / CS_M2));
        vec3 y = pow(max(ep - CS_C1, 0.0) / (CS_C2 - CS_C3 * ep), vec3(1.0 / CS_M1));
        return y * 10000.0 / ref;
    }
    return c;
}

vec3 cs_encode(vec3 light, float tf, float ref) {
    if (tf < 0.5) {
        vec3 l = clamp(light, 0.0, 1.0);
        vec3 lo = l * 12.92;
        vec3 hi = 1.055 * pow(l, vec3(1.0 / 2.4)) - 0.055;
        return mix(lo, hi, step(vec3(0.0031308), l));
    }
    if (tf < 1.5) return pow(clamp(light, 0.0, 1.0), vec3(1.0 / 2.2));
    if (tf < 2.5) {
        vec3 y = clamp(light * ref / 10000.0, 0.0, 1.0);
        vec3 ym = pow(y, vec3(CS_M1));
        return pow((CS_C1 + CS_C2 * ym) / (1.0 + CS_C3 * ym), vec3(CS_M2));
    }
    return light;
}

// A premultiplied color from the source description to the target's.
vec4 cs_convert(vec4 c) {
    if (u_cs_on < 0.5 || c.a <= 0.0) return c;
    vec3 straight = c.rgb / c.a;
    vec3 light = cs_decode(straight, u_cs_src_tf, u_cs_src_ref);
    vec3 encoded = cs_encode(u_cs_matrix * light, u_cs_dst_tf, u_cs_dst_ref);
    return vec4(encoded * c.a, c.a);
}
