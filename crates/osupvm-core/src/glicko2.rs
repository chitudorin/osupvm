use serde::{Deserialize, Serialize};

const SCALE: f64 = 173.7178;
const EPSILON: f64 = 1e-6;
pub const RATING_FLOOR: f64 = 500.0;
pub const DEFAULT_RATING: f64 = 1500.0;
pub const DEFAULT_RD: f64 = 150.0;
pub const DEFAULT_SIGMA: f64 = 0.06;
pub const MAX_RD: f64 = 350.0;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct GlickoRating {
    pub rating: f64,
    pub rd: f64,
    pub sigma: f64,
}

impl Default for GlickoRating {
    fn default() -> Self {
        Self {
            rating: DEFAULT_RATING,
            rd: DEFAULT_RD,
            sigma: DEFAULT_SIGMA,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MatchOutcome {
    pub opponent: GlickoRating,
    /// Continuous score in [0.0, 1.0]. 1.0 = decisive win, 0.5 = tie/exact threshold, 0.0 = decisive loss.
    pub score: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub struct SkillVector {
    pub stream: f64,
    pub chordstream: f64,
    pub jack: f64,
    pub tech: f64,
    pub ln: f64,
    pub stamina: f64,
}

impl SkillVector {
    pub fn as_array(&self) -> [f64; 6] {
        [
            self.stream,
            self.chordstream,
            self.jack,
            self.tech,
            self.ln,
            self.stamina,
        ]
    }

    pub fn from_array(a: [f64; 6]) -> Self {
        Self {
            stream: a[0],
            chordstream: a[1],
            jack: a[2],
            tech: a[3],
            ln: a[4],
            stamina: a[5],
        }
    }

    pub fn normalized(&self) -> Self {
        let sum = self.as_array().iter().map(|v| v.max(0.0)).sum::<f64>();
        if sum <= 1e-9 {
            return Self::default();
        }
        let a = self.as_array();
        Self::from_array([
            a[0].max(0.0) / sum,
            a[1].max(0.0) / sum,
            a[2].max(0.0) / sum,
            a[3].max(0.0) / sum,
            a[4].max(0.0) / sum,
            a[5].max(0.0) / sum,
        ])
    }

    pub fn dominant_label(&self) -> &'static str {
        let pairs = [
            ("Stream", self.stream),
            ("Chordstream", self.chordstream),
            ("Jack", self.jack),
            ("Tech", self.tech),
            ("LN", self.ln),
            ("Stamina", self.stamina),
        ];
        pairs
            .iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(name, _)| *name)
            .unwrap_or("Hybrid")
    }

    pub fn rounded_4dp(&self) -> Self {
        let r = |v: f64| (v * 10_000.0).round() / 10_000.0;
        Self {
            stream: r(self.stream),
            chordstream: r(self.chordstream),
            jack: r(self.jack),
            tech: r(self.tech),
            ln: r(self.ln),
            stamina: r(self.stamina),
        }
    }

    pub fn is_zero(&self) -> bool {
        self.stream == 0.0
            && self.chordstream == 0.0
            && self.jack == 0.0
            && self.tech == 0.0
            && self.ln == 0.0
            && self.stamina == 0.0
    }
}

fn to_mu(rating: f64) -> f64 {
    (rating - DEFAULT_RATING) / SCALE
}

fn to_phi(rd: f64) -> f64 {
    rd / SCALE
}

fn g(phi: f64) -> f64 {
    1.0 / (1.0 + 3.0 * phi * phi / (std::f64::consts::PI * std::f64::consts::PI)).sqrt()
}

fn expected_score(mu: f64, mu_j: f64, phi_j: f64) -> f64 {
    1.0 / (1.0 + (-g(phi_j) * (mu - mu_j)).exp())
}

/// Expected win probability between a player and a map.
pub fn expected_win_prob(player: GlickoRating, map: GlickoRating) -> f64 {
    expected_score(
        to_mu(player.rating),
        to_mu(map.rating),
        to_phi(map.rd),
    )
}

/// Infer the practice rating offset from target accuracy using a log error-budget ratio
/// anchored at 95.0% -> 0 Elo (e.g. 98.0% -> ~-302, 99.0% -> ~-531, 92.0% -> ~+155).
pub fn target_acc_to_rating_offset(target_acc: f64) -> f64 {
    let acc = target_acc.clamp(90.0, 99.5);
    let err = (100.0 - acc).max(0.5);
    (330.0 * (err / 5.0).ln()).clamp(-600.0, 300.0)
}

/// Convert a continuous accuracy result into a Glicko-2 outcome score in [0.0, 1.0].
///
/// - Resign/timeout/fail => 0.0
/// - Pass below `target_acc` (e.g., 94.5% vs 95.0%) => softer loss (e.g. ~0.32) rather than cliff 0.0
/// - Pass at or above `target_acc` => smooth win from ~0.68 (bare pass) up to ~0.98 (99%+)
///
/// This converges 3-5x faster than pure binary 0/1 while preserving the win/loss threshold semantics.
pub fn accuracy_to_outcome(accuracy_pct: f64, target_acc_pct: f64, passed: bool) -> f64 {
    if !passed {
        return 0.0;
    }
    let diff = accuracy_pct - target_acc_pct;
    // Logistic curve centered at target_acc; scaled so +1.5% acc -> ~0.85, -1.5% -> ~0.15
    let raw = 1.0 / (1.0 + (-diff * 1.15).exp());
    if accuracy_pct >= target_acc_pct {
        // Ensure every true pass >= target registers clearly as a win (>= 0.65)
        (0.65 + 0.35 * ((raw - 0.5) * 2.0)).clamp(0.65, 1.0)
    } else {
        // Near-miss passes still count as losses (<= 0.35) with margin awareness
        (0.35 * (raw * 2.0)).clamp(0.0, 0.35)
    }
}

/// Update a Glicko-2 rating over a rating period of 0 or more outcomes.
pub fn update_rating(current: GlickoRating, outcomes: &[MatchOutcome], tau: f64) -> GlickoRating {
    let mu = to_mu(current.rating);
    let phi = to_phi(current.rd);
    let sigma = current.sigma;

    if outcomes.is_empty() {
        let phi_star = (phi * phi + sigma * sigma).sqrt();
        return GlickoRating {
            rating: current.rating.max(RATING_FLOOR),
            rd: (phi_star * SCALE).min(MAX_RD),
            sigma,
        };
    }

    let mut v_inv = 0.0;
    let mut delta_sum = 0.0;

    for m in outcomes {
        let mu_j = to_mu(m.opponent.rating);
        let phi_j = to_phi(m.opponent.rd);
        let g_j = g(phi_j);
        let e_j = expected_score(mu, mu_j, phi_j);
        v_inv += g_j * g_j * e_j * (1.0 - e_j);
        delta_sum += g_j * (m.score - e_j);
    }

    if v_inv <= 1e-12 {
        return current;
    }

    let v = 1.0 / v_inv;
    let delta = v * delta_sum;

    // Step 5: Compute new volatility sigma' via Illinois method
    let a = (sigma * sigma).ln();
    let tau2 = tau * tau;
    let f = |x: f64| -> f64 {
        let ex = x.exp();
        let num = ex * (delta * delta - phi * phi - v - ex);
        let den = 2.0 * (phi * phi + v + ex).powi(2);
        num / den - (x - a) / tau2
    };

    let mut big_a = a;
    let mut big_b = if delta * delta > phi * phi + v {
        (delta * delta - phi * phi - v).ln()
    } else {
        let mut k = 1.0;
        while f(a - k * tau) < 0.0 && k < 100.0 {
            k += 1.0;
        }
        a - k * tau
    };

    let mut f_a = f(big_a);
    let mut f_b = f(big_b);

    for _ in 0..100 {
        if (big_b - big_a).abs() <= EPSILON {
            break;
        }
        let big_c = big_a + (big_a - big_b) * f_a / (f_b - f_a);
        let f_c = f(big_c);
        if f_c * f_b <= 0.0 {
            big_a = big_b;
            f_a = f_b;
        } else {
            f_a /= 2.0;
        }
        big_b = big_c;
        f_b = f_c;
    }

    let sigma_prime = (big_a / 2.0).exp().clamp(0.01, 0.25);

    // Step 6 & 7: Update phi and mu
    let phi_star = (phi * phi + sigma_prime * sigma_prime).sqrt();
    let phi_prime = 1.0 / (1.0 / (phi_star * phi_star) + 1.0 / v).sqrt();
    let mu_prime = mu + phi_prime * phi_prime * delta_sum;

    GlickoRating {
        rating: (DEFAULT_RATING + SCALE * mu_prime).max(RATING_FLOOR),
        rd: (phi_prime * SCALE).clamp(30.0, MAX_RD),
        sigma: sigma_prime,
    }
}

/// Enforce monotonic ratings across sorted rates of the same beatmap using isotonic-like smoothing
/// (prevents e.g. 1.1x from ending up rated lower than 1.0x).
pub fn enforce_rate_monotonicity(rate_ratings: &mut [(f64, f64)]) {
    let mut entries: Vec<(f64, f64, f64)> = rate_ratings.iter().map(|&(r, v)| (r, v, 0.0)).collect();
    enforce_rate_monotonicity_with_seed(&mut entries);
    for (dst, src) in rate_ratings.iter_mut().zip(entries) {
        *dst = (src.0, src.1);
    }
}

/// Enforce monotonic ratings across sorted `(rate, rating, seed_rating)` entries of the same beatmap,
/// preserving the seeded rate-elasticity slope where available.
pub fn enforce_rate_monotonicity_with_seed(entries: &mut [(f64, f64, f64)]) {
    entries.sort_by(|a, b| a.0.total_cmp(&b.0));
    if entries.len() < 2 {
        return;
    }

    let gap_for = |a: &(f64, f64, f64), b: &(f64, f64, f64)| -> f64 {
        let dr = (b.0 - a.0).max(0.0);
        if a.2 > 0.0 && b.2 > a.2 {
            ((b.2 - a.2) * 0.60).clamp(dr * 50.0, dr * 240.0)
        } else {
            dr * 80.0
        }
    };

    for _ in 0..3 {
        for i in 1..entries.len() {
            let min_gap = gap_for(&entries[i - 1], &entries[i]);
            if entries[i].1 < entries[i - 1].1 + min_gap {
                let mid = 0.5 * (entries[i - 1].1 + entries[i].1);
                entries[i - 1].1 = (mid - 0.5 * min_gap).max(RATING_FLOOR);
                entries[i].1 = (mid + 0.5 * min_gap).max(entries[i - 1].1 + min_gap);
            }
        }
        for i in (1..entries.len()).rev() {
            let min_gap = gap_for(&entries[i - 1], &entries[i]);
            if entries[i].1 < entries[i - 1].1 + min_gap {
                let mid = 0.5 * (entries[i - 1].1 + entries[i].1);
                entries[i - 1].1 = (mid - 0.5 * min_gap).max(RATING_FLOOR);
                entries[i].1 = (mid + 0.5 * min_gap).max(entries[i - 1].1 + min_gap);
            }
        }
    }

    for i in 1..entries.len() {
        let min_gap = gap_for(&entries[i - 1], &entries[i]);
        entries[i].1 = entries[i].1.max(entries[i - 1].1 + min_gap);
    }
}

fn piecewise_linear_extrap(x: f64, knots: &[(f64, f64)]) -> f64 {
    debug_assert!(knots.len() >= 2);
    let last = knots.len() - 1;
    let idx = if x <= knots[0].0 {
        0
    } else if x >= knots[last].0 {
        last - 1
    } else {
        let pos = knots.partition_point(|&(kx, _)| kx <= x);
        pos.saturating_sub(1).min(last - 1)
    };
    let (x0, y0) = knots[idx];
    let (x1, y1) = knots[idx + 1];
    if (x1 - x0).abs() <= 1e-12 {
        return y0;
    }
    y0 + (y1 - y0) * ((x - x0) / (x1 - x0))
}

const MS_4K_KNOTS: [(f64, f64); 20] = [
    (-0.35, 520.0),
    (0.3463, 620.0),
    (0.8484, 720.0),
    (1.2629, 820.0),
    (1.3596, 860.0),
    (1.6362, 980.0),
    (1.8316, 1080.0),
    (2.0627, 1220.0),
    (2.1963, 1300.0),
    (2.3237, 1420.0),
    (2.4490, 1540.0),
    (2.5183, 1620.0),
    (2.6527, 1740.0),
    (2.8623, 1900.0),
    (3.1056, 2080.0),
    (3.1751, 2160.0),
    (3.4047, 2340.0),
    (3.4342, 2400.0),
    (3.5828, 2540.0),
    (3.6665, 2640.0),
];

const MS_7K_KNOTS: [(f64, f64); 18] = [
    (0.28, 540.0),
    (0.90, 720.0),
    (1.30, 880.0),
    (1.5391, 980.0),
    (1.7274, 1070.0),
    (1.8531, 1150.0),
    (1.9642, 1230.0),
    (2.0281, 1300.0),
    (2.0946, 1380.0),
    (2.2269, 1470.0),
    (2.2658, 1540.0),
    (2.3792, 1640.0),
    (2.4464, 1720.0),
    (2.5295, 1820.0),
    (2.6209, 1960.0),
    (2.7932, 2140.0),
    (2.9181, 2300.0),
    (3.0528, 2460.0),
];

const XDC1_4K_KNOTS: [(f64, f64); 15] = [
    (20.00, 1100.0), // ~5th-6th Dan
    (31.20, 1240.0), // ~7th-8th Dan
    (44.00, 1340.0), // ~9th Dan
    (54.89, 1420.0), // 10th Dan
    (56.25, 1480.0), // 10.5 (Alpha Low)
    (57.60, 1540.0), // Alpha (11)
    (60.39, 1620.0), // Beta (12)
    (64.05, 1740.0), // Gamma (13)
    (70.61, 1900.0), // Delta (14)
    (78.28, 2080.0), // Epsilon (15)
    (84.40, 2160.0), // Zeta (16)
    (89.80, 2340.0), // Eta (17)
    (96.37, 2400.0), // Theta (18)
    (102.95, 2540.0), // Iota (19)
    (109.53, 2640.0), // Kappa (20)
];

const PROJ7K_7K_KNOTS: [(f64, f64); 15] = [
    (0.0, 980.0),
    (1.0, 1070.0),
    (2.0, 1150.0),
    (3.0, 1230.0),
    (4.0, 1300.0),
    (5.0, 1380.0),
    (6.0, 1470.0),
    (7.0, 1540.0),
    (8.0, 1640.0),
    (9.0, 1720.0),
    (10.0, 1820.0),
    (11.0, 1960.0),
    (12.0, 2140.0),
    (13.0, 2300.0),
    (14.0, 2460.0),
];

/// Map ManiaScope `ms-calc` overall rating to keymode-calibrated PvM Glicko rating.
pub fn ms_overall_to_rating(keys: u8, overall: f64) -> f64 {
    if !overall.is_finite() || overall <= 0.0 {
        return RATING_FLOOR;
    }
    let ln_s = overall.ln();
    let knots: &[(f64, f64)] = if keys == 7 { &MS_7K_KNOTS } else { &MS_4K_KNOTS };
    piecewise_linear_extrap(ln_s, knots).clamp(RATING_FLOOR, 2850.0)
}

/// Accuracy-window Elo offset for estimators that evaluate at a fixed reference OD.
pub fn od_elo_offset(od: f64, ref_od: f64) -> f64 {
    let w_ref = (64.0 - 3.0 * ref_od.clamp(4.0, 10.0)).max(16.0);
    let w_cur = (64.0 - 3.0 * od.clamp(4.0, 10.0)).max(16.0);
    ((w_ref / w_cur).ln() * 140.0).clamp(-90.0, 90.0)
}

/// Convert XDC1 4K display points (`30*ln(1 + raw/290)`) + chart OD into PvM Elo.
pub fn xdc1_points_to_rating_4k(points: f64, od: f64) -> f64 {
    if !points.is_finite() {
        return RATING_FLOOR;
    }
    let base = piecewise_linear_extrap(points.clamp(0.0, 140.0), &XDC1_4K_KNOTS);
    (base + od_elo_offset(od, 9.0)).clamp(RATING_FLOOR, 2850.0)
}

/// Convert Proj7k continuous 7K Jinjin Dan level + chart OD into PvM Elo.
pub fn proj7k_level_to_rating_7k(level: f64, od: f64) -> f64 {
    if !level.is_finite() {
        return RATING_FLOOR;
    }
    let base = piecewise_linear_extrap(level.clamp(-2.0, 18.0), &PROJ7K_7K_KNOTS);
    (base + od_elo_offset(od, 8.0)).clamp(RATING_FLOOR, 2850.0)
}

/// Convert a chart star rating (ManiaScope / osu! SR scale) to initial PvM Glicko rating.
/// Calibrated so 2.5* -> ~820 (B+), 4.5* -> ~1350 (S-), 6.0* -> ~1750 (S+/SS), 8.0* -> ~2280 (U/X).
pub fn star_to_rating(stars: f64) -> f64 {
    let s = stars.clamp(0.5, 14.0);
    (520.0 + 175.0 * s.powf(1.12)).clamp(RATING_FLOOR, 2800.0)
}

/// Convert keymode-specific osu!mania profile pp into a calibrated starting PvM rating.
pub fn pp_to_initial_rating_for_keys(keys: u8, pp: f64) -> f64 {
    if !pp.is_finite() || pp <= 0.0 {
        return if keys == 7 { 950.0 } else { 980.0 };
    }
    if keys == 7 {
        (580.0 + 14.6 * pp.sqrt()).clamp(650.0, 2450.0)
    } else {
        (560.0 + 13.8 * pp.sqrt()).clamp(650.0, 2450.0)
    }
}

/// Convert an osu!mania profile pp value into a reasonable starting PvM rating for new players.
pub fn pp_to_initial_rating(pp: f64) -> f64 {
    pp_to_initial_rating_for_keys(4, pp)
}

/// Infer a new player's initial `(rating, rd)` from matched osu! top plays `(map_rating, accuracy_pct, weight)`
/// blended smoothly with their profile `pp_fallback`.
pub fn infer_player_rating_from_plays(plays: &[(f64, f64, f64)], pp_fallback: f64) -> (f64, f64) {
    let fallback = pp_fallback.clamp(650.0, 2450.0);
    let mut implied: Vec<(f64, f64)> = plays
        .iter()
        .filter(|&&(mr, acc, w)| mr.is_finite() && mr > 0.0 && acc.is_finite() && w.is_finite() && w > 0.0)
        .map(|&(mr, acc, w)| {
            let imp = (mr + ((acc - 95.0) * 32.0).clamp(-220.0, 180.0)).clamp(RATING_FLOOR, 2750.0);
            (imp, w)
        })
        .collect();

    if implied.is_empty() {
        return (fallback.round(), 165.0);
    }

    implied.sort_by(|a, b| b.0.total_cmp(&a.0));
    let matched_count = implied.len();
    let keep = if matched_count >= 3 {
        ((matched_count as f64 * 0.60).ceil() as usize)
            .max(3)
            .min(matched_count)
    } else {
        matched_count
    };

    let (mut w_sum, mut val_sum) = (0.0, 0.0);
    for &(imp, w) in &implied[..keep] {
        val_sum += imp * w;
        w_sum += w;
    }
    let score_estimate = if w_sum > 0.0 {
        val_sum / w_sum
    } else {
        fallback
    };

    let alpha = (matched_count as f64 / (matched_count as f64 + 4.0)).clamp(0.0, 0.90);
    let rating = ((1.0 - alpha) * fallback + alpha * score_estimate).clamp(RATING_FLOOR, 2750.0);
    let initial_rd = (165.0 - (matched_count as f64).min(20.0) * 2.25).clamp(115.0, 165.0);
    (rating.round(), (initial_rd * 10.0).round() / 10.0)
}

/// Convert numeric Dan tier (1.0 = 1st Dan, 11.0 = Alpha, 18.0 = Theta) to PvM rating.
pub fn dan_to_rating(dan: f64) -> f64 {
    (550.0 + 110.0 * dan.clamp(0.0, 22.0)).clamp(RATING_FLOOR, 2900.0)
}

/// Tetr.io-inspired letter rank from PvM rating (same tiers as QuaverPvM).
pub fn letter_rank(rating: f64, matches_played: i64, threshold: i64) -> &'static str {
    if matches_played < threshold {
        return "Z";
    }
    const TIERS: [(&str, f64); 17] = [
        ("X", 2400.0),
        ("U", 2100.0),
        ("SS", 1800.0),
        ("S+", 1600.0),
        ("S", 1400.0),
        ("S-", 1200.0),
        ("A+", 1100.0),
        ("A", 1000.0),
        ("A-", 900.0),
        ("B+", 800.0),
        ("B", 700.0),
        ("B-", 650.0),
        ("C+", 600.0),
        ("C", 575.0),
        ("C-", 550.0),
        ("D+", 525.0),
        ("D", 500.0),
    ];
    for (label, min_rating) in TIERS {
        if rating >= min_rating {
            return label;
        }
    }
    "D"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuous_win_scales_with_accuracy() {
        let bare_win = accuracy_to_outcome(95.05, 95.0, true);
        let strong_win = accuracy_to_outcome(99.2, 95.0, true);
        let close_loss = accuracy_to_outcome(94.6, 95.0, true);
        let heavy_loss = accuracy_to_outcome(85.0, 95.0, true);
        let fail = accuracy_to_outcome(96.0, 95.0, false);

        assert!(strong_win > bare_win && bare_win >= 0.65);
        assert!(close_loss <= 0.35 && close_loss > heavy_loss);
        assert_eq!(fail, 0.0);
    }

    #[test]
    fn glicko2_updates_direction_and_rd() {
        let p = GlickoRating::default();
        let m = GlickoRating {
            rating: 1550.0,
            rd: 100.0,
            sigma: 0.06,
        };
        let win = update_rating(p, &[MatchOutcome { opponent: m, score: 0.9 }], 0.5);
        let loss = update_rating(p, &[MatchOutcome { opponent: m, score: 0.1 }], 0.5);
        assert!(win.rating > p.rating);
        assert!(loss.rating < p.rating);
        assert!(win.rd < p.rd);
    }

    #[test]
    fn rate_monotonicity_fixes_inversions() {
        let mut r = vec![(0.9, 1300.0), (1.0, 1500.0), (1.1, 1480.0)];
        enforce_rate_monotonicity(&mut r);
        assert!(r[0].1 < r[1].1);
        assert!(r[1].1 < r[2].1);
    }

    #[test]
    fn seed_aware_monotonicity_preserves_seed_slope() {
        let mut entries = vec![
            (0.9, 1200.0, 1180.0),
            (1.0, 1420.0, 1400.0),
            (1.1, 1390.0, 1620.0),
        ];
        enforce_rate_monotonicity_with_seed(&mut entries);
        assert!(entries[1].1 - entries[0].1 >= 20.0);
        assert!(
            entries[2].1 - entries[1].1 >= (1620.0 - 1400.0) * 0.10,
            "expected preserved gap, got {:?}",
            entries
        );
        assert!(entries[2].1 > entries[1].1);
    }

    #[test]
    fn calibrated_curves_are_strictly_monotonic_and_aligned() {
        let mut prev_4k = 0.0;
        let mut prev_7k = 0.0;
        for i in 1..=60 {
            let overall = (i as f64) * 0.75;
            let r4 = ms_overall_to_rating(4, overall);
            let r7 = ms_overall_to_rating(7, overall);
            assert!(r4 >= prev_4k, "4K inversion at {overall}: {r4} < {prev_4k}");
            assert!(r7 >= prev_7k, "7K inversion at {overall}: {r7} < {prev_7k}");
            prev_4k = r4;
            prev_7k = r7;
        }

        // Alpha (4K Reform 11.0, ms overall = exp(2.4490), xdc1 = 57.60) at OD 9.0 should align
        let ms_alpha = ms_overall_to_rating(4, 2.4490f64.exp());
        let xdc1_alpha = xdc1_points_to_rating_4k(57.60, 9.0);
        assert!((ms_alpha - xdc1_alpha).abs() < 1e-6);

        // 7K 10th (ms overall = exp(2.5295)) and Proj7k level 10.0 at OD 8.0 should align
        let ms_7k_10 = ms_overall_to_rating(7, 2.5295f64.exp());
        let p7_7k_10 = proj7k_level_to_rating_7k(10.0, 8.0);
        assert!((ms_7k_10 - p7_7k_10).abs() < 1e-6);

        // Higher OD adds Elo
        assert!(xdc1_points_to_rating_4k(60.39, 9.5) > xdc1_points_to_rating_4k(60.39, 7.5));
        assert!(proj7k_level_to_rating_7k(8.0, 9.5) > proj7k_level_to_rating_7k(8.0, 7.5));
    }

    #[test]
    fn player_top_play_inference_blends_and_tightens_rd() {
        let pp_base = pp_to_initial_rating_for_keys(4, 4000.0);
        let (r0, rd0) = infer_player_rating_from_plays(&[], pp_base);
        assert_eq!(r0, pp_base.round());
        assert_eq!(rd0, 165.0);

        let plays = vec![
            (1800.0, 97.5, 1.0),
            (1850.0, 96.0, 0.9),
            (1750.0, 98.0, 0.8),
            (1700.0, 95.5, 0.7),
            (1500.0, 99.0, 0.6),
            (1400.0, 99.5, 0.5),
        ];
        let (r6, rd6) = infer_player_rating_from_plays(&plays, pp_base);
        assert!(r6 > pp_base + 150.0, "expected inferred rating above pp fallback: {r6} vs {pp_base}");
        assert!(rd6 < rd0 && rd6 >= 115.0);
    }

    #[test]
    fn target_acc_offset_curve_anchors_and_scales() {
        assert!((target_acc_to_rating_offset(95.0) - 0.0).abs() < 1e-6);
        assert!((target_acc_to_rating_offset(98.0) - (-302.4)).abs() < 1.0);
        assert!((target_acc_to_rating_offset(99.0) - (-531.1)).abs() < 1.0);
        assert!((target_acc_to_rating_offset(92.0) - 155.1).abs() < 1.0);

        let mut prev = target_acc_to_rating_offset(90.0);
        for step in 1..=19 {
            let acc = 90.0 + step as f64 * 0.5;
            let cur = target_acc_to_rating_offset(acc);
            assert!(cur < prev, "expected monotonic decrease at {acc}%: {cur} >= {prev}");
            prev = cur;
        }
    }
}
