//! Pure-Rust port of the MIT-licensed Proj7k 7K difficulty engine (`ka1z07/proj7k`, spec v0.2.3).
//! Constants and math mirror `proj7k/engine.js` & `proj7kEstimator.js`.

use std::collections::HashMap;

const EPS_RC: f64 = 0.04;
const EPS_LN: f64 = 0.05;
const EPS_TOTAL_LN_SLOPE: f64 = 0.01;
const BETA: f64 = 6.0;
const N0: f64 = 150.0;
const THETA_MIN: f64 = 0.01;
const THETA_MAX: f64 = 1000.0;
const THETA_TOL: f64 = 1e-9;
const L_MIN: f64 = 0.1;
const ROW_TOL: f64 = 0.001;
const LN_CONTEXT_HOLDS: f64 = 2.0;
const DELTA_H: f64 = 0.05;
const K_SAME: f64 = 1.75;
const V_LIM: f64 = 30.0;
const V_POW: f64 = 4.0;
const V_GAIN: f64 = 1.5;
const JACK_HZ: f64 = 13.0;
const JACK_POW: f64 = 8.0;
const JACK_GAIN: f64 = 1.0;
const J_CLIP: f64 = 16.0;
const DELTA_FLOOR: f64 = 0.02;
const DELTA_0: f64 = 0.04;
const DELTA_0_REL: f64 = 0.5;
const DELTA_0_WINDOW: f64 = 2.0;
const K_RING_MID: f64 = 1.0;
const K_MID_IDX: f64 = 0.7;
const K_RING_IDX: f64 = 0.5;
const K_THUMB_IDX: f64 = 0.5;
const K_THUMB_OTHER: f64 = 0.3;
const K_SCALE: f64 = 1.0;
const K_CROSS: f64 = 0.2;
const CHI_0: f64 = 0.15;
const W_REL: f64 = 0.7;
const T_C: f64 = 4.0;
const U_MAX: f64 = 4.0;
const ALPHA_R: f64 = 1.0;
const RHYTHM_B: f64 = 0.15;
const RHYTHM_HORIZON: f64 = 12.0;
const TAU_H: f64 = 4.0;
const GAMMA: f64 = 2.0;
const BURST_KAPPA: f64 = 0.6;
const BURST_WINDOW: f64 = 8.0;
const BURST_TAU: f64 = 1.0;
const BURST_N0: f64 = 60.0;

const SPEED_TAU: f64 = 1.5;
const STAMINA_SUSTAIN: f64 = 20.0;
const STAMINA_REST: f64 = 0.6;
const UMBRELLA_LEVEL: f64 = 1.05;
const STAMINA_CHORD_FLOOR: f64 = 0.4;
const STAMINA_CHORD_SPAN: f64 = 1.5;
const TECH_FLOOR: f64 = 0.25;
const TECH_HAND_IRR: f64 = 0.7;
const TECH_RATIO_TOL: f64 = 0.12;
const TECH_MAX_GAP: f64 = 1.0;
const TECH_DIV_LO: f64 = 1.0;
const TECH_DIV_SPAN: f64 = 2.0;
const TECH_DIV_W: f64 = 1.0;
const INVERSE_H_REF: f64 = 2.0;
const INVERSE_POW: f64 = 2.0;
const RELEASE_FLOOR: f64 = 0.2;
const RELEASE_ELL: f64 = 0.3;
const U_LO: f64 = 0.5;
const U_HI: f64 = 2.5;

const STAR_A: f64 = 0.35061692407081574;
const STAR_B: f64 = 0.7563906685450623;

pub const SKILLS: [&str; 8] = [
    "rc_jack",
    "rc_tech",
    "rc_speed",
    "rc_stamina",
    "ln_general",
    "ln_tech",
    "ln_inverse",
    "ln_release",
];
const RC_COUNT: usize = 4;

const SKILL_SCALE: [(f64, f64); 8] = [
    (0.4966972323519079, 0.8033975307437226),
    (0.7582764177294805, 0.5949991636969195),
    (0.39654452985789646, 0.7933308739078072),
    (0.7164813615327359, 0.6921153938852171),
    (0.30861008527796946, 0.8089341834249038),
    (0.7537352649078002, 0.6855909798750277),
    (0.5936706615058907, 0.6461171119947136),
    (1.5026260041888677, 0.5664022723462133),
];

const SKILL_EXPECT: [(f64, f64); 8] = [
    (-0.13263861254207368, 1.010469691127703),
    (0.31230412834018784, 0.7619881572052272),
    (-0.23491667482045256, 1.0534694661923347),
    (-0.17196096898845814, 1.0250211109356844),
    (-0.1632286412979236, 1.0647392277607566),
    (0.031199583234101574, 0.9715814009191315),
    (-0.23790125524209876, 0.9983487819102551),
    (0.28313587947298663, 0.729949832564748),
];

/// Upstream `src/proj7k/dan_table.json` Jinjin Dan anchor stars (0 = Reg 0th .. 14 = Stellium).
pub const PROJ7K_DAN_STARS: [f64; 15] = [
    3.46, 3.72, 4.4, 4.76, 5.25, 5.64, 5.99, 6.28, 6.87, 7.35, 7.76, 8.63, 9.64, 10.88, 12.28,
];

const CARRIED_RATIOS: [f64; 9] = [
    1.0,
    2.0,
    0.5,
    3.0,
    1.0 / 3.0,
    4.0,
    0.25,
    1.5,
    2.0 / 3.0,
];
const GAP_CLASSES: [f64; 10] = [
    1.0,
    2.0,
    0.5,
    1.5,
    1.0 / 3.0,
    2.0 / 3.0,
    0.75,
    4.0 / 3.0,
    4.0,
    0.25,
];
const GAP_CLASS_SHARE: f64 = 0.1;
const DIVERSITY_WINDOW_S: f64 = 1.0;

#[derive(Debug, Clone)]
pub struct Proj7kResult {
    #[allow(dead_code)]
    pub total_d: f64,
    #[allow(dead_code)]
    pub total_stars: f64,
    pub dan_level: f64,
    #[allow(dead_code)]
    pub dominant_skill: &'static str,
}

#[inline]
fn stars_of(d: f64) -> f64 {
    if d > 0.0 {
        STAR_A * d.powf(STAR_B)
    } else {
        0.0
    }
}

#[inline]
fn skill_stars_of(idx: usize, d: f64) -> f64 {
    let (a, b) = SKILL_SCALE[idx];
    if d > 0.0 {
        a * d.powf(b)
    } else {
        0.0
    }
}

#[inline]
fn skill_level(idx: usize, stars: f64, total_stars: f64) -> f64 {
    let (la, b) = SKILL_EXPECT[idx];
    let e = if total_stars > 0.0 {
        (la + b * total_stars.ln()).exp()
    } else {
        0.0
    };
    if e > 0.0 {
        stars / e
    } else {
        0.0
    }
}

pub fn star_to_dan_level(star: f64) -> f64 {
    if !star.is_finite() || star <= 0.0 {
        return f64::NEG_INFINITY;
    }
    let x = star.ln();
    let xs: [f64; 15] = PROJ7K_DAN_STARS.map(f64::ln);
    let last = xs.len() - 1;
    let mut i = 0usize;
    if x >= xs[last] {
        i = last - 1;
    } else if x > xs[0] {
        while xs[i + 1] <= x {
            i += 1;
        }
    }
    i as f64 + (x - xs[i]) / (xs[i + 1] - xs[i])
}

#[inline]
fn hand_of(thumb: usize) -> [usize; 7] {
    [0, 0, 0, thumb, 1, 1, 1]
}

fn pair_coupling(f: usize, g: usize) -> f64 {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Finger {
        Idx,
        Mid,
        Ring,
        Thumb,
    }
    const F: [Finger; 7] = [
        Finger::Ring,
        Finger::Mid,
        Finger::Idx,
        Finger::Thumb,
        Finger::Idx,
        Finger::Mid,
        Finger::Ring,
    ];
    let (a, b) = if F[f] <= F[g] {
        (F[f], F[g])
    } else {
        (F[g], F[f])
    };
    match (a, b) {
        (Finger::Mid, Finger::Ring) => K_RING_MID,
        (Finger::Idx, Finger::Mid) => K_MID_IDX,
        (Finger::Idx, Finger::Ring) => K_RING_IDX,
        (Finger::Idx, Finger::Thumb) => K_THUMB_IDX,
        (Finger::Mid, Finger::Thumb) | (Finger::Ring, Finger::Thumb) => K_THUMB_OTHER,
        _ => 0.0,
    }
}

fn kappa_matrix(thumb: usize) -> [[f64; 7]; 7] {
    let hand = hand_of(thumb);
    let mut k = [[0.0; 7]; 7];
    for f in 0..7 {
        for g in 0..7 {
            if f != g && hand[f] == hand[g] {
                k[f][g] = K_SCALE * pair_coupling(f, g);
            }
        }
    }
    k
}

fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut a = values.to_vec();
    a.sort_by(f64::total_cmp);
    let n = a.len();
    let m = n >> 1;
    if n % 2 == 1 {
        a[m]
    } else {
        0.5 * (a[m - 1] + a[m])
    }
}

#[inline]
fn lower_bound(arr: &[f64], x: f64) -> usize {
    arr.partition_point(|&v| v < x)
}

#[inline]
fn upper_bound(arr: &[f64], x: f64) -> usize {
    arr.partition_point(|&v| v <= x)
}

#[inline]
fn smoothstep(z: f64) -> f64 {
    let c = z.clamp(0.0, 1.0);
    c * c * (3.0 - 2.0 * c)
}

struct Ev {
    n: usize,
    n_rows: usize,
    t_rows: Vec<f64>,
    row: Vec<usize>,
    col: Vec<usize>,
    rel: Vec<bool>,
    obj: Vec<usize>,
    tail_row: Vec<isize>,
    is_ln: Vec<bool>,
    held: Vec<[u8; 7]>,
    h: Vec<f64>,
    j: Vec<f64>,
    last: Vec<[f64; 7]>,
    delta0: Vec<f64>,
    u_surprise: Vec<f64>,
}

fn local_delta0(t_rows: &[f64]) -> Vec<f64> {
    let n = t_rows.len();
    let mut iv = vec![0.0; n];
    for r in 0..n {
        iv[r] = if r == 0 {
            1.0
        } else {
            t_rows[r] - t_rows[r - 1]
        };
    }
    let mut out = vec![0.0; n];
    for r in 0..n {
        if r == 0 {
            out[r] = DELTA_0;
        } else {
            let lo = lower_bound(t_rows, t_rows[r] - DELTA_0_WINDOW).max(1);
            out[r] = DELTA_0_REL * median(&iv[lo..=r]);
        }
    }
    out
}

fn rhythm_surprise(t_rows: &[f64]) -> Vec<f64> {
    let n = t_rows.len();
    let mut u = vec![0.0; n];
    if n < 2 {
        return u;
    }
    let mut ell = vec![0.0; n];
    for r in 1..n {
        ell[r] = (t_rows[r] - t_rows[r - 1]).log2();
    }
    let floor = ALPHA_R * 2.0f64.powf(-U_MAX);
    let two_b2 = 2.0 * RHYTHM_B * RHYTHM_B;
    let mut lo = 1usize;
    for r in 1..n {
        while lo < r && t_rows[r] - t_rows[lo] > RHYTHM_HORIZON * T_C {
            lo += 1;
        }
        let rho = if lo < r {
            let mut num = 0.0;
            let mut ws = 0.0;
            for q in lo..r {
                let w = (-(t_rows[r] - t_rows[q]) / T_C).exp();
                let dl = ell[r] - ell[q];
                num += w * (-(dl * dl) / two_b2).exp();
                ws += w;
            }
            (num + floor) / (ws + ALPHA_R)
        } else {
            floor / ALPHA_R
        };
        u[r] = U_MAX.min(-rho.log2());
    }
    u
}

fn preprocess(notes: &[(usize, f64, Option<f64>)]) -> Ev {
    let mut objs: Vec<(usize, f64, Option<f64>)> = notes
        .iter()
        .map(|&(c, t, e)| (c, t, e.filter(|&tail| tail - t >= L_MIN)))
        .collect();
    objs.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));

    let mut raw: Vec<(f64, usize, u8, usize)> = Vec::with_capacity(objs.len() * 2);
    for (k, &(c, t, e)) in objs.iter().enumerate() {
        raw.push((t, c, 0, k));
        if let Some(tail) = e {
            raw.push((tail, c, 1, k));
        }
    }
    raw.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then(a.2.cmp(&b.2))
            .then(a.1.cmp(&b.1))
    });

    let n = raw.len();
    let mut t_rows: Vec<f64> = Vec::new();
    let mut row = vec![0usize; n];
    for (i, &(t, _, _, _)) in raw.iter().enumerate() {
        if t_rows.is_empty() || t - *t_rows.last().unwrap() > ROW_TOL + 1e-12 {
            t_rows.push(t);
        }
        row[i] = t_rows.len() - 1;
    }
    let n_rows = t_rows.len();

    let mut col = vec![0usize; n];
    let mut rel = vec![false; n];
    let mut obj = vec![0usize; n];
    let mut is_ln = vec![false; n];
    for i in 0..n {
        col[i] = raw[i].1;
        rel[i] = raw[i].2 != 0;
        obj[i] = raw[i].3;
        is_ln[i] = objs[obj[i]].2.is_some();
    }

    let mut head_row = vec![-1isize; objs.len()];
    let mut tail_row = vec![-1isize; objs.len()];
    for i in 0..n {
        if rel[i] {
            tail_row[obj[i]] = row[i] as isize;
        } else {
            head_row[obj[i]] = row[i] as isize;
        }
    }

    let mut diff = vec![[0i32; 7]; n_rows + 1];
    for (k, &(c, _, e)) in objs.iter().enumerate() {
        if e.is_some() && tail_row[k] - head_row[k] > 1 {
            diff[(head_row[k] + 1) as usize][c] += 1;
            diff[tail_row[k] as usize][c] -= 1;
        }
    }
    let mut held = Vec::with_capacity(n_rows);
    let mut acc = [0i32; 7];
    for r in 0..n_rows {
        let mut hr = [0u8; 7];
        for c in 0..7 {
            acc[c] += diff[r][c];
            hr[c] = u8::from(acc[c] > 0);
        }
        held.push(hr);
    }

    let mut h = vec![0.0; n];
    for i in 0..n {
        let hr = held[row[i]];
        let s: i32 = hr.iter().map(|&x| i32::from(x)).sum();
        h[i] = f64::from(s - i32::from(hr[col[i]]));
    }

    let mut j = vec![0.0; n];
    let mut last_obj: [Option<usize>; 7] = [None; 7];
    for i in 0..n {
        let k = obj[i];
        if rel[i] {
            let dt = (t_rows[tail_row[k] as usize] - t_rows[head_row[k] as usize]).max(1e-9);
            j[i] = 1.0 / dt;
            continue;
        }
        let c = col[i];
        if let Some(prev) = last_obj[c] {
            let e_prime = if objs[prev].2.is_some() {
                t_rows[tail_row[prev] as usize]
            } else {
                t_rows[head_row[prev] as usize] + DELTA_H
            };
            j[i] = 1.0 / DELTA_FLOOR.max(t_rows[row[i]] - e_prime + DELTA_H);
        }
        last_obj[c] = Some(k);
    }

    let mut has = vec![[false; 7]; n_rows];
    for i in 0..n {
        has[row[i]][col[i]] = true;
    }
    let mut last = Vec::with_capacity(n_rows);
    let mut cur = [f64::NEG_INFINITY; 7];
    for r in 0..n_rows {
        for c in 0..7 {
            if has[r][c] {
                cur[c] = t_rows[r];
            }
        }
        last.push(cur);
    }

    let delta0 = local_delta0(&t_rows);
    let u_surprise = rhythm_surprise(&t_rows);
    Ev {
        n,
        n_rows,
        t_rows,
        row,
        col,
        rel,
        obj,
        tail_row,
        is_ln,
        held,
        h,
        j,
        last,
        delta0,
        u_surprise,
    }
}

#[inline]
fn psi(dt: f64, d0: f64) -> f64 {
    if dt.is_finite() {
        dt / (dt * dt + d0 * d0)
    } else {
        0.0
    }
}

#[inline]
fn rise(x: f64, lim: f64, power: f64, gain: f64) -> f64 {
    let z = (x / lim).powf(power);
    1.0 + gain * if z.is_finite() { z / (1.0 + z) } else { 1.0 }
}

fn accumulate(ev: &Ev, hand: &[usize; 7], v: &[f64], tau: f64) -> Vec<f64> {
    let mut eh = [0.0f64; 2];
    let mut th = [f64::NAN; 2];
    let mut out = vec![0.0; ev.n];
    let mut i0 = 0usize;
    while i0 < ev.n {
        let r = ev.row[i0];
        let mut i1 = i0;
        while i1 < ev.n && ev.row[i1] == r {
            i1 += 1;
        }
        let tr = ev.t_rows[r];
        let mut hand_in = [0.0f64; 2];
        let mut hit = [false; 2];
        for i in i0..i1 {
            let hh = hand[ev.col[i]];
            hand_in[hh] += v[i].powf(GAMMA);
            hit[hh] = true;
        }
        for hh in 0..2 {
            if hit[hh] {
                let phi = if th[hh].is_nan() {
                    0.0
                } else {
                    (-(tr - th[hh]) / tau).exp()
                };
                eh[hh] = eh[hh] * phi + (1.0 - phi) * hand_in[hh];
                th[hh] = tr;
            }
        }
        for i in i0..i1 {
            out[i] = eh[hand[ev.col[i]]];
        }
        i0 = i1;
    }
    out
}

struct Dem {
    hand: [usize; 7],
    v: Vec<f64>,
    d: Vec<f64>,
    d_burst: Vec<f64>,
    v_same: Vec<f64>,
    v_rate: Vec<f64>,
}

fn hand_demand(ev: &Ev, thumb: usize) -> Dem {
    let hand = hand_of(thumb);
    let km = kappa_matrix(thumb);
    let mut last_prev = Vec::with_capacity(ev.n_rows);
    last_prev.push([f64::NEG_INFINITY; 7]);
    for r in 1..ev.n_rows {
        last_prev.push(ev.last[r - 1]);
    }

    let mut psi_mat = Vec::with_capacity(ev.n_rows);
    let mut last_hand = Vec::with_capacity(ev.n_rows);
    for r in 0..ev.n_rows {
        let mut ps = [0.0; 7];
        let mut lh = [f64::NEG_INFINITY; 2];
        for c in 0..7 {
            ps[c] = psi(ev.t_rows[r] - last_prev[r][c], ev.delta0[r]);
            if last_prev[r][c] > lh[hand[c]] {
                lh[hand[c]] = last_prev[r][c];
            }
        }
        psi_mat.push(ps);
        last_hand.push(lh);
    }

    let mut v = vec![0.0; ev.n];
    let mut v_same = vec![0.0; ev.n];
    let mut v_rate = vec![0.0; ev.n];
    for i in 0..ev.n {
        let ri = ev.row[i];
        let kc = &km[ev.col[i]];
        let mut x = 0.0;
        let mut hc = 0.0;
        for c in 0..7 {
            x += kc[c] * psi_mat[ri][c];
            hc += kc[c] * f64::from(ev.held[ri][c]);
        }
        let o = K_CROSS * psi(ev.t_rows[ri] - last_hand[ri][1 - hand[ev.col[i]]], ev.delta0[ri]);
        let cc = 1.0 + CHI_0 * hc;
        let is_rel = ev.rel[i];
        let omega = if is_rel { W_REL } else { 1.0 };
        let kj = if is_rel { 1.0 } else { K_SAME };
        let jj = if is_rel { ev.j[i] } else { ev.j[i].min(J_CLIP) };
        let v0 = omega * (kj * jj + x + o) * cc;
        let rs = rise(v0, V_LIM, V_POW, V_GAIN);
        let mini = if is_rel {
            0.0
        } else {
            K_SAME * jj * (rise(jj, JACK_HZ, JACK_POW, JACK_GAIN) - 1.0) * cc
        };
        v[i] = v0 * rs + mini;
        v_same[i] = omega * kj * jj * cc * rs + mini;
        v_rate[i] = omega * (x + o) * cc * rs;
    }

    let d: Vec<f64> = accumulate(ev, &hand, &v, TAU_H)
        .into_iter()
        .map(|e| e.powf(1.0 / GAMMA))
        .collect();
    let d_burst: Vec<f64> = accumulate(ev, &hand, &v, BURST_TAU)
        .into_iter()
        .map(|e| e.powf(1.0 / GAMMA))
        .collect();

    Dem {
        hand,
        v,
        d,
        d_burst,
        v_same,
        v_rate,
    }
}

#[inline]
fn loss_at(lnd: f64, ln_theta: f64) -> f64 {
    1.0 / (1.0 + (-BETA * (lnd - ln_theta)).exp())
}

fn solve(lnd: &[f64], eps: f64, n0: f64, from: usize, to: usize) -> f64 {
    let w = (to - from) as f64;
    let w_pos = lnd[from..to].iter().filter(|&&x| x > f64::NEG_INFINITY).count() as f64;
    let target = eps * (w + n0);
    if w_pos <= target {
        return 0.0;
    }
    let mut lo = THETA_MIN.ln();
    let mut hi = THETA_MAX.ln();
    let g = |lt: f64| -> f64 {
        let mut s = 0.0;
        for &x in &lnd[from..to] {
            s += loss_at(x, lt);
        }
        s - target
    };
    if g(lo) <= 0.0 {
        return THETA_MIN;
    }
    if g(hi) >= 0.0 {
        return THETA_MAX;
    }
    while hi - lo > THETA_TOL {
        let mid = 0.5 * (lo + hi);
        if g(mid) > 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (0.5 * (lo + hi)).exp()
}

fn burst(ev: &Ev, dem: &Dem, d_val: f64, eps: f64) -> f64 {
    if BURST_KAPPA <= 0.0 || d_val <= 0.0 || ev.n == 0 || ev.n_rows == 0 {
        return 0.0;
    }
    let lnd: Vec<f64> = dem.d_burst.iter().map(|&x| x.ln()).collect();
    let t_ev: Vec<f64> = (0..ev.n).map(|i| ev.t_rows[ev.row[i]]).collect();
    let t0_base = ev.t_rows[0];
    let step = BURST_WINDOW / 4.0;
    let count = (((ev.t_rows[ev.n_rows - 1] + 1e-9 - t0_base) / step).ceil() as isize).max(0) as usize;
    let mut best = 0.0f64;
    for s in 0..count {
        let t0 = t0_base + (s as f64) * step;
        let from = lower_bound(&t_ev, t0);
        let to = lower_bound(&t_ev, t0 + BURST_WINDOW);
        if to > from {
            best = best.max(solve(&lnd, eps, BURST_N0, from, to));
        }
    }
    BURST_KAPPA * best
}

fn ln_context(ev: &Ev) -> Vec<f64> {
    (0..ev.n)
        .map(|i| {
            let base: f64 = if ev.is_ln[i] { 1.0 } else { 0.0 };
            base.max((ev.h[i] / LN_CONTEXT_HOLDS).min(1.0))
        })
        .collect()
}

fn press_rows(ev: &Ev, hand: Option<(&[usize; 7], usize)>) -> Vec<usize> {
    let mut rows = Vec::new();
    for i in 0..ev.n {
        if ev.rel[i] {
            continue;
        }
        if let Some((h_map, target_h)) = hand {
            if h_map[ev.col[i]] != target_h {
                continue;
            }
        }
        if rows.last().copied() != Some(ev.row[i]) {
            rows.push(ev.row[i]);
        }
    }
    rows
}

fn near_class(ratio: f64, classes: &[f64], tol: f64) -> isize {
    for (c, &cl) in classes.iter().enumerate() {
        if (ratio - cl).abs() <= tol * cl {
            return c as isize;
        }
    }
    -1
}

fn snap_diversity(ev: &Ev) -> Vec<f64> {
    let mut out = vec![0.0; ev.n];
    let rows = press_rows(ev, None);
    if rows.len() < 3 {
        return out;
    }
    let t: Vec<f64> = rows.iter().map(|&r| ev.t_rows[r]).collect();
    let mut gaps = Vec::with_capacity(t.len().saturating_sub(1));
    for k in 1..t.len() {
        gaps.push(t[k] - t[k - 1]);
    }
    let mut div = vec![0.0; ev.n_rows];
    for (k, &r_idx) in rows.iter().enumerate() {
        let lo = lower_bound(&t, t[k] - DIVERSITY_WINDOW_S);
        let hi = upper_bound(&t, t[k] + DIVERSITY_WINDOW_S);
        let end = hi.saturating_sub(1).min(gaps.len());
        if lo >= end {
            continue;
        }
        let g: Vec<f64> = gaps[lo..end].iter().copied().filter(|&x| x > 0.0).collect();
        if g.len() < 4 {
            continue;
        }
        let med = median(&g);
        let mut counts: HashMap<isize, usize> = HashMap::new();
        for &x in &g {
            let cls = near_class(x / med, &GAP_CLASSES, TECH_RATIO_TOL);
            *counts.entry(cls).or_insert(0) += 1;
        }
        let d = counts
            .values()
            .filter(|&&c| (c as f64) / (g.len() as f64) >= GAP_CLASS_SHARE)
            .count();
        div[r_idx] = d as f64;
    }
    for i in 0..ev.n {
        out[i] = div[ev.row[i]];
    }
    out
}

fn hand_irregular(ev: &Ev, hand: &[usize; 7]) -> Vec<f64> {
    let mut out = vec![0.0; ev.n];
    for hh in 0..2 {
        let rows = press_rows(ev, Some((hand, hh)));
        if rows.len() < 3 {
            continue;
        }
        let mut bad_of_row = vec![false; ev.n_rows];
        for k in 2..rows.len() {
            let g0 = ev.t_rows[rows[k - 1]] - ev.t_rows[rows[k - 2]];
            let g1 = ev.t_rows[rows[k]] - ev.t_rows[rows[k - 1]];
            if g0 > 0.0 && g1 > 0.0 && g1 <= TECH_MAX_GAP
                && near_class(g1 / g0, &CARRIED_RATIOS, TECH_RATIO_TOL) < 0
            {
                bad_of_row[rows[k]] = true;
            }
        }
        for i in 0..ev.n {
            if !ev.rel[i] && hand[ev.col[i]] == hh && bad_of_row[ev.row[i]] {
                out[i] = 1.0;
            }
        }
    }
    out
}

fn run_since_rest(ev: &Ev, hand: &[usize; 7]) -> Vec<f64> {
    let mut out = vec![0.0; ev.n];
    let mut start = [f64::NAN; 2];
    let mut last = [f64::NAN; 2];
    for i in 0..ev.n {
        let hh = hand[ev.col[i]];
        let t = ev.t_rows[ev.row[i]];
        if last[hh].is_nan() || t - last[hh] > STAMINA_REST {
            start[hh] = t;
        }
        last[hh] = t;
        out[i] = t - start[hh];
    }
    out
}

fn skill_demands(ev: &Ev, dem: &Dem) -> [f64; 8] {
    let lam = ln_context(ev);
    let q_hand = hand_irregular(ev, &dem.hand);
    let div = snap_diversity(ev);
    let run = run_since_rest(ev, &dem.hand);
    let mut press_count = vec![0.0; ev.n_rows];
    for i in 0..ev.n {
        if !ev.rel[i] {
            press_count[ev.row[i]] += 1.0;
        }
    }
    let mut head_row = vec![-1isize; ev.tail_row.len()];
    for i in 0..ev.n {
        if !ev.rel[i] {
            head_row[ev.obj[i]] = ev.row[i] as isize;
        }
    }

    let mut costs: [Vec<f64>; 8] = std::array::from_fn(|_| vec![0.0; ev.n]);
    for i in 0..ev.n {
        let rc = 1.0 - lam[i];
        let v = dem.v[i];
        let q_u = smoothstep((ev.u_surprise[ev.row[i]] - U_LO) / (U_HI - U_LO));
        let q_h = TECH_HAND_IRR * q_hand[i];
        let q_div = ((div[i] - TECH_DIV_LO) / TECH_DIV_SPAN).clamp(0.0, 1.0);
        let irregular = TECH_FLOOR + (1.0 - TECH_FLOOR) * q_u.max(q_h).max(TECH_DIV_W * q_div);
        let irregular_ln = TECH_FLOOR + (1.0 - TECH_FLOOR) * q_u.max(q_h);
        let sustain = (run[i] / STAMINA_SUSTAIN).min(1.0);
        let chord = STAMINA_CHORD_FLOOR
            + (1.0 - STAMINA_CHORD_FLOOR) * ((press_count[ev.row[i]] - 1.0) / STAMINA_CHORD_SPAN).min(1.0);
        let q_inv = if ev.rel[i] {
            0.0
        } else {
            (ev.h[i] / INVERSE_H_REF).min(1.0).powf(INVERSE_POW)
        };
        let tr = ev.tail_row[ev.obj[i]];
        let isolated = ev.is_ln[i] && tr >= 0 && press_count[tr as usize] == 0.0;
        let q_rel = if isolated {
            let hr = head_row[ev.obj[i]].max(0) as usize;
            let ell = ev.t_rows[tr as usize] - ev.t_rows[hr];
            let precise = if ev.rel[i] {
                (RELEASE_ELL / ell.max(1e-3)).min(1.0)
            } else {
                0.0
            };
            RELEASE_FLOOR + (1.0 - RELEASE_FLOOR) * precise
        } else {
            0.0
        };

        costs[0][i] = dem.v_same[i] * rc;
        costs[1][i] = v * irregular * rc;
        costs[2][i] = dem.v_rate[i] * rc;
        costs[3][i] = dem.v_rate[i] * sustain * chord * rc;
        costs[4][i] = v * lam[i];
        costs[5][i] = v * irregular_ln * lam[i];
        costs[6][i] = v * q_inv * lam[i];
        costs[7][i] = v * q_rel * lam[i];
    }

    let mut out = [0.0; 8];
    for idx in 0..8 {
        let tau = if idx == 2 { SPEED_TAU } else { TAU_H };
        let lnd: Vec<f64> = accumulate(ev, &dem.hand, &costs[idx], tau)
            .into_iter()
            .map(|e| e.powf(1.0 / GAMMA).ln())
            .collect();
        let eps = if idx < RC_COUNT { EPS_RC } else { EPS_LN };
        out[idx] = solve(&lnd, eps, N0, 0, lnd.len());
    }
    out
}

pub fn analyze_7k(notes: &[(usize, f64, Option<f64>)]) -> Option<Proj7kResult> {
    if notes.is_empty() {
        return None;
    }
    let ev = preprocess(notes);
    if ev.n == 0 {
        return None;
    }
    let lam = ln_context(&ev);
    let lam_mean = lam.iter().sum::<f64>() / ev.n as f64;
    let eps_total = EPS_RC + EPS_TOTAL_LN_SLOPE * lam_mean;

    let mut best: Option<(f64, Dem)> = None;
    for thumb in [0usize, 1usize] {
        let dem = hand_demand(&ev, thumb);
        let lnd: Vec<f64> = dem.d.iter().map(|&x| x.ln()).collect();
        let d = solve(&lnd, eps_total, N0, 0, lnd.len());
        if best.as_ref().is_none_or(|b| d < b.0) {
            best = Some((d, dem));
        }
    }
    let (best_d, dem) = best?;
    let total_d = best_d.max(burst(&ev, &dem, best_d, eps_total));
    let total_stars = stars_of(total_d);
    if !total_stars.is_finite() || total_stars <= 0.0 {
        return None;
    }

    let demands = skill_demands(&ev, &dem);
    let ln_chart = lam_mean >= 0.5;
    let mut key = [0.0f64; 8];
    for idx in 0..8 {
        let s_stars = skill_stars_of(idx, demands[idx]);
        let level = skill_level(idx, s_stars, total_stars);
        let kk = if idx == 4 { UMBRELLA_LEVEL } else { level };
        key[idx] = if (idx < RC_COUNT) != ln_chart {
            kk
        } else {
            kk - 1e3
        };
    }
    let mut order = [0usize, 1, 2, 3, 4, 5, 6, 7];
    order.sort_by(|&x, &y| key[y].total_cmp(&key[x]).then(x.cmp(&y)));

    let dan_level = star_to_dan_level(total_stars);
    Some(Proj7kResult {
        total_d,
        total_stars,
        dan_level,
        dominant_skill: SKILLS[order[0]],
    })
}

/// Parse raw `.osu` text for a 7K chart at `rate` and evaluate it with Proj7k.
pub fn analyze_7k_osu(osu_text: &str, rate: f64) -> Option<Proj7kResult> {
    if !rate.is_finite() || rate <= 0.1 || rate > 3.0 {
        return None;
    }
    let mut section = "";
    let mut keys: f64 = 7.0;
    let mut notes = Vec::new();
    for raw in osu_text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = &line[1..line.len() - 1];
            continue;
        }
        if section == "Difficulty" {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim() == "CircleSize" {
                    keys = v.trim().parse().unwrap_or(7.0);
                }
            }
        } else if section == "HitObjects" {
            if keys.round() as u8 != 7 {
                return None;
            }
            let parts: Vec<&str> = line.split(',').collect();
            if parts.len() >= 5 {
                let x: f64 = parts[0].trim().parse().ok()?;
                let t_ms: f64 = parts[2].trim().parse().ok()?;
                let obj_type: i32 = parts[3].trim().parse().unwrap_or(1);
                let col = ((x * 7.0) / 512.0).floor().clamp(0.0, 6.0) as usize;
                let head_s = t_ms / rate / 1000.0;
                let tail_s = if (obj_type & 128) != 0 && parts.len() >= 6 {
                    parts[5]
                        .split(':')
                        .next()
                        .and_then(|s| s.trim().parse::<f64>().ok())
                        .map(|e| e / rate / 1000.0)
                } else {
                    None
                };
                notes.push((col, head_s, tail_s));
            }
        }
    }
    if keys.round() as u8 != 7 || notes.len() < 8 {
        return None;
    }
    analyze_7k(&notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_7k_chart() -> String {
        let mut s = String::from(
            "osu file format v14\n[General]\nMode: 3\n[Difficulty]\nCircleSize:7\nOverallDifficulty:8\n[TimingPoints]\n0,300,4,1,0,100,1,0\n[HitObjects]\n",
        );
        let rows: &[&[usize]] = &[&[0, 2, 4], &[1, 3, 5], &[2, 4, 6], &[0, 3, 6], &[1, 4, 5]];
        for i in 0..320 {
            let t = 1000 + i * 75;
            for &col in rows[i % rows.len()] {
                let x = ((col as f64 + 0.5) * 512.0 / 7.0).round() as i32;
                if i % 8 == 0 && col == 3 {
                    let end_t = t + 180;
                    s.push_str(&format!("{x},192,{t},128,0,{end_t}:0:0:0:0:\n"));
                } else {
                    s.push_str(&format!("{x},192,{t},1,0,0:0:0:0:\n"));
                }
            }
        }
        s
    }

    #[test]
    fn proj7k_evaluates_7k_and_scales_monotonically_with_rate() {
        let chart = sample_7k_chart();
        let r09 = analyze_7k_osu(&chart, 0.9).expect("proj7k 0.9x");
        let r10 = analyze_7k_osu(&chart, 1.0).expect("proj7k 1.0x");
        let r12 = analyze_7k_osu(&chart, 1.2).expect("proj7k 1.2x");
        assert!(r10.total_stars > 1.0 && r10.total_stars < 20.0);
        assert!(r10.total_stars > r09.total_stars);
        assert!(r12.total_stars > r10.total_stars);
        assert!(r12.dan_level > r10.dan_level);
    }
}
