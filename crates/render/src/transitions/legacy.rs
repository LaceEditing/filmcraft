//! The original (pre-26) transition implementations, kept bit-for-bit for the Legacy and Obsolete
//! folders and for the dissolves whose output the golden images pin (Cross Dissolve, Dip to
//! Black/White, Film/Additive Dissolve, Wipe).

use filmcraft_geom::Affine;
use filmcraft_project::{EffectInstance, ParamValue};
use rayon::prelude::*;

use crate::image::Image;

fn dir(e: &EffectInstance) -> u32 {
    match e.param("direction").map(|p| &p.value) {
        Some(ParamValue::Choice(c)) => *c,
        _ => 3,
    }
}

/// Mask-based mix: out = A·(1-m) + B·m with m = f(x, y) ∈ [0,1].
fn masked(a: &Image, b: &Image, m: impl Fn(f32, f32) -> f32 + Sync) -> Image {
    let (w, h) = (a.w, a.h);
    let mut out = Image::new(w, h);
    out.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        let v = (y as f32 + 0.5) / h as f32;
        for x in 0..w {
            let u = (x as f32 + 0.5) / w as f32;
            let k = m(u, v).clamp(0.0, 1.0);
            let i = (y * w + x) * 4;
            for c in 0..4 {
                row[x * 4 + c] = a.px[i + c] * (1.0 - k) + b.px[i + c] * k;
            }
        }
    });
    out
}

/// `a` and `b` mixed `p` of the way to `b`, pixel by pixel, with `lerp`.
fn mixed(a: &Image, b: &Image, p: f32, lerp: fn([f32; 4], [f32; 4], f32) -> [f32; 4]) -> Image {
    let mut out = Image::new(a.w, a.h);
    out.px.par_chunks_mut(4).zip(a.px.par_chunks(4).zip(b.px.par_chunks(4))).for_each(|(o, (x, y))| {
        if let (Ok(x), Ok(y)) = (<[f32; 4]>::try_from(x), <[f32; 4]>::try_from(y)) {
            o.copy_from_slice(&lerp(x, y, p));
        }
    });
    out
}

/// Premultiplied "over" on linear light (the legacy transitions' own; a Normal layer now mixes its
/// partly covered pixels on Premiere's curve, `blend::curve_mix`).
fn over(dst: &mut Image, src: &Image) {
    dst.px.par_chunks_mut(4).zip(src.px.par_chunks(4)).for_each(|(d, s)| {
        if let (Some(&sa), true) = (s.get(3), d.len() == 4 && s.len() == 4) {
            let k = 1.0 - sa;
            for (dv, sv) in d.iter_mut().zip(s) {
                *dv = sv + *dv * k;
            }
        }
    });
}

fn shifted(img: &Image, dx: f64, dy: f64) -> Image {
    img.transformed(img.w, img.h, &Affine::translate(dx, dy))
}

/// Soft edge width in uv units.
const EDGE: f32 = 0.004;

fn step(edge: f32, x: f32) -> f32 {
    ((x - edge) / EDGE + 0.5).clamp(0.0, 1.0)
}

/// Render `e` if it is one of the legacy implementations; `None` for every other id.
pub(super) fn apply(e: &EffectInstance, a: &Image, b: &Image, p: f32) -> Option<Image> {
    let id = e.effect.as_str();
    let base = id.strip_suffix("_legacy").unwrap_or(id);
    let known = matches!(
        id,
        "cross_dissolve"
            | "cross_dissolve_legacy"
            | "film_dissolve"
            | "film_dissolve_legacy"
            | "additive_dissolve"
            | "additive_dissolve_legacy"
            | "dip_to_black"
            | "dip_to_black_legacy"
            | "dip_to_white"
            | "dip_to_white_legacy"
            | "wipe"
            | "clock_wipe_legacy"
            | "radial_wipe_legacy"
            | "venetian_blinds"
            | "checker_wipe"
            | "gradient_wipe"
            | "center_split"
            | "split_legacy"
            | "band_slide"
            | "push_legacy"
            | "whip_legacy"
            | "slide_legacy"
            | "cross_zoom_legacy"
            | "flip_over"
            | "cube_spin"
            | "page_turn"
    );
    if !known {
        return None;
    }
    Some(legacy(base, e, a, b, p))
}

fn legacy(id: &str, e: &EffectInstance, a: &Image, b: &Image, p: f32) -> Image {
    let (w, h) = (a.w as f64, a.h as f64);
    let aspect = (a.w as f32) / (a.h as f32).max(1.0);
    let pd = p as f64;
    match id {
        // Premiere Pro 27.0 mixes a Cross Dissolve's sides on the 8-bit values themselves and a Film
        // Dissolve's on its linear light (a 2.4 power): measured on 17 x 17 grids of levels. Its
        // Cross Dissolve (Legacy) mixes on the 8-bit values too, at an even pace (`p` straight,
        // not eased): measured the same way, FilmCraft's earlier linear-light mix was up to 73
        // levels off mid-way. The other legacy ones keep FilmCraft's earlier maths.
        "cross_dissolve" => mixed(a, b, p, crate::blend::code_lerp),
        "film_dissolve" if e.effect == "film_dissolve" => mixed(a, b, p, crate::blend::curve_lerp),
        "film_dissolve" => {
            // blend in a gamma-2.2-like space for a filmic, less-dippy dissolve
            let mut out = Image::new(a.w, a.h);
            out.px.par_iter_mut().zip(a.px.par_iter().zip(b.px.par_iter())).for_each(|(o, (x, y))| {
                let g = 1.0 / 2.2;
                let v = x.max(0.0).powf(g) * (1.0 - p) + y.max(0.0).powf(g) * p;
                *o = v.powf(2.2);
            });
            out
        }
        "additive_dissolve" => {
            let (ka, kb) = ((2.0 * (1.0 - p)).min(1.0), (2.0 * p).min(1.0));
            let mut out = Image::new(a.w, a.h);
            out.px.par_iter_mut().zip(a.px.par_iter().zip(b.px.par_iter())).for_each(|(o, (x, y))| *o = (x * ka + y * kb).min(1.0));
            out
        }
        "dip_to_black" | "dip_to_white" => {
            let col = if id == "dip_to_black" { [0.0, 0.0, 0.0, 1.0] } else { [1.0, 1.0, 1.0, 1.0] };
            let mut out = Image::filled(a.w, a.h, col);
            let (src, k) = if p < 0.5 { (a, 1.0 - p * 2.0) } else { (b, (p - 0.5) * 2.0) };
            // the clip at k over the colour, mixed as a layer at that opacity is (Premiere Pro 27.0
            // fades it on its linear light: `blend::curve_mix`)
            let mut s = src.clone();
            s.scale_alpha(k);
            if crate::blend::mixes_on_curve(crate::blend::Blend::Normal, k) && !e.effect.ends_with("_legacy") {
                out.px.par_chunks_mut(4).zip(s.px.par_chunks(4)).for_each(|(o, x)| {
                    if let (Ok(d), Ok(x)) = (<[f32; 4]>::try_from(&*o), <[f32; 4]>::try_from(x)) {
                        o.copy_from_slice(&crate::blend::curve_mix(d, x));
                    }
                });
            } else {
                over(&mut out, &s);
            }
            out
        }
        "wipe" => {
            let d = dir(e);
            masked(a, b, move |u, v| match d {
                0 => 1.0 - step(p, v), // from north: B grows from top
                1 => step(1.0 - p, u),
                2 => step(1.0 - p, v),
                _ => 1.0 - step(p, u),
            })
        }
        "clock_wipe" | "radial_wipe" => masked(a, b, |u, v| {
            let ang = ((u - 0.5) * aspect).atan2(-(v - 0.5)) / std::f32::consts::TAU;
            let ang = ang.rem_euclid(1.0);
            1.0 - step(p, ang)
        }),
        "venetian_blinds" => masked(a, b, |_, v| 1.0 - step(p, (v * 10.0).fract())),
        "checker_wipe" => masked(a, b, |u, v| {
            let cxv = (u * 8.0).floor() as i32 + (v * 8.0).floor() as i32;
            let off = if cxv % 2 == 0 { 0.0 } else { 0.5 };
            1.0 - step((p * 2.0 - off).clamp(0.0, 1.0), (u * 8.0).fract())
        }),
        "gradient_wipe" => {
            let soft = e.f64_at("softness", filmcraft_time::Tick::ZERO) as f32 / 100.0 + 0.02;
            masked(a, b, move |u, v| {
                let g = (u * 0.7 + v * 0.3).clamp(0.0, 1.0);
                ((p * (1.0 + soft) - g) / soft).clamp(0.0, 1.0)
            })
        }
        "center_split" => {
            let mut out = b.clone();
            let off_x = w * 0.5 * pd;
            let off_y = h * 0.5 * pd;
            let quads = [(-off_x, -off_y, 0.0, 0.0), (off_x, -off_y, 0.5, 0.0), (-off_x, off_y, 0.0, 0.5), (off_x, off_y, 0.5, 0.5)];
            for (dx, dy, qx, qy) in quads {
                let mut q = masked(a, &Image::new(a.w, a.h), move |u, v| if u >= qx && u < qx + 0.5 && v >= qy && v < qy + 0.5 { 0.0 } else { 1.0 });
                q = shifted(&q, dx, dy);
                over(&mut out, &q);
            }
            out
        }
        "split" => {
            let mut out = b.clone();
            let left = masked(a, &Image::new(a.w, a.h), |u, _| if u < 0.5 { 0.0 } else { 1.0 });
            let right = masked(a, &Image::new(a.w, a.h), |u, _| if u >= 0.5 { 0.0 } else { 1.0 });
            over(&mut out, &shifted(&left, -w * 0.5 * pd, 0.0));
            over(&mut out, &shifted(&right, w * 0.5 * pd, 0.0));
            out
        }
        "band_slide" => {
            let mut out = a.clone();
            let bands = 6;
            let bb = masked(&Image::new(a.w, a.h), b, |_, _| 1.0);
            for i in 0..bands {
                let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
                let band = masked(&Image::new(a.w, a.h), &bb, move |_, v| if (v * bands as f32).floor() as i32 == i { 1.0 } else { 0.0 });
                over(&mut out, &shifted(&band, sign * w * (1.0 - pd), 0.0));
            }
            out
        }
        "push" | "whip" => {
            let (dx, dy) = match dir(e) {
                0 => (0.0, h),
                1 => (-w, 0.0),
                2 => (0.0, -h),
                _ => (w, 0.0),
            };
            let ease = if id == "whip" { ease_in_out(pd) } else { pd };
            let mut out = shifted(a, dx * ease, dy * ease);
            over(&mut out, &shifted(b, dx * (ease - 1.0), dy * (ease - 1.0)));
            if id == "whip" {
                let s = (1.0 - (2.0 * pd - 1.0).abs()) as f32 * 40.0 * (a.w as f32 / 1920.0);
                if s > 0.5 {
                    crate::effects::gaussian(&mut out, s, 0.0, true);
                }
            }
            out
        }
        "slide" => {
            let (dx, dy) = match dir(e) {
                0 => (0.0, -h),
                1 => (w, 0.0),
                2 => (0.0, h),
                _ => (-w, 0.0),
            };
            let mut out = a.clone();
            over(&mut out, &shifted(b, dx * (1.0 - pd), dy * (1.0 - pd)));
            out
        }
        "cross_zoom" => {
            let z = 1.0 + 3.0 * (if pd < 0.5 { pd * 2.0 } else { (1.0 - pd) * 2.0 });
            let src = if pd < 0.5 { a } else { b };
            let m = Affine::translate(w / 2.0, h / 2.0).then_apply(&Affine::scale(z, z)).then_apply(&Affine::translate(-w / 2.0, -h / 2.0));
            let mut out = src.transformed(a.w, a.h, &m);
            let blur = (z as f32 - 1.0) * 6.0 * (a.w as f32 / 1920.0);
            if blur > 0.3 {
                crate::effects::gaussian(&mut out, blur, blur, true);
            }
            out
        }
        "flip_over" | "cube_spin" => {
            // Horizontal squeeze approximating a 3D rotation (A shrinks, then B grows).
            let (src, k) = if pd < 0.5 { (a, 1.0 - pd * 2.0) } else { (b, (pd - 0.5) * 2.0) };
            let k = k.max(0.001);
            let cxp = if id == "cube_spin" { if pd < 0.5 { 0.0 } else { w } } else { w / 2.0 };
            let m = Affine::translate(cxp, 0.0).then_apply(&Affine::scale(k, 1.0)).then_apply(&Affine::translate(-cxp, 0.0));
            if id == "cube_spin" {
                let ma = Affine::scale(1.0 - pd, 1.0);
                let mb = Affine::translate(w * (1.0 - pd), 0.0).then_apply(&Affine::scale(pd.max(0.001), 1.0));
                let mut out = a.transformed(a.w, a.h, &ma);
                over(&mut out, &b.transformed(a.w, a.h, &mb));
                return out;
            }
            src.transformed(a.w, a.h, &m)
        }
        "page_turn" => {
            // Diagonal fold line sweeping from the bottom-right corner, with a shaded curl band.
            let mut out = masked(a, b, |u, v| step(1.0 - p * 1.1, 1.0 - (u + v) * 0.5 + 0.0) * 0.0 + if (u + v) * 0.5 > 1.0 - p { 1.0 } else { 0.0 });
            let w_ = a.w;
            out.px.par_chunks_mut(w_ * 4).enumerate().for_each(|(y, row)| {
                for x in 0..w_ {
                    let u = x as f32 / a.w as f32;
                    let v = y as f32 / a.h as f32;
                    let d = (u + v) * 0.5 - (1.0 - p);
                    if d < 0.0 && d > -0.06 {
                        let shade = 0.75 + 0.25 * (-d / 0.06);
                        for c in 0..3 {
                            row[x * 4 + c] *= shade;
                        }
                    }
                }
            });
            out
        }
        _ => masked(a, b, |_, _| p),
    }
}

fn ease_in_out(t: f64) -> f64 {
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}
