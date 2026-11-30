//! Mask coverage (CPU reference; `filmcraft_gpu::GpuMask` runs the same math in WGSL).
//!
//! Each [`Mask`] is flattened to a polygon in working-image pixels (chord error ≤ 0.05 px). For
//! a pixel centre `p` the signed distance `sd` to the polygon (positive inside, nonzero winding)
//! gives the mask's hard coverage `u = clamp(sd + expansion + 0.5, 0, 1)`: the analytic
//! box-filtered coverage of the (expanded) edge, a one-pixel ramp across it. Its Feather blurs
//! that plane with a Gaussian of σ = [`FEATHER_SIGMA`] × Feather, as Premiere Pro feathers (its
//! 2027 renders of feathered ellipses, rectangles and triangles: a corner falls to a quarter, a
//! wide feather on a curve narrows it, which a falloff over the distance to the edge does not
//! do); then `m = opacity · (inverted ? 1 − c : c)`. Masks combine top to bottom with their
//! [`MaskMode`]. All of this runs in linear light on the
//! premultiplied working image: a masked effect is `lerp(original, effected, coverage)` per
//! channel, an opacity mask scales the layer's premultiplied pixels.

use filmcraft_project::{EffectInstance, Mask, MaskMode};
use filmcraft_time::Tick;
use rayon::prelude::*;

use crate::image::Image;

/// Flattening tolerance in working pixels.
pub const FLATTEN_TOLERANCE: f64 = 0.05;

/// One mask ready for rasterizing, in working-image pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct FlatMask {
    /// Closed polygon (last vertex connects to the first).
    pub pts: Vec<[f32; 2]>,
    pub feather: f32,
    pub expansion: f32,
    /// 0..1.
    pub opacity: f32,
    pub inverted: bool,
    pub mode: MaskMode,
}

/// Flatten the active masks (mode ≠ None) at clip time `t`. `px_scale` = working pixels per clip pixel.
pub fn prepare(masks: &[Mask], t: Tick, px_scale: f32) -> Vec<FlatMask> {
    let s = px_scale as f64;
    masks
        .iter()
        .filter(|m| m.mode != MaskMode::None)
        .map(|m| {
            let path = m.path_at(t);
            let pts = path.flatten(FLATTEN_TOLERANCE / s.max(1e-6)).into_iter().map(|p| [(p.x * s) as f32, (p.y * s) as f32]).collect();
            FlatMask {
                pts,
                feather: (m.feather.f64_at(t).max(0.0) * s) as f32,
                expansion: (m.expansion.f64_at(t) * s) as f32,
                opacity: (m.opacity.f64_at(t) / 100.0).clamp(0.0, 1.0) as f32,
                inverted: m.inverted,
                mode: m.mode,
            }
        })
        .collect()
}

/// Premiere's mask feather is a Gaussian edge: σ = this × Feather, centred on the (expanded)
/// edge (fitted to Premiere renders of feathered ellipse and rectangle masks: rms < 0.5/255).
pub const FEATHER_SIGMA: f32 = 0.362;

/// erf(x), Abramowitz & Stegun 7.1.26 (|error| < 1.5e-7).
#[inline]
pub fn erf(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let y = 1.0 - (((((1.061_405_4 * t - 1.453_152) * t) + 1.421_413_8) * t - 0.284_496_74) * t + 0.254_829_6) * t * (-x * x).exp();
    if x < 0.0 { -y } else { y }
}

/// Hard coverage of a signed (expanded) distance: a one-pixel antialiased edge.
#[inline]
pub fn edge(s: f32) -> f32 {
    (s + 0.5).clamp(0.0, 1.0)
}

/// Distance band beyond which hard coverage is saturated (0 or 1).
fn band(m: &FlatMask) -> f32 {
    m.expansion.abs() + 1.5
}

#[inline]
fn seg_dist2(px: f32, py: f32, a: [f32; 2], b: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let (qx, qy) = (px - a[0], py - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 { ((qx * dx + qy * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
    let (ex, ey) = (qx - dx * t, qy - dy * t);
    ex * ex + ey * ey
}

/// Hard coverage of one mask for row `y` into `out` (length = width). Reference per-row
/// algorithm: winding from the row's sorted edge crossings, distance only against edges within
/// the band.
fn hard_row(m: &FlatMask, y: usize, out: &mut [f32]) {
    let n = m.pts.len();
    let py = y as f32 + 0.5;
    let b = band(m);
    let value = |sd: f32| edge(sd + m.expansion);
    if n < 3 {
        out.fill(value(-b));
        return;
    }
    // crossings of the scanline with the polygon edges (x, direction)
    let mut cross: Vec<(f32, i32)> = Vec::new();
    // edges within the band of this row: (a, b, min x, max x)
    let mut near: Vec<([f32; 2], [f32; 2], f32, f32)> = Vec::new();
    for i in 0..n {
        let a = m.pts[i];
        let c = m.pts[(i + 1) % n];
        if (a[1] <= py) != (c[1] <= py) {
            let t = (py - a[1]) / (c[1] - a[1]);
            cross.push((a[0] + (c[0] - a[0]) * t, if c[1] > a[1] { 1 } else { -1 }));
        }
        if py >= a[1].min(c[1]) - b && py <= a[1].max(c[1]) + b {
            near.push((a, c, a[0].min(c[0]) - b, a[0].max(c[0]) + b));
        }
    }
    cross.sort_by(|p, q| p.0.total_cmp(&q.0));
    let mut ci = 0;
    let mut wind = 0;
    let b2 = b * b;
    for (x, o) in out.iter_mut().enumerate() {
        let px = x as f32 + 0.5;
        while ci < cross.len() && cross[ci].0 < px {
            wind += cross[ci].1;
            ci += 1;
        }
        let inside = wind != 0;
        let mut d2 = b2;
        for (a, c, x0, x1) in &near {
            if px >= *x0 && px <= *x1 {
                d2 = d2.min(seg_dist2(px, py, *a, *c));
            }
        }
        let d = d2.sqrt();
        *o = value(if inside { d } else { -d });
    }
}

/// One mask's hard coverage over a `w`×`h` image (its shape and expansion, no feather, opacity
/// or inversion).
pub fn hard_plane(m: &FlatMask, w: usize, h: usize) -> Vec<f32> {
    let mut plane = vec![0.0f32; w.saturating_mul(h)];
    if w > 0 {
        plane.par_chunks_mut(w).enumerate().for_each(|(y, row)| hard_row(m, y, row));
    }
    plane
}

/// Combined coverage of `masks` over a `w`×`h` image from each active mask's hard coverage
/// (`hard`; `None` gives up): feathered (blurred), inverted, scaled by opacity and combined with
/// its mode. `None` when there is no active mask (the effect applies everywhere).
pub fn combine(masks: &[FlatMask], w: usize, h: usize, mut hard: impl FnMut(&FlatMask) -> Option<Vec<f32>>) -> Option<Vec<f32>> {
    let first = masks.iter().find(|m| m.mode != MaskMode::None)?;
    let n = w.saturating_mul(h);
    let mut acc = vec![first.mode.start(); n];
    if n == 0 {
        return Some(acc);
    }
    for m in masks.iter().filter(|m| m.mode != MaskMode::None) {
        let mut plane = hard(m)?;
        if plane.len() != n {
            return None;
        }
        let sigma = FEATHER_SIGMA * m.feather;
        if sigma > 0.3 && sigma.is_finite() {
            // (a mask running off the frame keeps going: the edge repeats)
            let mut im = Image { w, h, px: plane.iter().flat_map(|&v| [v, 0.0, 0.0, 0.0]).collect() };
            crate::effects::gaussian(&mut im, sigma, sigma, true);
            plane = im.px.as_chunks::<4>().0.iter().map(|p| p[0]).collect();
        }
        let (opacity, inverted, mode) = (m.opacity, m.inverted, m.mode);
        acc.par_iter_mut().zip(plane.par_iter()).for_each(|(a, &c)| {
            let c = c.clamp(0.0, 1.0);
            let v = opacity * if inverted { 1.0 - c } else { c };
            *a = mode.combine(*a, v).clamp(0.0, 1.0);
        });
    }
    Some(acc)
}

/// Combined coverage of `masks` over a `w`×`h` image, or `None` when there is no active mask
/// (the effect applies everywhere).
pub fn coverage(masks: &[FlatMask], w: usize, h: usize) -> Option<Vec<f32>> {
    combine(masks, w, h, |m| Some(hard_plane(m, w, h)))
}

/// Coverage of an effect's masks on a working image (`px_scale` working px per clip px).
pub fn effect_coverage(masks: &[Mask], t: Tick, px_scale: f32, w: usize, h: usize) -> Option<Vec<f32>> {
    if masks.is_empty() {
        return None;
    }
    coverage(&prepare(masks, t, px_scale), w, h)
}

/// A masked effect's picture: `img` (the effect applied) mixed into `original` by `cov`, on the
/// encoded values as Premiere Pro 2027 mixes it (`blend::code_lerp`): at a Tint's feathered mask
/// edge over orange, its red and blue give the same coverage only on code values (0.02 apart;
/// 0.20 on linear light, which FilmCraft used before).
pub fn mix(img: &mut Image, original: &Image, cov: &[f32]) {
    img.px.par_chunks_mut(4).zip(original.px.par_chunks(4)).zip(cov.par_iter()).for_each(|((p, o), &c)| {
        if let (Ok(e), Ok(o)) = (<[f32; 4]>::try_from(&*p), <[f32; 4]>::try_from(o)) {
            p.copy_from_slice(&crate::blend::code_lerp(o, e, c));
        }
    });
}

/// `img = lerp(original, img, cov)` on premultiplied linear light: an adjustment layer's opacity
/// and masks weighing its picture against the one under it (not measured against Premiere yet;
/// a masked effect on a clip mixes on code values, [`mix`]).
pub fn mix_linear(img: &mut Image, original: &Image, cov: &[f32]) {
    img.px.par_chunks_mut(4).zip(original.px.par_chunks(4)).zip(cov.par_iter()).for_each(|((p, o), &c)| {
        for (v, o) in p.iter_mut().zip(o) {
            *v = o + (*v - o) * c;
        }
    });
}

/// Scale premultiplied pixels by coverage (opacity masks).
pub fn scale_by(img: &mut Image, cov: &[f32]) {
    img.px.par_chunks_mut(4).zip(cov.par_iter()).for_each(|(p, &c)| {
        for v in p {
            *v *= c;
        }
    });
}

/// Apply an effect limited to its masks (Premiere: a masked effect only applies inside the mask).
pub fn apply_effect(img: &mut Image, e: &EffectInstance, cx: &crate::effects::FxCtx) {
    if !e.enabled || e.masks.is_empty() {
        crate::effects::apply(img, e, cx);
        return;
    }
    let Some(cov) = effect_coverage(&e.masks, cx.t, cx.mask_scale, img.w, img.h) else {
        crate::effects::apply(img, e, cx);
        return;
    };
    let original = img.clone();
    crate::effects::apply(img, e, cx);
    mix(img, &original, &cov);
}

/// Apply the masks of an item's Opacity effect to its layer (before Motion), if any.
pub fn apply_opacity_masks(img: &mut Image, item: &filmcraft_project::TrackItem, t: Tick, px_scale: f32) {
    let Some(op) = item.effect("opacity").filter(|e| e.enabled && !e.masks.is_empty()) else { return };
    if let Some(cov) = effect_coverage(&op.masks, t, px_scale, img.w, img.h) {
        scale_by(img, &cov);
    }
}

/// Brute-force coverage of one pixel of unfeathered masks (every edge; the definition the row
/// algorithm and the WGSL shader implement; a feathered mask's coverage is its blurred plane,
/// which needs the whole image). Feather is ignored. For tests and documentation.
pub fn coverage_at(masks: &[FlatMask], x: f32, y: f32) -> Option<f32> {
    let first = masks.iter().find(|m| m.mode != MaskMode::None)?;
    let mut acc = first.mode.start();
    for m in masks.iter().filter(|m| m.mode != MaskMode::None) {
        let n = m.pts.len();
        let mut wind = 0;
        let mut d2 = f32::INFINITY;
        for i in 0..n {
            let a = m.pts[i];
            let c = m.pts[(i + 1) % n];
            if (a[1] <= y) != (c[1] <= y) {
                let t = (y - a[1]) / (c[1] - a[1]);
                if a[0] + (c[0] - a[0]) * t < x {
                    wind += if c[1] > a[1] { 1 } else { -1 };
                }
            }
            d2 = d2.min(seg_dist2(x, y, a, c));
        }
        let d = if n < 3 { band(m) } else { d2.sqrt().min(band(m)) };
        let sd = if wind != 0 && n >= 3 { d } else { -d };
        let c = edge(sd + m.expansion);
        let v = m.opacity * if m.inverted { 1.0 - c } else { c };
        acc = m.mode.combine(acc, v).clamp(0.0, 1.0);
    }
    Some(acc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_geom::Vec2;
    use filmcraft_project::MaskPath;

    fn mask(path: MaskPath, feather: f64) -> Mask {
        let mut m = Mask::new("m", path);
        m.feather.value = filmcraft_project::ParamValue::Float(feather);
        m
    }

    #[test]
    fn hard_rect_is_exact_box_coverage() {
        // rect edges on pixel boundaries → exactly 1 inside, 0 outside; half-pixel edge → 0.5
        let m = mask(MaskPath::rect(2.0, 2.0, 6.5, 6.0), 0.0);
        let c = effect_coverage(&[m], Tick(0), 1.0, 10, 10).unwrap();
        assert_eq!(c[3 * 10 + 3], 1.0);
        assert_eq!(c[3 * 10 + 1], 0.0);
        assert!((c[3 * 10 + 6] - 0.5).abs() < 1e-6, "{}", c[3 * 10 + 6]);
        assert_eq!(c[8 * 10 + 3], 0.0);
    }

    #[test]
    fn ellipse_area_matches_analytic() {
        let (rx, ry) = (37.3, 21.7);
        let m = mask(MaskPath::ellipse(Vec2::new(50.2, 40.1), Vec2::new(rx, ry)), 0.0);
        let c = effect_coverage(&[m], Tick(0), 1.0, 100, 80).unwrap();
        let area: f64 = c.iter().map(|v| *v as f64).sum();
        let exact = std::f64::consts::PI * rx * ry;
        assert!((area - exact).abs() / exact < 0.002, "{area} vs {exact}");
    }

    #[test]
    fn feather_is_premieres_gaussian_edge() {
        let m = mask(MaskPath::rect(40.0, -100.0, 200.0, 200.0), 20.0);
        let c = effect_coverage(&[m], Tick(0), 1.0, 120, 4).unwrap();
        // edge at x = 40: 0.5 there, symmetric, monotonic
        let at = |x: usize| c[x];
        assert!((at(39) + at(40) - 1.0).abs() < 1e-4, "{} {}", at(39), at(40));
        for x in 1..100 {
            assert!(at(x + 1) >= at(x), "monotonic");
        }
        // 10-90 % across 2.563 σ = 0.928 × Feather (Premiere: 18.7 px at Feather 20)
        let cross = |v: f32| (0..119).find(|&x| at(x + 1) >= v).map(|x| x as f32 + (v - at(x)) / (at(x + 1) - at(x))).unwrap();
        let w = cross(0.9) - cross(0.1);
        assert!((w - 18.56).abs() < 0.6, "{w}");
        // saturated four σ away
        assert!(at(5) < 1e-3 && at(75) > 1.0 - 1e-3, "{} {}", at(5), at(75));
    }

    /// Premiere feathers by blurring the mask, so a square corner falls to a quarter (its 2027
    /// render: 66 of 255 at the corner of a rectangle feathered 50) and a wide feather pulls a
    /// curve's edge in. Before, the falloff followed the distance to the edge: half at a corner.
    #[test]
    fn a_feathered_corner_falls_to_a_quarter() {
        let m = mask(MaskPath::rect(100.0, 80.0, 300.0, 240.0), 50.0);
        let c = effect_coverage(&[m], Tick(0), 1.0, 400, 320).unwrap();
        let at = |x: usize, y: usize| c[y * 400 + x];
        let corner = (at(99, 79) + at(100, 80)) / 2.0;
        assert!((corner - 0.25).abs() < 0.02, "{corner}");
        assert!((at(99, 160) + at(100, 160) - 1.0).abs() < 0.01, "a straight edge stays at half");
        // a wide feather on an ellipse: the edge's middle pulls in towards the centre
        let e = mask(MaskPath::ellipse(Vec2::new(200.0, 160.0), Vec2::new(120.0, 80.0)), 150.0);
        let c = effect_coverage(&[e], Tick(0), 1.0, 400, 320).unwrap();
        assert!(c[160 * 400 + 80] < 0.45, "on the edge: {}", c[160 * 400 + 80]);
    }

    /// A masked effect mixes into the clip on code values (Premiere Pro 2027's masked Tint):
    /// half way between orange (230, 120, 40) and its tint (grey 143.77) is their mean in levels.
    #[test]
    fn a_masked_effect_mixes_on_code_values() {
        let lin = |v: f32| filmcraft_color::srgb_to_linear(v / 255.0);
        let original = Image::filled(1, 1, [lin(230.0), lin(120.0), lin(40.0), 1.0]);
        let mut img = Image::filled(1, 1, [lin(143.77), lin(143.77), lin(143.77), 1.0]);
        mix(&mut img, &original, &[0.5]);
        let got = img.get(0, 0);
        for (k, (o, t)) in [(230.0, 143.77), (120.0, 143.77), (40.0, 143.77)].into_iter().enumerate() {
            let level = filmcraft_color::linear_to_srgb(got[k]) * 255.0;
            assert!((level - (o + t) / 2.0).abs() < 0.05, "{k}: {level}");
        }
        assert_eq!(got[3], 1.0);
    }

    #[test]
    fn erf_is_accurate() {
        for (x, want) in [(0.0f32, 0.0f32), (0.5, 0.520_499_9), (1.0, 0.842_700_8), (2.0, 0.995_322_3), (-1.0, -0.842_700_8)] {
            assert!((erf(x) - want).abs() < 2e-6, "{x}: {}", erf(x));
        }
    }

    #[test]
    fn expansion_inverted_opacity_modes() {
        let mut m = mask(MaskPath::rect(10.0, 10.0, 20.0, 20.0), 0.0);
        m.expansion.value = filmcraft_project::ParamValue::Float(5.0);
        let c = effect_coverage(std::slice::from_ref(&m), Tick(0), 1.0, 30, 30).unwrap();
        assert_eq!(c[15 * 30 + 6], 1.0, "expanded by 5");
        assert_eq!(c[15 * 30 + 4], 0.0);
        m.inverted = true;
        m.opacity.value = filmcraft_project::ParamValue::Float(50.0);
        let c = effect_coverage(&[m.clone()], Tick(0), 1.0, 30, 30).unwrap();
        assert_eq!(c[15 * 30 + 15], 0.0);
        assert_eq!(c[2], 0.5);
        // subtract a hole from a big rect
        let mut big = mask(MaskPath::rect(0.0, 0.0, 30.0, 30.0), 0.0);
        big.mode = MaskMode::Add;
        let mut hole = mask(MaskPath::rect(10.0, 10.0, 20.0, 20.0), 0.0);
        hole.mode = MaskMode::Subtract;
        let c = effect_coverage(&[big, hole], Tick(0), 1.0, 30, 30).unwrap();
        assert_eq!(c[15 * 30 + 15], 0.0);
        assert_eq!(c[5 * 30 + 5], 1.0);
    }

    #[test]
    fn row_algorithm_matches_brute_force() {
        let mut a = mask(MaskPath::ellipse(Vec2::new(30.0, 25.0), Vec2::new(20.0, 12.0)), 0.0);
        a.expansion.value = filmcraft_project::ParamValue::Float(-2.0);
        let mut b = mask(MaskPath::polygon(&[Vec2::new(5.0, 5.0), Vec2::new(50.0, 10.0), Vec2::new(20.0, 45.0)]), 0.0);
        b.mode = MaskMode::Difference;
        b.inverted = true;
        let flat = prepare(&[a, b], Tick(0), 0.8);
        let (w, h) = (48, 40);
        let c = coverage(&flat, w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let r = coverage_at(&flat, x as f32 + 0.5, y as f32 + 0.5).unwrap();
                assert!((r - c[y * w + x]).abs() < 1e-5, "({x},{y}) {r} vs {}", c[y * w + x]);
            }
        }
    }

    /// An effect's mask outline is placed by the uncapped ratio, not the capped effect-size scale.
    #[test]
    fn effect_masks_use_the_uncapped_scale() {
        let mut e = filmcraft_project::find_effect("invert").unwrap().instance();
        e.masks.push(mask(MaskPath::rect(0.0, 0.0, 4.0, 8.0), 0.0));
        let cx = crate::effects::FxCtx {
            t: Tick(0),
            px_scale: 0.1,
            mask_scale: 2.0,
            seconds: 0.0,
            timecode: "",
            clip_name: "",
            project: None,
            env: None,
            frame_rate: 24.0,
            working: filmcraft_color::WorkingSpace::Rec709,
        };
        let mut img = Image::filled(8, 8, [1.0, 1.0, 1.0, 1.0]);
        apply_effect(&mut img, &e, &cx);
        // the 4-wide mask covers all 8 working pixels at 2 working px per clip px
        assert!(img.px.chunks(4).all(|p| p[0] < 0.5), "mask did not cover the whole image");
    }
}
