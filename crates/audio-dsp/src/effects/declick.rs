//! Automatic Click Remover: clicks are found as outliers of the linear-prediction residual and
//! replaced by autoregressive interpolation.
//!
//! Textbook method (Vaseghi & Rayner style): per 512-sample block an order-`p` LPC model is fitted
//! (autocorrelation + Levinson–Durbin over a Hann-windowed 1152-sample analysis span); samples
//! whose forward and backward prediction errors both exceed `k·σ` (σ from the median absolute
//! residual) mark a click, nearby marks are merged, and each region (with a sample of margin) is
//! filled by least-squares AR interpolation (Janssen, Veldhuis & Vries); the model is fitted again
//! to the repaired span and the clicks filled again. Regions longer than the maximum click length
//! are left alone (they are transients, not clicks). Latency is one block plus the look-ahead.
//!
//! Premiere Pro 2027's Automatic Click Remover replaces only a click's own samples and nearly
//! perfectly on tonal audio (its renders of clicks on a tone and a chord: -77 dBFS left on
//! average); the earlier forward/backward cross-fade over about 26 samples left -42 to -49.

use crate::{AudioEffect, ParamSpec, ParamValues, Unit, block_len, param_plumbing};

const BLOCK: usize = 512;
const CONTEXT: usize = 512;
const LOOKAHEAD: usize = 128;
const SPAN: usize = CONTEXT + BLOCK + LOOKAHEAD;
const MAX_ORDER: usize = 32;

#[derive(Clone, Debug)]
struct Chan {
    buf: Vec<f32>,
    out: Vec<f32>,
    pos: usize,
}

impl Chan {
    fn new() -> Chan {
        Chan { buf: vec![0.0; SPAN], out: vec![0.0; BLOCK], pos: 0 }
    }
    fn reset(&mut self) {
        self.buf.iter_mut().for_each(|v| *v = 0.0);
        self.out.iter_mut().for_each(|v| *v = 0.0);
        self.pos = 0;
    }
}

/// Shared analysis scratch.
#[derive(Clone, Debug)]
struct Scratch {
    win: Vec<f32>,
    xw: Vec<f64>,
    resid: Vec<f32>,
    sorted: Vec<f32>,
    marks: Vec<bool>,
}

/// LPC coefficients `a[1..=p]` (prediction x̂[n] = Σ a_k x[n−k]) by Levinson–Durbin.
/// Returns `false` for silent / degenerate input.
fn lpc(x: &[f64], p: usize, a: &mut [f64; MAX_ORDER + 1]) -> bool {
    let mut r = [0.0f64; MAX_ORDER + 1];
    for (k, rk) in r.iter_mut().enumerate().take(p + 1) {
        *rk = x[k..].iter().zip(x).map(|(u, v)| u * v).sum();
    }
    if !r[0].is_finite() || r[0] <= 1e-12 {
        return false;
    }
    r[0] *= 1.0 + 1e-6; // white-noise correction
    let mut e = r[0];
    let mut tmp = [0.0f64; MAX_ORDER + 1];
    *a = [0.0; MAX_ORDER + 1];
    for i in 1..=p {
        let mut acc = r[i];
        for j in 1..i {
            acc -= a[j] * r[i - j];
        }
        let k = acc / e;
        tmp[..i].copy_from_slice(&a[..i]);
        a[i] = k;
        for j in 1..i {
            a[j] = tmp[j] - k * tmp[i - j];
        }
        e *= 1.0 - k * k;
        if e <= 1e-15 {
            return false;
        }
    }
    true
}

/// Automatic click remover.
pub struct ClickRemover {
    pv: ParamValues,
    ch: Vec<Chan>,
    s: Scratch,
    /// Number of clicks repaired so far (for metering / tests).
    pub repaired: usize,
}

impl ClickRemover {
    pub const PARAMS: &'static [ParamSpec] =
        &[ParamSpec::new("threshold", "Threshold", 1.0, 100.0, 30.0, Unit::None), ParamSpec::new("complexity", "Complexity", 1.0, 100.0, 16.0, Unit::None)];

    pub fn new(_sample_rate: f32, channels: usize) -> Self {
        let win = (0..SPAN).map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * (i as f64 + 0.5) / SPAN as f64).cos()) as f32).collect();
        ClickRemover {
            pv: ParamValues::new(Self::PARAMS),
            ch: vec![Chan::new(); channels.max(1)],
            s: Scratch { win, xw: vec![0.0; SPAN], resid: vec![0.0; SPAN], sorted: vec![0.0; SPAN], marks: vec![false; SPAN] },
            repaired: 0,
        }
    }
    fn apply_params(&mut self, _snap: bool) {}

    /// Detection factor k (residual outliers above k·σ are clicks): Premiere Pro 2027's
    /// sensitivity, from its renders of clicks in white noise (Threshold 30 catches clicks from
    /// about 4.3 σ, Threshold 50 from about 5.2 σ, σ as measured here). Before, 4 + 0.2 x
    /// Threshold caught none of them (10 and 14 σ).
    fn k(&self) -> f32 {
        3.0 + 0.045 * self.pv.v("threshold")
    }
    fn order(&self) -> usize {
        (8.0 + 24.0 * (self.pv.v("complexity") - 1.0) / 99.0).round() as usize
    }
    fn max_len(&self) -> usize {
        (16.0 + 48.0 * (self.pv.v("complexity") - 1.0) / 99.0).round() as usize
    }

    /// Find the clicks of the block being finished and repair them. A sample is a click where
    /// both the forward and the backward prediction errors are outliers (a click inflates the
    /// forward error for the `p` samples after it and the backward one for the `p` before it, so
    /// only the click itself is both); each click (with a sample of margin) is filled by
    /// least-squares AR interpolation ([`lsar`]). The model is then fitted again to the repaired
    /// span and the clicks filled again from it (the first model saw the clicks).
    fn analyse(c: &mut Chan, s: &mut Scratch, p: usize, k: f32, max_len: usize) -> usize {
        let original = c.buf.clone();
        let mut a = [0.0f64; MAX_ORDER + 1];
        if !Self::model(&c.buf, s, p, &mut a) {
            return 0;
        }
        let regions = Self::detect(&c.buf, s, &a, p, k, max_len);
        if regions.is_empty() {
            return 0;
        }
        for &(start, end) in &regions {
            lsar(&mut c.buf, &a, p, start, end);
        }
        // the model of the repaired span, and the clicks filled again from the original samples
        if Self::model(&c.buf, s, p, &mut a) {
            c.buf.copy_from_slice(&original);
            for &(start, end) in &regions {
                lsar(&mut c.buf, &a, p, start, end);
            }
        }
        regions.len()
    }

    /// The order-`p` model of the (Hann-windowed) span into `a`; `false` for silence.
    fn model(buf: &[f32], s: &mut Scratch, p: usize, a: &mut [f64; MAX_ORDER + 1]) -> bool {
        for ((xw, &x), &w) in s.xw.iter_mut().zip(buf).zip(&s.win) {
            *xw = (x * w) as f64;
        }
        lpc(&s.xw, p, a)
    }

    /// The click regions (`start..end` in the span) of the block being finished.
    fn detect(buf: &[f32], s: &mut Scratch, a: &[f64; MAX_ORDER + 1], p: usize, k: f32, max_len: usize) -> Vec<(usize, usize)> {
        // forward residual (from the past) in `resid`, backward (from the future) in `sorted`
        let predict = |n: usize, forward: bool| -> f32 {
            let mut pred = 0.0f64;
            for j in 1..=p {
                let i = if forward { n - j } else { n + j };
                pred += a[j] * buf[i] as f64;
            }
            (buf[n] as f64 - pred) as f32
        };
        for n in 0..SPAN {
            s.resid[n] = if n >= p { predict(n, true) } else { 0.0 };
        }
        let mut magnitudes: Vec<f32> = s.resid[p..].iter().map(|v| v.abs()).collect();
        let mid = magnitudes.len() / 2;
        if magnitudes.is_empty() {
            return Vec::new();
        }
        magnitudes.select_nth_unstable_by(mid, |x, y| x.total_cmp(y));
        let sigma = magnitudes[mid] / 0.6745;
        if sigma.is_nan() || sigma <= 1e-9 {
            return Vec::new();
        }
        for n in 0..SPAN {
            s.sorted[n] = if n + p < SPAN { predict(n, false) } else { 0.0 };
        }
        let thr = k * sigma;
        for n in 0..SPAN {
            s.marks[n] = n >= p && n + p < SPAN && s.resid[n].abs() > thr && s.sorted[n].abs() > thr;
        }
        let mut regions = Vec::new();
        let mut n = CONTEXT;
        while n < CONTEXT + BLOCK {
            if !s.marks[n] {
                n += 1;
                continue;
            }
            // marks up to two samples apart are one click
            let first = n;
            let mut last = n;
            let mut m = n + 1;
            while m < SPAN && m <= last + 3 {
                if s.marks[m] {
                    last = m;
                }
                m += 1;
            }
            n = last + 1;
            let start = first.saturating_sub(1).max(p);
            let end = (last + 2).min(SPAN - p);
            if end > start && end - start <= max_len {
                regions.push((start, end));
            }
        }
        regions
    }
}

/// Least-squares AR interpolation (Janssen, Veldhuis & Vries, 1986): `buf[start..end]` replaced by
/// the samples that make the model's prediction error energy over `start..end + p` (every error
/// that involves one of them) the least. `false` (and `buf` left as it is) when the system is
/// singular or the region does not have `p` known samples on each side.
fn lsar(buf: &mut [f32], a: &[f64; MAX_ORDER + 1], p: usize, start: usize, end: usize) -> bool {
    let l = end.saturating_sub(start);
    if l == 0 || start < p || end + p > buf.len() || p > MAX_ORDER {
        return false;
    }
    // e[n] = sum_k b_k x[n - k], b_0 = 1, b_k = -a_k
    let mut b = [0.0f64; MAX_ORDER + 1];
    b[0] = 1.0;
    for kk in 1..=p {
        b[kk] = -a[kk];
    }
    let mut m = vec![0.0f64; l * l];
    let mut rhs = vec![0.0f64; l];
    let mut unknown: Vec<(usize, f64)> = Vec::with_capacity(p + 1);
    for n in start..end + p {
        unknown.clear();
        let mut known = 0.0f64;
        for (kk, &bk) in b.iter().enumerate().take(p + 1) {
            let i = n - kk;
            if (start..end).contains(&i) {
                unknown.push((i - start, bk));
            } else {
                known += bk * buf[i] as f64;
            }
        }
        for &(j1, c1) in &unknown {
            rhs[j1] -= c1 * known;
            for &(j2, c2) in &unknown {
                m[j1 * l + j2] += c1 * c2;
            }
        }
    }
    let Some(x) = solve(&mut m, &mut rhs, l) else { return false };
    if x.iter().any(|v| !v.is_finite()) {
        return false;
    }
    for (j, v) in x.into_iter().enumerate() {
        buf[start + j] = v as f32;
    }
    true
}

/// `m` (n x n, row-major) times x = `rhs` by Gaussian elimination with partial pivoting.
fn solve(m: &mut [f64], rhs: &mut [f64], n: usize) -> Option<Vec<f64>> {
    for col in 0..n {
        let pivot = (col..n).max_by(|&r1, &r2| m[r1 * n + col].abs().total_cmp(&m[r2 * n + col].abs()))?;
        let pv = m[pivot * n + col].abs();
        if pv.is_nan() || pv <= 1e-18 {
            return None;
        }
        if pivot != col {
            for j in 0..n {
                m.swap(pivot * n + j, col * n + j);
            }
            rhs.swap(pivot, col);
        }
        for r in col + 1..n {
            let f = m[r * n + col] / m[col * n + col];
            if f != 0.0 {
                for j in col..n {
                    m[r * n + j] -= f * m[col * n + j];
                }
                rhs[r] -= f * rhs[col];
            }
        }
    }
    let mut x = vec![0.0f64; n];
    for r in (0..n).rev() {
        let mut acc = rhs[r];
        for j in r + 1..n {
            acc -= m[r * n + j] * x[j];
        }
        x[r] = acc / m[r * n + r];
    }
    Some(x)
}

impl AudioEffect for ClickRemover {
    param_plumbing!("click_remover");
    fn latency(&self) -> usize {
        BLOCK + LOOKAHEAD
    }
    fn reset(&mut self) {
        self.ch.iter_mut().for_each(Chan::reset);
        self.repaired = 0;
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let n = block_len(channels);
        let nch = channels.len().min(self.ch.len());
        let (p, k, max_len) = (self.order(), self.k(), self.max_len().min(80));
        for (ci, chan) in channels.iter_mut().enumerate().take(nch) {
            let c = &mut self.ch[ci];
            for v in chan[..n].iter_mut() {
                let x = *v;
                *v = c.out[c.pos];
                c.buf[SPAN - BLOCK + c.pos] = x;
                c.pos += 1;
                if c.pos == BLOCK {
                    c.pos = 0;
                    self.repaired += Self::analyse(c, &mut self.s, p, k, max_len);
                    // Emit the finished block, then slide the span.
                    c.out.copy_from_slice(&c.buf[CONTEXT..CONTEXT + BLOCK]);
                    c.buf.copy_within(BLOCK.., 0);
                }
            }
        }
    }
}
