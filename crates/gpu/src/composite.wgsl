// FilmCraft GPU compositor.
// Layers are drawn as transformed quads; the fragment shader samples the source (YUV planes or
// RGBA) with manual bilinear filtering (textureLoad, so any float format works) and N×N
// supersampling over the pixel footprint when minifying, converts to linear light, premultiplies
// and scales by opacity. Normal layers blend into the Rgba16Float accumulator with fixed-function
// premultiplied "over"; Dissolve does too (each pixel is either dropped or drawn opaque). The other
// blend modes (`fs_blend`) read the accumulator under the layer from a copy (`backdrop`) and write
// the composited result, with the math of `filmcraft_render::blend::composite`.

struct U {
    m0: vec4<f32>,   // a b c d
    m1: vec4<f32>,   // e f out_w out_h
    src: vec4<f32>,  // src_w src_h chroma_w chroma_h
    p0: vec4<f32>,   // opacity, kind (0 rgba8 srgb straight, 1 rgba16f premul linear, 2 yuv), taps, transfer (0 srgb, 1 linear, 2 pq, 3 hlg)
    p1: vec4<f32>,   // y_off y_scale c_off c_scale (code units)
    p2: vec4<f32>,   // kr kb code_scale footprint
    p3: vec4<f32>,   // blend mode, alpha-plane scale (0: none), effect-source integer decimation, effect-source quarter turns
    // Colour management of HDR / wide-gamut Y'CbCr (`filmcraft_color::InputTransform`, #965):
    q0: vec4<f32>,   // on, curve (0 sdr, 1 linear, 2 pq, 3 hlg), HLG OOTF scale (0: none), reference white cd/m²
    q1: vec4<f32>,   // HLG OOTF luma weights, gamut matrix on
    q2: vec4<f32>,   // gamut matrix row 0, tone mapping on
    q3: vec4<f32>,   // gamut matrix row 1, tone-mapping source peak cd/m²
    q4: vec4<f32>,   // gamut matrix row 2, tone-mapping target peak cd/m²
    q5: vec4<f32>,   // desaturation luma weights, desaturation on
};

@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var tex0: texture_2d<f32>;
@group(0) @binding(2) var tex1: texture_2d<f32>;
@group(0) @binding(3) var tex2: texture_2d<f32>;
// The accumulator under the layer (blend modes other than Normal / Dissolve only).
@group(0) @binding(4) var backdrop: texture_2d<f32>;
// The alpha plane of a Y'CbCr source (ProRes 4444, ...); a dummy texture when `u.p3.y` is 0.
@group(0) @binding(5) var tex3: texture_2d<f32>;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) sp: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> VOut {
    var corners = array<vec2<f32>, 6>(vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0));
    let c = corners[vi];
    let s = c * u.src.xy;
    let o = vec2(u.m0.x * s.x + u.m0.z * s.y + u.m1.x, u.m0.y * s.x + u.m0.w * s.y + u.m1.y);
    var out: VOut;
    out.pos = vec4(o.x / u.m1.z * 2.0 - 1.0, 1.0 - o.y / u.m1.w * 2.0, 0.0, 1.0);
    out.sp = s;
    return out;
}

fn load4(t: texture_2d<f32>, p: vec2<f32>) -> vec4<f32> {
    let d = vec2<i32>(textureDimensions(t));
    // A position interpolated across the quad lands a few ulps beside a texel centre even when
    // the layer maps texels onto pixels exactly; weights of 1e-5 then leak the neighbours, which
    // effects like Gamma amplify near black. Within 1/4096 texel of a centre, load that texel.
    let q0 = p - 0.5;
    let r = round(q0);
    let q = select(q0, r, abs(q0 - r) < vec2(1.0 / 4096.0));
    let i = vec2<i32>(floor(q));
    let f = q - floor(q);
    let a = textureLoad(t, clamp(i, vec2(0), d - 1), 0);
    let b = textureLoad(t, clamp(i + vec2(1, 0), vec2(0), d - 1), 0);
    let cc = textureLoad(t, clamp(i + vec2(0, 1), vec2(0), d - 1), 0);
    let dd = textureLoad(t, clamp(i + vec2(1, 1), vec2(0), d - 1), 0);
    return mix(mix(a, b, f.x), mix(cc, dd, f.x), f.y);
}

fn srgb_to_linear(v: vec3<f32>) -> vec3<f32> {
    let lo = v / 12.92;
    let hi = pow((max(v, vec3(0.0)) + 0.055) / 1.055, vec3(2.4));
    return select(hi, lo, v <= vec3(0.04045));
}

fn pq_eotf(e: vec3<f32>) -> vec3<f32> {
    let m1 = 0.1593017578125; let m2 = 78.84375; let c1 = 0.8359375; let c2 = 18.8515625; let c3 = 18.6875;
    let p = pow(max(e, vec3(0.0)), vec3(1.0 / m2));
    return pow(max(p - c1, vec3(0.0)) / (c2 - c3 * p), vec3(1.0 / m1)) * 100.0;
}

fn hlg_inv(e: vec3<f32>) -> vec3<f32> {
    let a = 0.17883277; let b = 0.28466892; let c = 0.55991073;
    let lo = e * e / 3.0;
    let hi = (exp((e - c) / a) + b) / 12.0;
    return select(hi, lo, e <= vec3(0.5));
}

fn to_linear(v: vec3<f32>) -> vec3<f32> {
    let t = u32(u.p0.w);
    if t == 1u { return v; }
    if t == 2u { return pq_eotf(v); }
    if t == 3u { return hlg_inv(v); }
    return srgb_to_linear(clamp(v, vec3(0.0), vec3(1.0)));
}

// ---- colour management (`filmcraft_color::transform`), for `u.q0.x` = 1

// SMPTE ST 2084 on a 0..1 scale (1 = 10 000 cd/m²) and back.
fn pq1(e: f32) -> f32 {
    let m1 = 0.1593017578125; let m2 = 78.84375; let c1 = 0.8359375; let c2 = 18.8515625; let c3 = 18.6875;
    let p = pow(max(e, 0.0), 1.0 / m2);
    return pow(max(p - c1, 0.0) / (c2 - c3 * p), 1.0 / m1);
}
fn pq1_inv(y: f32) -> f32 {
    let m1 = 0.1593017578125; let m2 = 78.84375; let c1 = 0.8359375; let c2 = 18.8515625; let c3 = 18.6875;
    let p = pow(clamp(y, 0.0, 1.0), m1);
    return pow((c1 + c2 * p) / (1.0 + c3 * p), m2);
}

// ITU-R BT.2390 EETF (`bt2390_eetf`), source peak s to target peak d, in cd/m².
fn eetf(nits: f32, s: f32, d: f32) -> f32 {
    if d >= s || nits <= 0.0 { return clamp(nits, 0.0, max(s, d)); }
    let smax = pq1_inv(s / 10000.0);
    let e1 = min(pq1_inv(nits / 10000.0) / smax, 1.0);
    let max_lum = pq1_inv(d / 10000.0) / smax;
    let ks = 1.5 * max_lum - 0.5;
    var e2 = e1;
    if e1 >= ks {
        let t = (e1 - ks) / (1.0 - ks);
        let t2 = t * t; let t3 = t2 * t;
        e2 = (2.0 * t3 - 3.0 * t2 + 1.0) * ks + (t3 - 2.0 * t2 + t) * (1.0 - ks) + (-2.0 * t3 + 3.0 * t2) * max_lum;
    }
    return pq1(e2 * smax) * 10000.0;
}

// Signal → working linear: `InputTransform::convert` (curve, HLG OOTF, gamut matrix, tone
// mapping, desaturation into the working gamut). The CPU's decode tables clamp the signal to 0..1.
fn managed(rgb: vec3<f32>) -> vec3<f32> {
    let v = clamp(rgb, vec3(0.0), vec3(1.0));
    let curve = u32(u.q0.y);
    let white = u.q0.w;
    var c = v;
    if curve == 0u { c = srgb_to_linear(v); }
    if curve == 2u { c = vec3(pq1(v.r), pq1(v.g), pq1(v.b)) * (10000.0 / white); }
    if curve == 3u { c = hlg_inv(v); }
    if u.q0.z > 0.0 {
        let ys = max(dot(u.q1.xyz, c), 0.0);
        var g = 0.0;
        if ys > 0.0 { g = u.q0.z * pow(ys, 0.2); }
        c = c * g;
    }
    if u.q1.w > 0.5 {
        c = vec3(dot(u.q2.xyz, c), dot(u.q3.xyz, c), dot(u.q4.xyz, c));
    }
    if u.q2.w > 0.5 {
        let m = max(max(c.r, c.g), c.b);
        if m > 0.0 {
            let nits = m * white;
            var k = 1.0;
            if nits >= u.q3.w {
                k = u.q4.w / white / m;
            } else if nits > 1e-6 {
                k = eetf(nits, u.q3.w, u.q4.w) / nits;
            }
            c = c * k;
        }
    }
    if u.q5.w > 0.5 {
        let mn = min(min(c.r, c.g), c.b);
        if mn < 0.0 {
            let y = dot(u.q5.xyz, c);
            if y <= 0.0 {
                c = vec3(0.0);
            } else {
                c = max(y + (c - y) * (y / (y - mn)), vec3(0.0));
            }
        }
    }
    return c;
}

// One linear premultiplied sample at source position p.
fn sample(p: vec2<f32>) -> vec4<f32> {
    let kind = u32(u.p0.y);
    if kind == 0u {
        // rgba8 sRGB texture: loads are already linear, straight alpha
        let c = load4(tex0, p);
        return vec4(c.rgb * c.a, c.a);
    }
    if kind == 1u {
        return load4(tex0, p);
    }
    let cs = u.p2.z;
    let yc = load4(tex0, p).r * cs;
    let cp = p * u.src.zw / u.src.xy;
    let cb = load4(tex1, cp).r * cs;
    let cr = load4(tex2, cp).r * cs;
    let y = (yc - u.p1.x) / u.p1.y;
    let b = (cb - u.p1.z) / u.p1.w;
    let r = (cr - u.p1.z) / u.p1.w;
    let kr = u.p2.x; let kb = u.p2.y; let kg = 1.0 - kr - kb;
    let R = y + 2.0 * (1.0 - kr) * r;
    let B = y + 2.0 * (1.0 - kb) * b;
    let G = (y - kr * R - kb * B) / kg;
    // straight alpha from the alpha plane (full resolution, like luma), premultiplied here
    var a = 1.0;
    if u.p3.y > 0.0 {
        a = clamp(load4(tex3, p).r * u.p3.y, 0.0, 1.0);
    }
    var lin = to_linear(vec3(R, G, B));
    if u.q0.x > 0.5 { lin = managed(vec3(R, G, B)); }
    return vec4(lin * a, a);
}

// The layer's premultiplied linear colour at this pixel, before its opacity.
fn layer_raw(sp: vec2<f32>) -> vec4<f32> {
    let n = max(u32(u.p0.z), 1u);
    let fp = u.p2.w;
    var acc = vec4(0.0);
    for (var j = 0u; j < n; j++) {
        for (var i = 0u; i < n; i++) {
            let off = (vec2(f32(i), f32(j)) + 0.5) / f32(n) - 0.5;
            acc += sample(sp + off * fp);
        }
    }
    return acc / f32(n * n);
}

// The layer's premultiplied linear colour at this pixel, opacity applied.
fn layer_color(sp: vec2<f32>) -> vec4<f32> {
    return layer_raw(sp) * u.p0.x;
}

// ---- Dissolve: the CPU's 64-bit pixel hash (`blend::hash2`), on 32-bit halves (lo, hi).

// Full 64-bit product of two u32.
fn mul32(a: u32, b: u32) -> vec2<u32> {
    let a0 = a & 0xffffu; let a1 = a >> 16u; let b0 = b & 0xffffu; let b1 = b >> 16u;
    let p00 = a0 * b0; let p01 = a0 * b1; let p10 = a1 * b0; let p11 = a1 * b1;
    let mid = (p00 >> 16u) + (p01 & 0xffffu) + (p10 & 0xffffu);
    return vec2((mid << 16u) | (p00 & 0xffffu), p11 + (p01 >> 16u) + (p10 >> 16u) + (mid >> 16u));
}

// Wrapping 64-bit multiply.
fn mul64(a: vec2<u32>, b: vec2<u32>) -> vec2<u32> {
    let p = mul32(a.x, b.x);
    return vec2(p.x, p.y + a.x * b.y + a.y * b.x);
}

// 64-bit shift right by 0 < n < 32.
fn shr64(a: vec2<u32>, n: u32) -> vec2<u32> {
    return vec2((a.x >> n) | (a.y << (32u - n)), a.y >> n);
}

fn hash2(x: u32, y: u32) -> f32 {
    var h = mul64(vec2(x, 0u), vec2(0x7F4A7C15u, 0x9E3779B9u)) ^ mul64(vec2(y, 0u), vec2(0x27D4EB4Fu, 0xC2B2AE3Du));
    h = h ^ shr64(h, 31u);
    h = mul64(h, vec2(0x1CE4E5B9u, 0xBF58476Du));
    h = h ^ shr64(h, 29u);
    return f32(h.y >> 8u) / 16777216.0;
}

// Normal and Dissolve (fixed-function premultiplied "over").
@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    let c = layer_color(in.sp);
    if u32(u.p3.x) == 1u {
        // Dissolve: keep the pixel with probability alpha, then draw it opaque.
        let sa = c.a;
        if hash2(u32(in.pos.x), u32(in.pos.y)) >= sa {
            discard;
        }
        return vec4(c.rgb / sa, 1.0);
    }
    return c;
}

// ---- the other blend modes: W3C Compositing and Blending formulas on straight, sRGB-encoded
// colour with Premiere's differences, exactly as `filmcraft_render::blend` (no recursion in WGSL,
// so helpers are split out).

fn screen(b: f32, s: f32) -> f32 { return b + s - b * s; }

fn color_burn(b: f32, s: f32) -> f32 {
    if b >= 1.0 - 1e-4 { return 1.0; }
    if s <= 0.0 { return 0.0; }
    return 1.0 - min((1.0 - b) / s, 1.0);
}

fn color_dodge(b: f32, s: f32) -> f32 {
    if b <= 1e-4 { return 0.0; }
    if s >= 1.0 { return 1.0; }
    return min(b / (1.0 - s), 1.0);
}

fn hard_light(b: f32, s: f32) -> f32 {
    if s <= 0.5 { return b * 2.0 * s; }
    return screen(b, 2.0 * s - 1.0);
}

fn vivid_light(b: f32, s: f32) -> f32 {
    if s <= 0.5 { return color_burn(b, 2.0 * s); }
    return color_dodge(b, 2.0 * s - 1.0);
}

fn sep(mode: u32, b: f32, s: f32) -> f32 {
    switch mode {
        case 2u: { return min(b, s); }                       // Darken
        case 3u: { return b * s; }                           // Multiply
        case 4u: { return color_burn(b, s); }
        case 5u: { return max(b + s - 1.0, 0.0); }           // Linear Burn
        case 7u: { return max(b, s); }                       // Lighten
        case 8u: { return screen(b, s); }
        case 9u: { return color_dodge(b, s); }
        case 10u: { return b + s; }                          // Linear Dodge (Add, unclamped)
        case 12u: { return hard_light(s, b); }               // Overlay
        case 13u: {                                          // Soft Light (Premiere's: √b)
            if s <= 0.5 { return b - (1.0 - 2.0 * s) * b * (1.0 - b); }
            return b + (2.0 * s - 1.0) * (sqrt(max(b, 0.0)) - b);
        }
        case 14u: { return hard_light(b, s); }
        case 15u: { return vivid_light(b, s); }
        case 16u: { return b + 2.0 * s - 1.0; }              // Linear Light (unclamped)
        case 17u: {                                          // Pin Light
            if s <= 0.5 { return min(b, 2.0 * s); }
            return max(b, 2.0 * s - 1.0);
        }
        case 18u: { return select(0.0, 1.0, b + s >= 1.0 - 1e-3); } // Hard Mix
        case 19u: { return abs(b - s); }                     // Difference
        case 20u: { return b + s - 2.0 * b * s; }            // Exclusion
        case 21u: { return b - s; }                          // Subtract (unclamped)
        case 22u: { return b / max(s, 1e-4); }               // Divide (0 / 0 = 0, unclamped)
        default: { return s; }
    }
}

// Rec. 601 luma, exactly (Premiere's; the W3C rounds it to 0.3, 0.59, 0.11).
fn lum(c: vec3<f32>) -> f32 { return dot(c, vec3(0.299, 0.587, 0.114)); }

// Rec. 709 luma: what Premiere's Darker and Lighter Color compare.
fn luma709(c: vec3<f32>) -> f32 { return dot(c, vec3(0.2126, 0.7152, 0.0722)); }

fn clip_color(c: vec3<f32>) -> vec3<f32> {
    let l = lum(c);
    let n = min(min(c.r, c.g), c.b);
    let x = max(max(c.r, c.g), c.b);
    var o = c;
    if n < 0.0 { o = l + (o - l) * l / max(l - n, 1e-6); }
    if x > 1.0 { o = l + (o - l) * (1.0 - l) / max(x - l, 1e-6); }
    return o;
}

fn set_lum(c: vec3<f32>, l: f32) -> vec3<f32> { return clip_color(c + (l - lum(c))); }

fn sat(c: vec3<f32>) -> f32 { return max(max(c.r, c.g), c.b) - min(min(c.r, c.g), c.b); }

fn set_sat(c: vec3<f32>, s: f32) -> vec3<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    if mx - mn <= 1e-6 { return vec3(0.0); }
    return (c - mn) * s / (mx - mn);
}

fn blend_rgb(mode: u32, b: vec3<f32>, s: vec3<f32>) -> vec3<f32> {
    switch mode {
        case 23u: { return set_lum(set_sat(s, sat(b)), lum(b)); } // Hue
        case 24u: { return set_lum(set_sat(b, sat(s)), lum(b)); } // Saturation
        case 25u: { return set_lum(s, lum(b)); }                  // Color
        case 26u: { return set_lum(b, lum(s)); }                  // Luminosity
        case 6u: { return select(b, s, luma709(s) < luma709(b)); } // Darker Color
        case 11u: { return select(b, s, luma709(s) > luma709(b)); } // Lighter Color
        default: { return vec3(sep(mode, b.r, s.r), sep(mode, b.g, s.g), sep(mode, b.b, s.b)); }
    }
}

fn linear_to_srgb(v: vec3<f32>) -> vec3<f32> {
    let hi = 1.055 * pow(max(v, vec3(0.0)), vec3(1.0 / 2.4)) - 0.055;
    return select(hi, v * 12.92, v <= vec3(0.0031308));
}

// Effect sources are axis-aligned integer-decimated working images. Raster-interpolated source
// coordinates can mix adjacent texels at a nominal pixel center, inventing alpha near zero.
// Keep the regular transformed/minified layer path unchanged; only this source draw uses its
// exact working-pixel position and the host's integer decimation.
// The working image may be the source turned clockwise by `u.p3.w` quarter turns (display
// rotation): its pixel is found on the source's decimated grid, as the CPU turns it after decimating.
@fragment
fn fs_fx_source(in: VOut) -> @location(0) vec4<f32> {
    let p = in.pos.xy;
    let size = u.m1.zw;
    var s = p;
    switch u32(u.p3.w) {
        case 1u: { s = vec2(p.y, size.x - p.x); }
        case 2u: { s = size - p; }
        case 3u: { s = vec2(size.y - p.y, p.x); }
        default: {}
    }
    return layer_color(s * u.p3.z);
}

// Blend modes that need the destination: written without fixed-function blending.
@fragment
fn fs_blend(in: VOut) -> @location(0) vec4<f32> {
    let raw = layer_raw(in.sp);
    if raw.a <= 0.0 {
        discard;
    }
    let d = textureLoad(backdrop, vec2<i32>(in.pos.xy), 0);
    let da = d.a;
    let mode = u32(u.p3.x);
    let sp = raw * u.p0.x;
    // Normal and the internal code-value mix (27) keep their opacity over nothing: plain "over"
    if da <= 0.0 && (mode == 0u || mode == 27u) {
        return sp + d * (1.0 - sp.a);
    }
    // with nothing under it a blended layer is drawn as it is, at full opacity (as Premiere draws it)
    if da <= 0.0 {
        return raw + d * (1.0 - raw.a);
    }
    let sa = sp.a;
    if sa <= 0.0 {
        discard;
    }
    // Normal: mixed on Premiere's linear light, a 2.4 power of the encoded values
    // (`blend::curve_mix`), for its partly covered pixels and any opacity
    if mode == 0u {
        let ao = sa + da - sa * da;
        let ms = pow(clamp(linear_to_srgb(sp.rgb / sa), vec3(0.0), vec3(1.0)), vec3(2.4));
        let mb = pow(clamp(linear_to_srgb(d.rgb / da), vec3(0.0), vec3(1.0)), vec3(2.4));
        let m = (sa * ms + (1.0 - sa) * da * mb) / ao;
        return vec4(srgb_to_linear(pow(clamp(m, vec3(0.0), vec3(1.0)), vec3(1.0 / 2.4))) * ao, ao);
    }
    let cs = linear_to_srgb(sp.rgb / sa);
    let cb = linear_to_srgb(d.rgb / da);
    let bl = blend_rgb(mode, cb, cs);
    // Linear Dodge, Linear Light, Subtract and Divide go into the mix unclamped (as Premiere's do)
    let b = select(clamp(bl, vec3(0.0), vec3(1.0)), bl, mode == 10u || mode == 16u || mode == 21u || mode == 22u);
    // source-over of the blended colour on the encoded straight values, as Premiere mixes it
    let ao = sa + da - sa * da;
    let enc = (sa * (1.0 - da) * cs + (1.0 - sa) * da * cb + sa * da * b) / ao;
    return vec4(srgb_to_linear(clamp(enc, vec3(0.0), vec3(1.0))) * ao, ao);
}

// ---- final pass: accumulator (linear premul) over black → sRGB target

@group(0) @binding(0) var accum: texture_2d<f32>;

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vi & 2u) * 2.0 - 1.0;
    return vec4(x, y, 0.0, 1.0);
}

@fragment
fn fs_full(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let px = textureLoad(accum, vec2<i32>(pos.xy), 0);
    let a = clamp(px.a, 0.0, 1.0);
    // a partly transparent pixel flattens onto black as Premiere's: its own colour's encoded
    // value times its alpha (`filmcraft_render::image::over_black_row`)
    if a > 0.0 && a < 1.0 {
        return vec4(linear_to_srgb(clamp(px.rgb / a, vec3(0.0), vec3(1.0))) * a, 1.0);
    }
    let c = clamp(px.rgb, vec3(0.0), vec3(1.0));
    let lo = c * 12.92;
    let hi = 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055;
    return vec4(select(hi, lo, c <= vec3(0.0031308)), 1.0);
}
