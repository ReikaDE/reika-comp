#version 100

// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Like convert.frag, for textures drawn at less than half their size: each
// pixel is the average of a grid of samples over all that it covers, so
// small pictures of windows keep their text's weight and do not flicker.

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
#extension GL_OES_standard_derivatives : require

precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

// Samples per axis, 1 to 8. Linear filtering makes each cover two texels.
uniform float u_taps;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

//_COLOR_STAGES_

void main() {
    // What the pixel covers, however the texture is turned.
    vec2 across = dFdx(v_coords) / u_taps;
    vec2 down = dFdy(v_coords) / u_taps;
    vec2 first = v_coords - (across + down) * (u_taps - 1.0) * 0.5;
    vec4 color = vec4(0.0);
    for (int y = 0; y < 8; y++) {
        if (float(y) >= u_taps)
            break;
        for (int x = 0; x < 8; x++) {
            if (float(x) >= u_taps)
                break;
            color += texture2D(tex, first + across * float(x) + down * float(y));
        }
    }
    color /= u_taps * u_taps;
#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif
    color = cs_convert(color) * alpha;
#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif
    gl_FragColor = color;
}
