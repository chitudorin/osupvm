use crate::glicko2::{star_to_rating, SkillVector};
use anyhow::{bail, Context, Result};
use rosu_pp::{Beatmap as RosuBeatmap, Difficulty as RosuDifficulty};
use serde::{Deserialize, Serialize};

/// Compute exact osu!lazer star rating for a beatmap at the given playback `rate` using `rosu-pp`.
pub fn calculate_lazer_stars(osu_text: &str, rate: f64) -> Result<f64> {
    if !rate.is_finite() || rate <= 0.1 || rate > 3.0 {
        bail!("invalid playback rate {rate}");
    }
    let map = RosuBeatmap::from_bytes(osu_text.as_bytes())
        .context("failed to parse .osu with rosu-pp")?;
    let attrs = RosuDifficulty::new().clock_rate(rate).calculate(&map);
    let stars = attrs.stars();
    if !stars.is_finite() || stars <= 0.0 {
        bail!("rosu-pp returned invalid star rating {stars}");
    }
    Ok((stars * 100.0).round() / 100.0)
}

/// Compute exact osu!lazer star ratings for a beatmap across multiple playback `rates` (parsing `.osu` once).
pub fn calculate_lazer_stars_batch(osu_text: &str, rates: &[f64]) -> Result<Vec<(f64, f64)>> {
    let map = RosuBeatmap::from_bytes(osu_text.as_bytes())
        .context("failed to parse .osu with rosu-pp")?;
    let mut out = Vec::with_capacity(rates.len());
    for &rate in rates {
        if !rate.is_finite() || rate <= 0.1 || rate > 3.0 {
            bail!("invalid playback rate {rate}");
        }
        let stars = RosuDifficulty::new().clock_rate(rate).calculate(&map).stars();
        if !stars.is_finite() || stars <= 0.0 {
            bail!("rosu-pp returned invalid star rating {stars} at rate {rate}");
        }
        out.push((rate, (stars * 100.0).round() / 100.0));
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Note {
    pub col: usize,
    /// Note head time in milliseconds (scaled by rate).
    pub time_ms: f64,
    /// Note tail time in milliseconds for LN (equal to time_ms for tap notes).
    pub end_ms: f64,
    pub is_ln: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillBin {
    pub sec: usize,
    pub nps: f64,
    pub strain: f64,
    pub dominant: String,
    pub ln_share: f64,
    pub jack_share: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChartAnalysis {
    pub keys: u8,
    pub od: f64,
    pub title: String,
    pub artist: String,
    pub version: String,
    pub creator: String,
    pub bpm: f64,
    pub drain_sec: f64,
    pub note_count: usize,
    pub ln_count: usize,
    pub ln_ratio: f64,
    pub avg_nps: f64,
    pub peak_nps: f64,
    pub estimated_stars: f64,
    pub initial_rating: f64,
    pub skills: SkillVector,
    pub dominant_skill: String,
    pub timeline: Vec<SkillBin>,
    pub notes: Vec<Note>,
}

/// Parse an osu!mania `.osu` file (4K or 7K) at a given playback `rate` (e.g. 0.8..=1.5)
/// and compute its exact osu!lazer star rating (via `rosu-pp`), 6-axis skill vector, and 1-second skill timeline.
pub fn parse_and_analyze_osu(text: &str, rate: f64) -> Result<ChartAnalysis> {
    parse_and_analyze_osu_with_stars(text, rate, None)
}

/// Same as [`parse_and_analyze_osu`], accepting an optional precomputed osu!lazer star rating
/// (e.g., from [`calculate_lazer_stars_batch`]) to avoid reparsing `.osu` with `rosu-pp` per rate.
pub fn parse_and_analyze_osu_with_stars(
    text: &str,
    rate: f64,
    precomputed_stars: Option<f64>,
) -> Result<ChartAnalysis> {
    if !rate.is_finite() || rate <= 0.1 || rate > 3.0 {
        bail!("invalid playback rate {rate}");
    }

    let mut section = String::new();
    let mut mode: i32 = 0;
    let mut keys_f: f64 = 4.0;
    let mut od: f64 = 8.0;
    let mut title = String::new();
    let mut artist = String::new();
    let mut version = String::new();
    let mut creator = String::new();
    let mut base_bpm: f64 = 120.0;
    let mut got_bpm = false;

    let mut raw_objects: Vec<(i32, f64, i32, f64)> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        match section.as_str() {
            "General" => {
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim() == "Mode" {
                        mode = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            "Metadata" => {
                if let Some((k, v)) = line.split_once(':') {
                    match k.trim() {
                        "Title" => title = v.trim().to_string(),
                        "Artist" => artist = v.trim().to_string(),
                        "Version" => version = v.trim().to_string(),
                        "Creator" => creator = v.trim().to_string(),
                        _ => {}
                    }
                }
            }
            "Difficulty" => {
                if let Some((k, v)) = line.split_once(':') {
                    match k.trim() {
                        "CircleSize" => keys_f = v.trim().parse().unwrap_or(4.0),
                        "OverallDifficulty" => od = v.trim().parse().unwrap_or(8.0),
                        _ => {}
                    }
                }
            }
            "TimingPoints" => {
                if !got_bpm {
                    let mut parts = line.split(',');
                    let _offset = parts.next();
                    if let Some(beat_len_str) = parts.next() {
                        if let Ok(beat_len) = beat_len_str.trim().parse::<f64>() {
                            if beat_len > 0.0 {
                                base_bpm = (60_000.0 / beat_len) * rate;
                                got_bpm = true;
                            }
                        }
                    }
                }
            }
            "HitObjects" => {
                let mut parts = line.split(',');
                let Some(p0) = parts.next() else { continue };
                let Some(_p1) = parts.next() else { continue };
                let Some(p2) = parts.next() else { continue };
                let Some(p3) = parts.next() else { continue };
                let Some(_p4) = parts.next() else { continue };
                let x: i32 = p0.trim().parse().unwrap_or(0);
                let t: f64 = p2.trim().parse().unwrap_or(0.0);
                let obj_type: i32 = p3.trim().parse().unwrap_or(1);
                let is_ln = (obj_type & 128) != 0;
                let end_t = if is_ln {
                    parts
                        .next()
                        .and_then(|p5| p5.split(':').next())
                        .and_then(|s| s.trim().parse::<f64>().ok())
                        .unwrap_or(t)
                } else {
                    t
                };
                raw_objects.push((x, t / rate, obj_type, end_t.max(t) / rate));
            }
            _ => {}
        }
    }

    if mode != 3 {
        bail!("chart is not osu!mania (Mode={mode})");
    }
    let keys = keys_f.round() as u8;
    if keys != 4 && keys != 7 {
        bail!("only 4K and 7K mania charts are supported (got {keys}K)");
    }

    let mut notes: Vec<Note> = raw_objects
        .into_iter()
        .map(|(x, t, obj_type, end_t)| {
            let col = ((x as f64 * keys as f64) / 512.0)
                .floor()
                .clamp(0.0, (keys - 1) as f64) as usize;
            let is_ln = (obj_type & 128) != 0 && end_t > t + 1.0;
            Note {
                col,
                time_ms: t,
                end_ms: if is_ln { end_t } else { t },
                is_ln,
            }
        })
        .collect();

    notes.sort_by(|a, b| {
        a.time_ms
            .total_cmp(&b.time_ms)
            .then_with(|| a.col.cmp(&b.col))
    });

    if notes.len() < 16 {
        bail!("chart has too few notes ({})", notes.len());
    }

    let first_t = notes.first().unwrap().time_ms;
    let last_t = notes
        .iter()
        .map(|n| n.end_ms)
        .fold(first_t, f64::max);
    let drain_sec = ((last_t - first_t) / 1000.0).max(1.0);
    let ln_count = notes.iter().filter(|n| n.is_ln).count();
    let ln_ratio = ln_count as f64 / notes.len() as f64;
    let avg_nps = notes.len() as f64 / drain_sec;

    // Group simultaneous notes into rows (within 5ms)
    let mut rows: Vec<(f64, Vec<usize>, usize)> = Vec::new(); // (time_ms, cols, ln_in_row)
    for n in &notes {
        if let Some(last) = rows.last_mut() {
            if (n.time_ms - last.0).abs() <= 5.0 {
                if !last.1.contains(&n.col) {
                    last.1.push(n.col);
                    if n.is_ln {
                        last.2 += 1;
                    }
                }
                continue;
            }
        }
        rows.push((n.time_ms, vec![n.col], usize::from(n.is_ln)));
    }

    let n_bins = (drain_sec.ceil() as usize).max(1);
    let mut bin_notes = vec![0usize; n_bins];
    let mut bin_ln = vec![0usize; n_bins];
    let mut bin_jack = vec![0usize; n_bins];
    let mut bin_chord = vec![0usize; n_bins];
    let mut bin_tech = vec![0.0f64; n_bins];
    let mut bin_strain = vec![0.0f64; n_bins];

    let mut col_last_t = vec![-1e9f64; keys as usize];
    let mut col_strain = vec![0.0f64; keys as usize];
    let mut hand_strain = [0.0f64; 2];
    let mut prev_row_t = first_t - 200.0;
    let mut prev_gap: f64 = 150.0;
    let mut prev_mask: u32 = 0;

    let mut acc_stream = 0.0;
    let mut acc_chordstream = 0.0;
    let mut acc_jack = 0.0;
    let mut acc_tech = 0.0;
    let mut acc_ln = 0.0;

    for (t, cols, ln_in_row) in &rows {
        let bin = (((*t - first_t) / 1000.0).floor() as usize).min(n_bins - 1);
        let gap_ms = (*t - prev_row_t).max(18.0);
        let gap_s = gap_ms / 1000.0;

        // Exponential decay of hand & column strain
        let decay = (-gap_s / 0.38).exp();
        for s in &mut col_strain {
            *s *= decay;
        }
        hand_strain[0] *= (-gap_s / 0.55).exp();
        hand_strain[1] *= (-gap_s / 0.55).exp();

        let mut mask: u32 = 0;
        let mut jack_hits = 0usize;
        let mut row_strain = 0.0;

        for &c in cols {
            mask |= 1 << c;
            let col_gap_s = ((*t - col_last_t[c]).max(25.0)) / 1000.0;
            let is_jack = col_gap_s < 0.24;
            if is_jack {
                jack_hits += 1;
            }
            let jack_boost = if is_jack {
                1.0 + (0.22 / col_gap_s).powf(1.35) * 0.75
            } else {
                1.0
            };
            col_strain[c] += (0.55 / col_gap_s.powf(0.85)) * jack_boost;
            let hand = hand_of(keys, c);
            hand_strain[hand] += 0.45 / gap_s.powf(0.75);
            row_strain += col_strain[c];
            col_last_t[c] = *t;
        }

        let chord_size = cols.len();
        let ln_boost = 1.0 + (*ln_in_row as f64 / chord_size.max(1) as f64) * 0.42;
        let total_row_effort =
            (row_strain / (chord_size as f64).sqrt() + 0.35 * (hand_strain[0] + hand_strain[1]))
                * ln_boost;

        bin_notes[bin] += chord_size;
        bin_ln[bin] += *ln_in_row;
        bin_jack[bin] += jack_hits;
        if chord_size >= 2 {
            bin_chord[bin] += 1;
        }

        // Rhythm irregularity & awkward overlap (tech signal)
        let ratio = (gap_ms / prev_gap.max(18.0)).max(prev_gap / gap_ms);
        let rhythm_irreg = if ratio > 1.25 && ratio < 4.5 && gap_ms < 260.0 {
            (ratio - 1.2).min(2.0) * 0.65
        } else {
            0.0
        };
        let overlap = (mask & prev_mask).count_ones() as f64;
        let tech_effort = rhythm_irreg + if overlap > 0.0 && chord_size >= 2 { 0.35 } else { 0.0 };
        bin_tech[bin] += tech_effort;
        bin_strain[bin] = bin_strain[bin].max(total_row_effort);

        // Accumulate skillset weights
        if chord_size == 1 && jack_hits == 0 {
            acc_stream += total_row_effort;
        } else if chord_size >= 2 && jack_hits == 0 {
            acc_chordstream += total_row_effort * (1.0 + 0.15 * chord_size as f64);
        }
        if jack_hits > 0 {
            acc_jack += total_row_effort * (1.0 + 0.35 * jack_hits as f64);
        }
        acc_tech += tech_effort * (1.0 + total_row_effort * 0.15);
        if *ln_in_row > 0 {
            acc_ln += total_row_effort * 1.35 * (*ln_in_row as f64 / chord_size as f64);
        }

        prev_gap = gap_ms;
        prev_row_t = *t;
        prev_mask = mask;
    }

    // Build 1s skill timeline + aggregate overall difficulty (top-weighted percentile + stamina tail)
    let mut timeline = Vec::with_capacity(n_bins);
    let mut sorted_strains: Vec<f64> = Vec::with_capacity(n_bins);
    let mut peak_nps = 0.0f64;

    for b in 0..n_bins {
        let nps = bin_notes[b] as f64;
        peak_nps = peak_nps.max(nps);
        let ln_share = if bin_notes[b] > 0 {
            bin_ln[b] as f64 / bin_notes[b] as f64
        } else {
            0.0
        };
        let jack_share = if bin_notes[b] > 0 {
            bin_jack[b] as f64 / bin_notes[b] as f64
        } else {
            0.0
        };
        let dominant = if ln_share >= 0.35 {
            "LN"
        } else if jack_share >= 0.32 {
            "Jack"
        } else if bin_tech[b] >= 3.5 {
            "Tech"
        } else if bin_chord[b] as f64 >= (nps * 0.35).max(3.0) {
            "Chordstream"
        } else {
            "Stream"
        };
        sorted_strains.push(bin_strain[b]);
        timeline.push(SkillBin {
            sec: b,
            nps,
            strain: (bin_strain[b] * 100.0).round() / 100.0,
            dominant: dominant.to_string(),
            ln_share: (ln_share * 100.0).round() / 100.0,
            jack_share: (jack_share * 100.0).round() / 100.0,
        });
    }

    sorted_strains.sort_by(|a, b| b.total_cmp(a));
    // Weighted top strain (similar to osu!/ManiaScope decaying peak aggregation)
    let mut weighted = 0.0;
    let mut w_sum = 0.0;
    for (i, &s) in sorted_strains.iter().enumerate() {
        let w = 0.92f64.powi(i as i32);
        weighted += s * w;
        w_sum += w;
    }
    let core_strain = if w_sum > 0.0 { weighted / w_sum } else { 0.0 };

    // Stamina factor: how well high strain sustains past 30s
    let active_bins = sorted_strains.iter().filter(|&&s| s > core_strain * 0.65).count();
    let stamina_score = (active_bins as f64 / 45.0).clamp(0.0, 2.5) * core_strain * 0.25;
    let estimated_stars = precomputed_stars
        .filter(|s| s.is_finite() && *s > 0.0)
        .map(|s| (s * 100.0).round() / 100.0)
        .or_else(|| calculate_lazer_stars(text, rate).ok())
        .unwrap_or_else(|| {
            let key_factor = if keys == 7 { 1.12 } else { 1.0 };
            let od_factor = 1.0 + (od - 8.0) * 0.025;
            let fallback = (core_strain.powf(0.62) * 0.56 * key_factor * od_factor)
                + (drain_sec / 180.0).ln_1p() * 0.15;
            (fallback.clamp(0.4, 13.5) * 100.0).round() / 100.0
        });

    let skills = SkillVector {
        stream: acc_stream,
        chordstream: acc_chordstream,
        jack: acc_jack,
        tech: acc_tech,
        ln: acc_ln,
        stamina: stamina_score * 25.0,
    }
    .normalized();

    let dominant_skill = skills.dominant_label().to_string();
    let initial_rating = star_to_rating(estimated_stars);

    Ok(ChartAnalysis {
        keys,
        od,
        title,
        artist,
        version,
        creator,
        bpm: (base_bpm * 10.0).round() / 10.0,
        drain_sec: (drain_sec * 10.0).round() / 10.0,
        note_count: notes.len(),
        ln_count,
        ln_ratio: (ln_ratio * 1000.0).round() / 1000.0,
        avg_nps: (avg_nps * 100.0).round() / 100.0,
        peak_nps,
        estimated_stars: (estimated_stars * 100.0).round() / 100.0,
        initial_rating: initial_rating.round(),
        skills,
        dominant_skill,
        timeline,
        notes,
    })
}

pub fn hand_of(keys: u8, col: usize) -> usize {
    if keys == 4 {
        if col < 2 { 0 } else { 1 }
    } else {
        // 7K: 0,1,2 left; 3 thumb (split bias left); 4,5,6 right
        if col <= 3 { 0 } else { 1 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_4k_chart() -> String {
        let mut s = String::from(
            "osu file format v14\n[General]\nMode: 3\n[Metadata]\nTitle:Test Stream\nArtist:Demo\nCreator:Mapper\nVersion:4K Hard\n[Difficulty]\nCircleSize:4\nOverallDifficulty:8\n[TimingPoints]\n0,333.33,4,1,0,100,1,0\n[HitObjects]\n",
        );
        let xs = [64, 192, 320, 448];
        for i in 0..80 {
            let x = xs[i % 4];
            let t = 1000 + i * 85;
            s.push_str(&format!("{x},192,{t},1,0,0:0:0:0:\n"));
        }
        s
    }

    #[test]
    fn parses_4k_and_scales_with_rate() {
        let chart = sample_4k_chart();
        let nm = parse_and_analyze_osu(&chart, 1.0).unwrap();
        let dt = parse_and_analyze_osu(&chart, 1.3).unwrap();
        assert_eq!(nm.keys, 4);
        assert_eq!(nm.note_count, 80);
        assert!(dt.estimated_stars > nm.estimated_stars);
        assert!(dt.avg_nps > nm.avg_nps);
    }

    #[test]
    fn batch_lazer_stars_matches_single_and_is_monotonic() {
        let mut chart = String::from(
            "osu file format v14\n[General]\nMode: 3\n[Metadata]\nTitle:Test Stream\nArtist:Demo\nCreator:Mapper\nVersion:4K Hard\n[Difficulty]\nCircleSize:4\nOverallDifficulty:8\n[TimingPoints]\n0,333.33,4,1,0,100,1,0\n[HitObjects]\n",
        );
        let xs = [64, 192, 320, 448];
        for i in 0..600 {
            let x = xs[i % 4];
            let t = 1000 + i * 100;
            chart.push_str(&format!("{x},192,{t},1,0,0:0:0:0:\n"));
        }
        let rates = [0.85, 0.9, 1.0, 1.1, 1.2, 1.3];
        let batch = calculate_lazer_stars_batch(&chart, &rates).unwrap();
        assert_eq!(batch.len(), rates.len());
        for w in batch.windows(2) {
            assert!(
                w[1].1 > w[0].1,
                "expected stars at {}x ({}) > {}x ({})",
                w[1].0,
                w[1].1,
                w[0].0,
                w[0].1
            );
        }
        for &(rate, stars) in &batch {
            let single = calculate_lazer_stars(&chart, rate).unwrap();
            assert!((single - stars).abs() < 1e-9);
        }
    }
}
