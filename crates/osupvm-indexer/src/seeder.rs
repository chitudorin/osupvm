use crate::empirical::{compute_live_score_adjustment, EmpiricalStore, LiveEmpiricalHint};
use crate::proj7k;
use crate::xdc1;
use anyhow::{bail, Result};
use osupvm_core::db::MapImportItem;
use osupvm_core::glicko2::{
    enforce_rate_monotonicity, ms_overall_to_rating, proj7k_level_to_rating_7k, star_to_rating,
    xdc1_points_to_rating_4k, SkillVector, RATING_FLOOR,
};
use osupvm_core::osu_parser::{calculate_lazer_stars_batch, parse_and_analyze_osu_with_stars};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

pub const CURRENT_SEED_PREFIX: &str = "ms-calc-v2";

fn standard_ms_params() -> &'static ms_calc::params::Params {
    static PARAMS: OnceLock<ms_calc::params::Params> = OnceLock::new();
    PARAMS.get_or_init(ms_calc::features::standard_params)
}

#[derive(Debug, Clone)]
pub struct SeededRate {
    pub rate: f64,
    pub keys: u8,
    pub artist: String,
    pub title: String,
    pub version: String,
    pub creator: String,
    pub od: f64,
    pub bpm: f64,
    pub length_sec: f64,
    pub ln_ratio: f64,
    pub stars: f64,
    pub initial_rating: f64,
    pub initial_rd: f64,
    pub seed_rating: f64,
    pub dominant_skill: String,
    pub skills: SkillVector,
    pub seed_source: String,
}

impl SeededRate {
    pub fn into_import_item(self, beatmap_id: i64, beatmapset_id: i64) -> MapImportItem {
        MapImportItem {
            beatmap_id,
            beatmapset_id,
            rate: self.rate,
            keys: self.keys,
            artist: self.artist,
            title: self.title,
            version: self.version,
            creator: self.creator,
            od: self.od,
            bpm: self.bpm,
            length_sec: self.length_sec,
            ln_ratio: self.ln_ratio,
            stars: self.stars,
            initial_rating: self.initial_rating,
            initial_rd: Some(self.initial_rd),
            seed_rating: Some(self.seed_rating),
            dominant_skill: self.dominant_skill,
            skills: self.skills,
            seed_source: self.seed_source,
            is_loved: false,
        }
    }
}

pub struct ChartSeeder {
    params: &'static ms_calc::params::Params,
    empirical: Option<Arc<EmpiricalStore>>,
    enable_ensemble: bool,
}

impl ChartSeeder {
    pub fn new(empirical: Option<Arc<EmpiricalStore>>, enable_ensemble: bool) -> Self {
        Self {
            params: standard_ms_params(),
            empirical,
            enable_ensemble,
        }
    }

    pub fn seed_beatmap_rates(
        &self,
        beatmap_id: i64,
        osu_text: &str,
        rates: &[f64],
        official_sr_1x: Option<f64>,
        live_emp: Option<&LiveEmpiricalHint>,
    ) -> Result<Vec<SeededRate>> {
        if rates.is_empty() {
            return Ok(Vec::new());
        }

        let exact_stars: HashMap<i32, f64> = calculate_lazer_stars_batch(osu_text, rates)
            .unwrap_or_default()
            .into_iter()
            .map(|(r, s)| ((r * 100.0).round() as i32, s))
            .collect();

        match self.seed_with_ms_calc(beatmap_id, osu_text, rates, &exact_stars, official_sr_1x, live_emp) {
            Ok(out) if !out.is_empty() => Ok(out),
            Ok(_) | Err(_) => self.seed_fallback(osu_text, rates, &exact_stars, official_sr_1x),
        }
    }

    fn seed_with_ms_calc(
        &self,
        beatmap_id: i64,
        osu_text: &str,
        rates: &[f64],
        exact_stars: &HashMap<i32, f64>,
        official_sr_1x: Option<f64>,
        live_emp: Option<&LiveEmpiricalHint>,
    ) -> Result<Vec<SeededRate>> {
        let chart = ms_calc::chart::parse(osu_text.as_bytes())
            .map_err(|e| anyhow::anyhow!("ms-calc parse error: {e:?}"))?;
        if chart.keys != 4 && chart.keys != 7 {
            bail!("unsupported key count {}", chart.keys);
        }
        if chart.len() < 16 {
            bail!("too few notes ({})", chart.len());
        }

        let keys = chart.keys as u8;
        let base_bpm = extract_base_bpm(osu_text);
        let first_t = chart.t.first().copied().unwrap_or(0.0);
        let last_end = chart.last_end().max(first_t + 1000.0);
        let base_drain_ms = (last_end - first_t).max(1000.0);
        let ln_count = chart
            .t
            .iter()
            .zip(&chart.end)
            .filter(|(t, e)| e > t)
            .count();
        let ln_ratio = ((ln_count as f64 / chart.len() as f64) * 1000.0).round() / 1000.0;

        let layout = Arc::new(ms_calc::layout::Layout::new(&chart));
        let mut results = Vec::with_capacity(rates.len());

        for &rate in rates {
            let res = ms_calc::compute::compute_stored(
                &chart,
                rate,
                true,
                Some(&layout),
                self.params,
            )
            .map_err(|e| anyhow::anyhow!("ms-calc compute error at {rate}x: {e}"))?;

            let Some(scores) = res.dict("scores") else {
                bail!("ms-calc returned no scores dict");
            };
            let overall = scores.f("overall");
            if !overall.is_finite() || overall <= 0.0 {
                bail!("ms-calc returned invalid overall {overall}");
            }

            let max_score = |names: &[&str]| -> f64 {
                names
                    .iter()
                    .map(|k| scores.fget(k, 0.0).max(0.0))
                    .fold(0.0, f64::max)
            };
            let endurance_load = res
                .dict("endurance")
                .map_or(0.0, |e| e.fget("load", 0.0).max(0.0));
            let stam_ratio = (scores.fget("stamina", overall) / overall.max(0.01) - 0.88).max(0.0);
            let stamina_raw = (stam_ratio * 2.5 + endurance_load * 0.45) * overall;

            let rice_factor = 1.0 - 0.45 * ((ln_ratio - 0.25) / 0.65).clamp(0.0, 1.0);
            let ln_raw = max_score(&[
                "ln",
                "ln_general",
                "ln_tech",
                "ln_inverse",
                "ln_release",
                "shield",
            ])
            .max(if ln_ratio >= 0.30 {
                overall * ln_ratio * 1.15
            } else {
                0.0
            });
            let skills = SkillVector {
                stream: max_score(&[
                    "stream",
                    "delay",
                    "dump",
                    "jumptrill",
                    "splittrill",
                    "trill1h",
                    "anchor",
                ]) * rice_factor,
                chordstream: max_score(&["jumpstream", "handstream", "chordstream", "bracket"])
                    * rice_factor,
                jack: max_score(&[
                    "jackspeed",
                    "jack",
                    "chordjack",
                    "minijack",
                    "longjack",
                    "vibro",
                    "quadstream",
                ]) * rice_factor,
                tech: max_score(&["technical", "patterntech", "rhythmtech", "sv"]) * rice_factor,
                ln: ln_raw,
                stamina: stamina_raw.max(0.0),
            }
            .normalized()
            .rounded_4dp();

            let dominant_skill = skills.dominant_label().to_string();
            let ms_elo = ms_overall_to_rating(keys, overall);
            let mut elo = ms_elo;
            let mut spread_opt: Option<f64> = None;
            let mut source = String::from(CURRENT_SEED_PREFIX);

            if self.enable_ensemble {
                if keys == 4 && ln_ratio < 0.18 && ms_elo >= 1420.0 {
                    if let Some(xr) = xdc1::analyze_4k(osu_text, rate) {
                        let x_elo = xdc1_points_to_rating_4k(xr.rating, chart.od);
                        let w = ((ms_elo - 1420.0) / 200.0).clamp(0.0, 1.0) * 0.35;
                        elo = (1.0 - w) * ms_elo + w * x_elo;
                        spread_opt = Some((ms_elo - x_elo).abs());
                        source.push_str("+xdc1");
                    }
                } else if keys == 7 && ms_elo >= 900.0 {
                    if let Some(pr) = proj7k::analyze_7k_osu(osu_text, rate) {
                        let p_elo = proj7k_level_to_rating_7k(pr.dan_level, chart.od);
                        let w = ((ms_elo - 900.0) / 200.0).clamp(0.0, 1.0) * 0.25;
                        elo = (1.0 - w) * ms_elo + w * p_elo;
                        spread_opt = Some((ms_elo - p_elo).abs());
                        source.push_str("+proj7k");
                    }
                }
            }

            let mut emp_n = 0.0f64;
            let mut high_variance = false;
            if let Some(ref store) = self.empirical {
                if let Some((off, n, tag)) = store.lookup_offset_elo(beatmap_id, keys, rate, overall) {
                    elo += off;
                    emp_n = n;
                    source.push('+');
                    source.push_str(tag);
                } else if let Some(hint) = live_emp {
                    if let Some((off, n, hv)) = compute_live_score_adjustment(hint, elo, rate) {
                        elo += off;
                        emp_n = n;
                        high_variance = hv;
                        source.push_str("+emp-osu");
                    }
                }
            } else if let Some(hint) = live_emp {
                if let Some((off, n, hv)) = compute_live_score_adjustment(hint, elo, rate) {
                    elo += off;
                    emp_n = n;
                    high_variance = hv;
                    source.push_str("+emp-osu");
                }
            }

            let vibro_share = scores.fget("vibro", 0.0) / overall.max(0.01);
            let sv_share = scores.fget("sv", 0.0) / overall.max(0.01);
            let mut rd = 145.0;
            if emp_n >= 15.0 {
                rd -= 25.0 + ((emp_n - 15.0) / 30.0).clamp(0.0, 1.0) * 10.0;
            }
            if let Some(spread) = spread_opt {
                if spread <= 60.0 {
                    rd -= 20.0;
                } else if spread > 120.0 {
                    let emp_damp = 1.0 - (emp_n / 40.0).clamp(0.0, 0.70);
                    rd += ((spread - 120.0) * 0.45 * emp_damp).min(60.0);
                }
            }
            if emp_n < 10.0
                && (vibro_share >= 0.45 || sv_share >= 0.40 || high_variance || ln_ratio >= 0.75)
            {
                rd += 25.0;
            }
            let initial_rd = rd.clamp(85.0, 220.0).round();

            let rate_key = (rate * 100.0).round() as i32;
            let stars = exact_stars
                .get(&rate_key)
                .copied()
                .or_else(|| {
                    official_sr_1x
                        .filter(|&sr| sr > 0.05 && (rate - 1.0).abs() < 0.005)
                        .map(|sr| (sr * 100.0).round() / 100.0)
                })
                .unwrap_or_else(|| {
                    let s = ms_calc::anchor::stars(i64::from(keys), overall);
                    if s.is_finite() && s > 0.0 {
                        (s * 100.0).round() / 100.0
                    } else {
                        ((overall / 3.0).clamp(0.5, 14.0) * 100.0).round() / 100.0
                    }
                });

            let rounded_elo = elo.clamp(RATING_FLOOR, 2850.0).round();
            results.push(SeededRate {
                rate: (rate * 100.0).round() / 100.0,
                keys,
                artist: chart.artist.clone(),
                title: chart.title.clone(),
                version: chart.version.clone(),
                creator: chart.creator.clone(),
                od: chart.od,
                bpm: (base_bpm * rate * 10.0).round() / 10.0,
                length_sec: ((base_drain_ms / rate / 1000.0) * 10.0).round() / 10.0,
                ln_ratio,
                stars,
                initial_rating: rounded_elo,
                initial_rd,
                seed_rating: rounded_elo,
                dominant_skill,
                skills,
                seed_source: source,
            });
        }

        // Guarantee strict rate monotonicity across the seeded rate ladder
        let mut mono: Vec<(f64, f64)> = results
            .iter()
            .map(|r| (r.rate, r.initial_rating))
            .collect();
        enforce_rate_monotonicity(&mut mono);
        results.sort_by(|a, b| a.rate.total_cmp(&b.rate));
        for (item, &(_, adj)) in results.iter_mut().zip(&mono) {
            let r = adj.round();
            item.initial_rating = r;
            item.seed_rating = r;
        }

        Ok(results)
    }

    fn seed_fallback(
        &self,
        osu_text: &str,
        rates: &[f64],
        exact_stars: &HashMap<i32, f64>,
        official_sr_1x: Option<f64>,
    ) -> Result<Vec<SeededRate>> {
        let mut out = Vec::with_capacity(rates.len());
        for &rate in rates {
            let rate_key = (rate * 100.0).round() as i32;
            let pre = exact_stars.get(&rate_key).copied();
            if let Ok(a) = parse_and_analyze_osu_with_stars(osu_text, rate, pre) {
                let (stars, seed_source) = if let Some(s) = pre {
                    (s, "rosu-pp-fallback")
                } else if let Some(sr) = official_sr_1x.filter(|&v| v > 0.05 && (rate - 1.0).abs() < 0.005) {
                    ((sr * 100.0).round() / 100.0, "osu-sr-fallback")
                } else {
                    (a.estimated_stars, "osupvm-builtin")
                };
                let rating = star_to_rating(stars).round();
                out.push(SeededRate {
                    rate: (rate * 100.0).round() / 100.0,
                    keys: a.keys,
                    artist: a.artist,
                    title: a.title,
                    version: a.version,
                    creator: a.creator,
                    od: a.od,
                    bpm: a.bpm,
                    length_sec: a.drain_sec,
                    ln_ratio: a.ln_ratio,
                    stars,
                    initial_rating: rating,
                    initial_rd: 165.0,
                    seed_rating: rating,
                    dominant_skill: a.dominant_skill,
                    skills: a.skills.rounded_4dp(),
                    seed_source: seed_source.into(),
                });
            }
        }
        Ok(out)
    }
}

fn extract_base_bpm(osu_text: &str) -> f64 {
    let mut in_tp = false;
    for raw in osu_text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_tp = line == "[TimingPoints]";
            continue;
        }
        if in_tp {
            let mut parts = line.split(',');
            let _offset = parts.next();
            if let Some(beat_len_str) = parts.next() {
                if let Ok(beat_len) = beat_len_str.trim().parse::<f64>() {
                    if beat_len > 0.0 {
                        return 60_000.0 / beat_len;
                    }
                }
            }
        }
    }
    120.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_chart(keys: u8, od: f64, step_ms: i64) -> String {
        let mut s = format!(
            "osu file format v14\n[General]\nMode: 3\n[Metadata]\nTitle:Test Chart\nArtist:Demo\nCreator:Mapper\nVersion:{keys}K\n[Difficulty]\nCircleSize:{keys}\nOverallDifficulty:{od}\n[TimingPoints]\n0,300,4,1,0,100,1,0\n[HitObjects]\n"
        );
        let rows_4k: &[&[usize]] = &[&[0, 2], &[1, 3], &[0, 1, 2], &[1, 2, 3]];
        let rows_7k: &[&[usize]] = &[&[0, 2, 4], &[1, 3, 5], &[2, 4, 6], &[0, 3, 6]];
        let pattern = if keys == 7 { rows_7k } else { rows_4k };
        for i in 0..320 {
            let t = 1000 + (i as i64) * step_ms;
            for &col in pattern[i % pattern.len()] {
                let x = ((col as f64 + 0.5) * 512.0 / f64::from(keys)).round() as i32;
                s.push_str(&format!("{x},192,{t},1,0,0:0:0:0:\n"));
            }
        }
        s
    }

    fn make_ln_chart(keys: u8, od: f64, step_ms: i64) -> String {
        let mut s = format!(
            "osu file format v14\n[General]\nMode: 3\n[Metadata]\nTitle:LN Test Chart\nArtist:Demo\nCreator:Mapper\nVersion:{keys}K LN\n[Difficulty]\nCircleSize:{keys}\nOverallDifficulty:{od}\n[TimingPoints]\n0,300,4,1,0,100,1,0\n[HitObjects]\n"
        );
        let k = keys as usize;
        for i in 0..320usize {
            let t = 1000 + (i as i64) * step_ms;
            let cols: Vec<(usize, i64)> = if keys == 7 {
                vec![(i % k, 210), ((i + 3) % k, 170), ((i + 5) % k, 140)]
            } else {
                vec![(i % k, 210), ((i + 2) % k, 160)]
            };
            for (col, dur) in cols {
                let x = ((col as f64 + 0.5) * 512.0 / f64::from(keys)).round() as i32;
                let end_t = t + dur;
                s.push_str(&format!("{x},192,{t},128,0,{end_t}:0:0:0:0:\n"));
            }
        }
        s
    }

    #[test]
    fn seeds_4k_and_7k_across_rates_od_and_empirical() {
        let mut emp = EmpiricalStore::default();
        emp.slopes.insert(4, 2.3);
        emp.mb.insert(9001, (0.28, 30.0));
        let seeder = ChartSeeder::new(Some(Arc::new(emp)), true);

        let c4_od7 = make_chart(4, 7.0, 90);
        let c4_od10 = make_chart(4, 10.0, 90);
        let c4_ln = make_ln_chart(4, 8.5, 130);
        let c7_rc = make_chart(7, 8.0, 95);
        let c7_ln = make_ln_chart(7, 8.5, 130);

        let r4 = seeder
            .seed_beatmap_rates(9001, &c4_od7, &[0.85, 1.0, 1.2], None, None)
            .unwrap();
        assert_eq!(r4.len(), 3);
        assert!(r4[0].initial_rating < r4[1].initial_rating);
        assert!(r4[1].initial_rating < r4[2].initial_rating);
        assert!(r4[1].seed_source.starts_with(CURRENT_SEED_PREFIX));
        assert!(r4[1].seed_source.contains("+emp-msp"));
        assert!(r4[1].initial_rd < 145.0);

        let r4_od10 = seeder
            .seed_beatmap_rates(9002, &c4_od10, &[1.0], None, None)
            .unwrap();
        let r4_od7_no_emp = ChartSeeder::new(None, true)
            .seed_beatmap_rates(9002, &c4_od7, &[1.0], None, None)
            .unwrap();
        assert!(
            r4_od10[0].initial_rating > r4_od7_no_emp[0].initial_rating,
            "expected OD 10 ({}) > OD 7 ({})",
            r4_od10[0].initial_rating,
            r4_od7_no_emp[0].initial_rating
        );

        let r4_ln = seeder.seed_beatmap_rates(9003, &c4_ln, &[1.0], None, None).unwrap();
        assert_eq!(r4_ln[0].dominant_skill, "LN");
        assert!(!r4_ln[0].seed_source.contains("+xdc1"));

        let r7 = seeder
            .seed_beatmap_rates(9004, &c7_rc, &[0.9, 1.0, 1.2], None, None)
            .unwrap();
        assert_eq!(r7[0].keys, 7);
        assert!(r7[0].initial_rating < r7[1].initial_rating && r7[1].initial_rating < r7[2].initial_rating);

        let r7_ln = seeder.seed_beatmap_rates(9005, &c7_ln, &[1.0], None, None).unwrap();
        assert_eq!(r7_ln[0].dominant_skill, "LN");
    }
}
