use crate::osu_parser::{hand_of, ChartAnalysis};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::io::Cursor;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JudgementCounts {
    pub max: usize,
    pub great: usize,
    pub ok: usize,
    pub meh: usize,
    pub bad: usize,
    pub miss: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnDiag {
    pub col: usize,
    pub hand: String,
    pub hits: usize,
    pub misses: usize,
    pub ur: f64,
    pub mean_offset_ms: f64,
    pub accuracy: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandDiag {
    pub left_ur: f64,
    pub right_ur: f64,
    pub left_acc: f64,
    pub right_acc: f64,
    pub left_misses: usize,
    pub right_misses: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LnDiag {
    pub total_lns: usize,
    pub release_ur: f64,
    pub release_mean_offset_ms: f64,
    pub early_release_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeakSection {
    pub start_sec: usize,
    pub end_sec: usize,
    pub pattern: String,
    pub accuracy: f64,
    pub ur: f64,
    pub mean_offset_ms: f64,
    pub misses: usize,
    pub note_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayAnalysis {
    pub unstable_rate: f64,
    pub mean_offset_ms: f64,
    pub early_ratio: f64,
    pub late_ratio: f64,
    pub simulated_accuracy: f64,
    pub ma_ratio: f64,
    pub judgements: JudgementCounts,
    pub columns: Vec<ColumnDiag>,
    pub hands: HandDiag,
    pub ln: Option<LnDiag>,
    pub weak_sections: Vec<WeakSection>,
    /// 25 histogram bins spanning [-100ms, +100ms] (8ms per bin) for browser visualization.
    pub histogram: Vec<usize>,
    pub insights: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct KeyEvent {
    pub time_ms: f64,
    pub col: usize,
    pub pressed: bool,
}

/// Parse an osu!lazer `.osr` binary replay and extract mania column press/release events (scaled by `rate`).
pub fn parse_osr_events(osr_bytes: &[u8], keys: u8, rate: f64) -> Result<Vec<KeyEvent>> {
    let mut pos = 0usize;
    let read_u8 = |p: &mut usize| -> Result<u8> {
        if *p + 1 > osr_bytes.len() {
            bail!("unexpected EOF reading u8");
        }
        let v = osr_bytes[*p];
        *p += 1;
        Ok(v)
    };
    let read_u16 = |p: &mut usize| -> Result<u16> {
        if *p + 2 > osr_bytes.len() {
            bail!("unexpected EOF reading u16");
        }
        let v = u16::from_le_bytes([osr_bytes[*p], osr_bytes[*p + 1]]);
        *p += 2;
        Ok(v)
    };
    let read_u32 = |p: &mut usize| -> Result<u32> {
        if *p + 4 > osr_bytes.len() {
            bail!("unexpected EOF reading u32");
        }
        let v = u32::from_le_bytes(osr_bytes[*p..*p + 4].try_into()?);
        *p += 4;
        Ok(v)
    };
    let read_u64 = |p: &mut usize| -> Result<u64> {
        if *p + 8 > osr_bytes.len() {
            bail!("unexpected EOF reading u64");
        }
        let v = u64::from_le_bytes(osr_bytes[*p..*p + 8].try_into()?);
        *p += 8;
        Ok(v)
    };
    let read_string = |p: &mut usize| -> Result<String> {
        let marker = read_u8(p)?;
        if marker == 0x00 {
            return Ok(String::new());
        }
        if marker != 0x0b {
            bail!("invalid OSR string marker 0x{marker:02x}");
        }
        let mut len: usize = 0;
        let mut shift = 0u32;
        loop {
            let b = read_u8(p)?;
            len |= ((b & 0x7f) as usize) << shift;
            if (b & 0x80) == 0 {
                break;
            }
            shift += 7;
            if shift > 28 {
                bail!("OSR string length overflow");
            }
        }
        if *p + len > osr_bytes.len() {
            bail!("unexpected EOF reading OSR string");
        }
        let s = String::from_utf8_lossy(&osr_bytes[*p..*p + len]).into_owned();
        *p += len;
        Ok(s)
    };

    let mode = read_u8(&mut pos)?;
    if mode != 3 {
        bail!("replay is not osu!mania (mode={mode})");
    }
    let _version = read_u32(&mut pos)?;
    let _beatmap_md5 = read_string(&mut pos)?;
    let _player = read_string(&mut pos)?;
    let _replay_md5 = read_string(&mut pos)?;
    // Judgements (300, 100, 50, Geki/MAX, Katu/200, Miss)
    for _ in 0..6 {
        let _ = read_u16(&mut pos)?;
    }
    let _total_score = read_u32(&mut pos)?;
    let _max_combo = read_u16(&mut pos)?;
    let _perfect = read_u8(&mut pos)?;
    let _mods = read_u32(&mut pos)?;
    let _life_bar = read_string(&mut pos)?;
    let _timestamp = read_u64(&mut pos)?;

    let lzma_len = read_u32(&mut pos)? as usize;
    if pos + lzma_len > osr_bytes.len() {
        bail!("OSR LZMA payload truncated");
    }
    let compressed = &osr_bytes[pos..pos + lzma_len];
    let mut decompressed = Vec::new();
    lzma_rs::lzma_decompress(&mut Cursor::new(compressed), &mut decompressed)
        .map_err(|e| anyhow!("LZMA decompress failed: {e}"))?;

    let frames_str = String::from_utf8_lossy(&decompressed);
    let mut t_ms = 0.0f64;
    let mut prev_mask: u32 = 0;
    let mut events = Vec::new();

    for token in frames_str.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let mut parts = token.split('|');
        let Some(w_str) = parts.next() else { continue };
        let Some(x_str) = parts.next() else { continue };
        let w: i64 = match w_str.parse() {
            Ok(v) => v,
            Err(_) => continue,
        };
        if w == -12345 {
            continue; // RNG seed marker
        }
        t_ms += w as f64;
        // In osu!mania replays, column bitmask is stored in the `x` field
        let mask: u32 = x_str.parse::<f64>().unwrap_or(0.0).round().max(0.0) as u32;
        let changed = mask ^ prev_mask;
        if changed != 0 {
            for col in 0..(keys as usize) {
                if (changed & (1 << col)) != 0 {
                    events.push(KeyEvent {
                        time_ms: t_ms / rate,
                        col,
                        pressed: (mask & (1 << col)) != 0,
                    });
                }
            }
        }
        prev_mask = mask;
    }

    Ok(events)
}

/// osu!lazer mania hit windows (in real-time ms, already scaled by playback rate).
struct HitWindows {
    max: f64,
    great: f64,
    ok: f64,
    meh: f64,
    bad: f64,
    miss: f64,
}

impl HitWindows {
    fn lazer_for_od(od: f64, rate: f64) -> Self {
        // osu!lazer mania timing windows scaled to real-time playback speed
        let inv = 1.0 / rate.max(0.5);
        Self {
            max: (22.4 - 0.6 * od).clamp(13.0, 22.4) * inv,
            great: (64.0 - 3.0 * od).max(16.0) * inv,
            ok: (97.0 - 3.0 * od).max(30.0) * inv,
            meh: (127.0 - 3.0 * od).max(45.0) * inv,
            bad: (151.0 - 3.0 * od).max(60.0) * inv,
            miss: (188.0 - 3.0 * od).max(80.0) * inv,
        }
    }
}

/// Simulate osu!lazer mania judgements from parsed `KeyEvent`s against a `ChartAnalysis`
/// and produce UR, early/late offset, per-column/hand stats, LN tail errors, and coaching insights.
pub fn analyze_replay_events(chart: &ChartAnalysis, events: &[KeyEvent], rate: f64) -> ReplayAnalysis {
    let keys = chart.keys as usize;
    let hw = HitWindows::lazer_for_od(chart.od, rate);

    // Organize press and release timestamps per column
    let mut presses: Vec<Vec<f64>> = vec![Vec::new(); keys];
    let mut releases: Vec<Vec<f64>> = vec![Vec::new(); keys];
    for ev in events {
        if ev.col < keys {
            if ev.pressed {
                presses[ev.col].push(ev.time_ms);
            } else {
                releases[ev.col].push(ev.time_ms);
            }
        }
    }

    let mut press_idx = vec![0usize; keys];
    let mut rel_idx = vec![0usize; keys];

    let mut judgements = JudgementCounts {
        max: 0,
        great: 0,
        ok: 0,
        meh: 0,
        bad: 0,
        miss: 0,
    };

    let mut all_errors: Vec<f64> = Vec::with_capacity(chart.notes.len());
    let mut col_errors: Vec<Vec<f64>> = vec![Vec::new(); keys];
    let mut col_misses = vec![0usize; keys];
    let mut col_acc_num = vec![0.0f64; keys];
    let mut col_acc_den = vec![0.0f64; keys];
    let mut ln_release_errors: Vec<f64> = Vec::new();
    let mut histogram = vec![0usize; 25];

    // 10-second windows for section failure diagnosis
    let first_t = chart.notes.first().map(|n| n.time_ms).unwrap_or(0.0);
    let n_windows = ((chart.drain_sec / 10.0).ceil() as usize).max(1);
    let mut win_errors: Vec<Vec<f64>> = vec![Vec::new(); n_windows];
    let mut win_misses = vec![0usize; n_windows];
    let mut win_acc_num = vec![0.0f64; n_windows];
    let mut win_acc_den = vec![0.0f64; n_windows];

    let mut record_judgement = |err_opt: Option<f64>, col: usize, note_t: f64, is_release: bool| {
        let w_idx = (((note_t - first_t) / 10_000.0).floor() as usize).min(n_windows - 1);
        col_acc_den[col] += 305.0;
        win_acc_den[w_idx] += 305.0;

        let Some(err) = err_opt else {
            judgements.miss += 1;
            col_misses[col] += 1;
            win_misses[w_idx] += 1;
            return;
        };

        let a = err.abs();
        // Lazer LN release windows are slightly more lenient (~1.5x)
        let mult = if is_release { 1.5 } else { 1.0 };
        let weight = if a <= hw.max * mult {
            judgements.max += 1;
            305.0
        } else if a <= hw.great * mult {
            judgements.great += 1;
            300.0
        } else if a <= hw.ok * mult {
            judgements.ok += 1;
            200.0
        } else if a <= hw.meh * mult {
            judgements.meh += 1;
            100.0
        } else if a <= hw.bad * mult {
            judgements.bad += 1;
            50.0
        } else {
            judgements.miss += 1;
            col_misses[col] += 1;
            win_misses[w_idx] += 1;
            return;
        };

        col_acc_num[col] += weight;
        win_acc_num[w_idx] += weight;
        all_errors.push(err);
        col_errors[col].push(err);
        win_errors[w_idx].push(err);
        if is_release {
            ln_release_errors.push(err);
        }

        // Histogram bin in [-100ms, +100ms]
        let bin = (((err + 100.0) / 8.0).floor() as isize).clamp(0, 24) as usize;
        histogram[bin] += 1;
    };

    for note in &chart.notes {
        let c = note.col;
        let ps = &presses[c];
        // Advance past presses earlier than the miss window
        while press_idx[c] < ps.len() && ps[press_idx[c]] < note.time_ms - hw.miss {
            press_idx[c] += 1;
        }
        let head_err = if press_idx[c] < ps.len() && ps[press_idx[c]] <= note.time_ms + hw.miss {
            let err = ps[press_idx[c]] - note.time_ms;
            press_idx[c] += 1;
            Some(err)
        } else {
            None
        };
        record_judgement(head_err, c, note.time_ms, false);

        if note.is_ln {
            if head_err.is_some() {
                let rs = &releases[c];
                let rel_win = hw.miss * 1.5;
                while rel_idx[c] < rs.len() && rs[rel_idx[c]] < note.end_ms - rel_win {
                    rel_idx[c] += 1;
                }
                let rel_err = if rel_idx[c] < rs.len() && rs[rel_idx[c]] <= note.end_ms + rel_win {
                    let err = rs[rel_idx[c]] - note.end_ms;
                    rel_idx[c] += 1;
                    Some(err)
                } else {
                    None
                };
                record_judgement(rel_err, c, note.end_ms, true);
            } else {
                // Missed LN head also drops tail
                record_judgement(None, c, note.end_ms, true);
            }
        }
    }

    let (ur, mean_off) = ur_and_mean(&all_errors);
    let early_count = all_errors.iter().filter(|&&e| e < -2.0).count();
    let late_count = all_errors.iter().filter(|&&e| e > 2.0).count();
    let hit_total = all_errors.len().max(1) as f64;
    let early_ratio = (early_count as f64 / hit_total * 100.0).round() / 100.0;
    let late_ratio = (late_count as f64 / hit_total * 100.0).round() / 100.0;

    let total_num: f64 = col_acc_num.iter().sum();
    let total_den: f64 = col_acc_den.iter().sum();
    let simulated_accuracy = if total_den > 0.0 {
        ((total_num / total_den) * 10_000.0).round() / 100.0
    } else {
        0.0
    };
    let ma_ratio = if judgements.great > 0 {
        ((judgements.max as f64 / judgements.great as f64) * 100.0).round() / 100.0
    } else {
        judgements.max as f64
    };

    let mut columns = Vec::with_capacity(keys);
    let mut left_errs = Vec::new();
    let mut right_errs = Vec::new();
    let mut left_num = 0.0;
    let mut left_den = 0.0;
    let mut right_num = 0.0;
    let mut right_den = 0.0;
    let mut left_misses = 0usize;
    let mut right_misses = 0usize;

    for c in 0..keys {
        let (c_ur, c_off) = ur_and_mean(&col_errors[c]);
        let c_acc = if col_acc_den[c] > 0.0 {
            ((col_acc_num[c] / col_acc_den[c]) * 10_000.0).round() / 100.0
        } else {
            100.0
        };
        let is_left = hand_of(chart.keys, c) == 0;
        if is_left {
            left_errs.extend_from_slice(&col_errors[c]);
            left_num += col_acc_num[c];
            left_den += col_acc_den[c];
            left_misses += col_misses[c];
        } else {
            right_errs.extend_from_slice(&col_errors[c]);
            right_num += col_acc_num[c];
            right_den += col_acc_den[c];
            right_misses += col_misses[c];
        }
        columns.push(ColumnDiag {
            col: c + 1,
            hand: if is_left { "Left".into() } else { "Right".into() },
            hits: col_errors[c].len(),
            misses: col_misses[c],
            ur: c_ur,
            mean_offset_ms: c_off,
            accuracy: c_acc,
        });
    }

    let (left_ur, _) = ur_and_mean(&left_errs);
    let (right_ur, _) = ur_and_mean(&right_errs);
    let hands = HandDiag {
        left_ur,
        right_ur,
        left_acc: if left_den > 0.0 {
            ((left_num / left_den) * 10_000.0).round() / 100.0
        } else {
            100.0
        },
        right_acc: if right_den > 0.0 {
            ((right_num / right_den) * 10_000.0).round() / 100.0
        } else {
            100.0
        },
        left_misses,
        right_misses,
    };

    let ln = if chart.ln_count >= 10 && !ln_release_errors.is_empty() {
        let (rel_ur, rel_off) = ur_and_mean(&ln_release_errors);
        let early_rel = ln_release_errors.iter().filter(|&&e| e < -5.0).count();
        Some(LnDiag {
            total_lns: chart.ln_count,
            release_ur: rel_ur,
            release_mean_offset_ms: rel_off,
            early_release_pct: ((early_rel as f64 / ln_release_errors.len() as f64) * 1000.0)
                .round()
                / 10.0,
        })
    } else {
        None
    };

    // Identify top 3 weakest 10s sections aligned with chart skill timeline
    let mut sections: Vec<WeakSection> = (0..n_windows)
        .filter(|&w| win_acc_den[w] >= 305.0 * 15.0)
        .map(|w| {
            let acc = ((win_acc_num[w] / win_acc_den[w]) * 10_000.0).round() / 100.0;
            let (w_ur, w_off) = ur_and_mean(&win_errors[w]);
            let start_sec = w * 10;
            let end_sec = ((w + 1) * 10).min(chart.drain_sec.ceil() as usize);
            let pattern = dominant_pattern_in_range(chart, start_sec, end_sec);
            WeakSection {
                start_sec,
                end_sec,
                pattern,
                accuracy: acc,
                ur: w_ur,
                mean_offset_ms: w_off,
                misses: win_misses[w],
                note_count: (win_acc_den[w] / 305.0).round() as usize,
            }
        })
        .collect();
    sections.sort_by(|a, b| a.accuracy.total_cmp(&b.accuracy));
    sections.truncate(3);

    // Plain-English coaching insights
    let mut insights = Vec::new();
    if mean_off.abs() >= 7.5 {
        let dir = if mean_off > 0.0 { "late" } else { "early" };
        insights.push(format!(
            "Timing bias: averaging {mean_off:+.1} ms ({dir}). Consider adjusting your universal/local audio offset."
        ));
    } else {
        insights.push(format!(
            "Well-centered timing ({mean_off:+.1} ms mean offset, {ur:.1} UR)."
        ));
    }

    if (hands.left_ur - hands.right_ur).abs() >= 18.0 {
        let weaker = if hands.left_ur > hands.right_ur {
            "Left"
        } else {
            "Right"
        };
        insights.push(format!(
            "Hand imbalance: {weaker} hand was noticeably less stable (Left {0:.1} UR / {1:.1}% vs Right {2:.1} UR / {3:.1}%).",
            hands.left_ur, hands.left_acc, hands.right_ur, hands.right_acc
        ));
    }

    if let Some(worst_col) = columns.iter().min_by(|a, b| a.accuracy.total_cmp(&b.accuracy)) {
        if worst_col.accuracy + 1.5 < simulated_accuracy {
            insights.push(format!(
                "Weakest lane: Column {} ({} hand) dropped to {:.2}% acc with {} misses ({:.1} UR).",
                worst_col.col, worst_col.hand, worst_col.accuracy, worst_col.misses, worst_col.ur
            ));
        }
    }

    if let Some(ref ln_d) = ln {
        if ln_d.release_mean_offset_ms <= -10.0 {
            insights.push(format!(
                "LN releases: releasing {:.1} ms early on average ({:.0}% early releases) — try holding tails slightly longer.",
                ln_d.release_mean_offset_ms.abs(),
                ln_d.early_release_pct
            ));
        } else if ln_d.release_mean_offset_ms >= 10.0 {
            insights.push(format!(
                "LN releases: releasing {:.1} ms late on average ({:.1} release UR).",
                ln_d.release_mean_offset_ms, ln_d.release_ur
            ));
        }
    }

    if let Some(worst) = sections.first() {
        let cue = if worst.mean_offset_ms < -8.0 {
            "hitting early (rushing/mashing)"
        } else if worst.mean_offset_ms > 8.0 {
            "hitting late (falling behind)"
        } else {
            "high spread / misreads"
        };
        insights.push(format!(
            "Hardest section {}–{} ({}): {:.2}% acc, {:.1} UR, {} misses — {}.",
            fmt_sec(worst.start_sec),
            fmt_sec(worst.end_sec),
            worst.pattern,
            worst.accuracy,
            worst.ur,
            worst.misses,
            cue
        ));
    }

    ReplayAnalysis {
        unstable_rate: ur,
        mean_offset_ms: mean_off,
        early_ratio,
        late_ratio,
        simulated_accuracy,
        ma_ratio,
        judgements,
        columns,
        hands,
        ln,
        weak_sections: sections,
        histogram,
        insights,
    }
}

/// Generate a realistic synthetic replay analysis for local `DEV_MODE` demo runs.
pub fn simulate_demo_analysis(chart: &ChartAnalysis, target_acc: f64, seed: u64) -> ReplayAnalysis {
    let mut events = Vec::with_capacity(chart.notes.len() * 2);
    let mut s = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let mut next_unit = || -> f64 {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((s >> 11) as f64) / ((1u64 << 53) as f64)
    };
    let spread = ((100.0 - target_acc).max(0.8) * 6.5).clamp(7.0, 38.0);
    let bias = (next_unit() - 0.45) * 16.0;
    let weak_col = (seed as usize) % (chart.keys as usize);

    for n in &chart.notes {
        // Box-Muller approximate normal jitter
        let u1 = next_unit().max(1e-6);
        let u2 = next_unit();
        let z = (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos();
        let col_mult = if n.col == weak_col { 1.45 } else { 1.0 };
        let miss_p = ((100.0 - target_acc) / 420.0 * col_mult).clamp(0.001, 0.08);
        if next_unit() > miss_p {
            let err = z * spread * col_mult + bias;
            events.push(KeyEvent {
                time_ms: n.time_ms + err,
                col: n.col,
                pressed: true,
            });
            let rel_err = if n.is_ln {
                z * spread * 1.2 - 12.0
            } else {
                35.0
            };
            events.push(KeyEvent {
                time_ms: n.end_ms + rel_err,
                col: n.col,
                pressed: false,
            });
        }
    }
    events.sort_by(|a, b| a.time_ms.total_cmp(&b.time_ms));
    analyze_replay_events(chart, &events, 1.0)
}

fn ur_and_mean(errors: &[f64]) -> (f64, f64) {
    if errors.is_empty() {
        return (0.0, 0.0);
    }
    let n = errors.len() as f64;
    let mean = errors.iter().sum::<f64>() / n;
    let var = errors.iter().map(|e| (e - mean) * (e - mean)).sum::<f64>() / n;
    let ur = (var.sqrt() * 10.0 * 10.0).round() / 10.0;
    let mean_r = (mean * 10.0).round() / 10.0;
    (ur, mean_r)
}

fn dominant_pattern_in_range(chart: &ChartAnalysis, start_sec: usize, end_sec: usize) -> String {
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for b in chart
        .timeline
        .iter()
        .filter(|b| b.sec >= start_sec && b.sec < end_sec)
    {
        *counts.entry(b.dominant.as_str()).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by_key(|(_, c)| *c)
        .map(|(k, _)| k.to_string())
        .unwrap_or_else(|| chart.dominant_skill.clone())
}

fn fmt_sec(sec: usize) -> String {
    format!("{}:{:02}", sec / 60, sec % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osu_parser::parse_and_analyze_osu;

    #[test]
    fn simulates_ur_and_insights_accurately() {
        let mut osu = String::from(
            "osu file format v14\n[General]\nMode: 3\n[Metadata]\nTitle:UR Test\nArtist:Demo\nCreator:Dev\nVersion:4K\n[Difficulty]\nCircleSize:4\nOverallDifficulty:8\n[TimingPoints]\n0,300,4,1,0,100,1,0\n[HitObjects]\n",
        );
        let xs = [64, 192, 320, 448];
        for i in 0..60 {
            let t = 1000 + i * 100;
            osu.push_str(&format!("{},192,{},1,0,0:0:0:0:\n", xs[i % 4], t));
        }
        let chart = parse_and_analyze_osu(&osu, 1.0).unwrap();
        // Simulate player hitting consistently +12ms late
        let events: Vec<KeyEvent> = chart
            .notes
            .iter()
            .flat_map(|n| {
                [
                    KeyEvent {
                        time_ms: n.time_ms + 12.0,
                        col: n.col,
                        pressed: true,
                    },
                    KeyEvent {
                        time_ms: n.time_ms + 45.0,
                        col: n.col,
                        pressed: false,
                    },
                ]
            })
            .collect();
        let diag = analyze_replay_events(&chart, &events, 1.0);
        assert!((diag.mean_offset_ms - 12.0).abs() < 0.2);
        assert!(diag.unstable_rate < 1.0);
        assert!(diag.simulated_accuracy > 99.0);
        assert!(diag.insights.iter().any(|s| s.contains("late")));
    }
}
