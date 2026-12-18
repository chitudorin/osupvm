use crate::state::AppState;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use osupvm_core::db::{MapRow, MatchRow};
use osupvm_core::glicko2::{
    accuracy_to_outcome, enforce_rate_monotonicity_with_seed, expected_win_prob, update_rating,
    update_skill_profile, GlickoRating, MatchOutcome, RATING_FLOOR,
};
use osupvm_core::mods::validate_lazer_mods;
use osupvm_core::osu_parser::parse_and_analyze_osu;
use osupvm_core::replay::{simulate_demo_analysis, ReplayAnalysis};
use serde::Serialize;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize)]
pub struct SubmissionResult {
    pub success: bool,
    pub message: String,
    pub match_row: Option<MatchRow>,
    pub map: Option<MapRow>,
    pub rating_delta: Option<f64>,
    pub new_rating: Option<f64>,
    pub analysis: Option<ReplayAnalysis>,
}

/// Apply Glicko-2+ continuous accuracy update, skillset vector update, and monotonic rate propagation.
pub async fn settle_match(
    state: &Arc<AppState>,
    match_id: i64,
    result_kind: &str, // "WIN" | "LOSS" | "RESIGN" | "TIMEOUT"
    score_id: Option<i64>,
    accuracy_pct: Option<f64>,
    played_rate: Option<f64>,
    passed: bool,
    has_replay: bool,
) -> Result<SubmissionResult> {
    let (user_id, beatmap_id, finished_match, updated_map, rating_delta, new_rating, target_acc) = {
        let db = state.db.lock().map_err(|_| anyhow!("db lock poisoned"))?;
        let m = db
            .get_match(match_id)?
            .ok_or_else(|| anyhow!("match {match_id} not found"))?;
        if m.result != "ONGOING" {
            let map = db.get_map(m.beatmap_id, m.rate)?;
            return Ok(SubmissionResult {
                success: false,
                message: format!("Match already finished ({})", m.result),
                match_row: Some(m),
                map,
                rating_delta: None,
                new_rating: None,
                analysis: None,
            });
        }

        let map = db
            .get_map(m.beatmap_id, m.rate)?
            .ok_or_else(|| anyhow!("map missing"))?;
        let ladder = db
            .get_user_ladder(m.user_id, m.keys)?
            .ok_or_else(|| anyhow!("user ladder missing"))?;

        let is_win = result_kind == "WIN";
        let mut rating_delta = None;
        let mut new_rating = Some(ladder.rating);

        if m.mode == "RANKED" {
            let user_g = GlickoRating {
                rating: ladder.rating,
                rd: ladder.rd,
                sigma: ladder.sigma,
            };
            let map_g = GlickoRating {
                rating: map.rating,
                rd: map.rd,
                sigma: map.sigma,
            };

            let continuous_score = match accuracy_pct {
                Some(acc) => accuracy_to_outcome(acc, m.target_acc, passed),
                None => 0.0, // resign or timeout
            };

            let skill_bonus = (ladder.skills.dot(&map.skills) * 0.25).clamp(-60.0, 60.0);
            let expected = expected_win_prob(user_g, map_g, skill_bonus);

            let updated_user = update_rating(
                user_g,
                &[MatchOutcome {
                    opponent: map_g,
                    score: continuous_score,
                }],
                state.config.glicko_tau,
            );
            let updated_skills = update_skill_profile(
                ladder.skills,
                map.skills,
                continuous_score,
                expected,
                45.0,
            );

            db.update_user_ladder(m.user_id, m.keys, updated_user, is_win, updated_skills)?;

            // Update played rate, one-sided siblings, damped whole-beatmap shift, and seed-aware monotonicity
            let all_rates = db.get_map_rates(m.beatmap_id)?;
            let propagated = propagate_map_rates(
                &all_rates,
                m.rate,
                user_g,
                continuous_score,
                is_win,
                state.config.glicko_tau,
            );
            for (rate, g, map_won) in propagated {
                db.update_map_rating(m.beatmap_id, rate, g, map_won)?;
            }

            rating_delta = Some(((updated_user.rating - ladder.rating) * 10.0).round() / 10.0);
            new_rating = Some((updated_user.rating * 10.0).round() / 10.0);
        }

        db.finish_match(
            m.match_id,
            result_kind,
            score_id,
            accuracy_pct,
            played_rate,
            new_rating,
        )?;

        if let Some(sid) = score_id {
            if has_replay {
                let _ = db.enqueue_replay(m.match_id, sid, m.beatmap_id, played_rate.unwrap_or(m.rate));
            }
        }

        let finished_match = db.get_match(m.match_id)?;
        let updated_map = db.get_map(m.beatmap_id, m.rate)?;
        (m.user_id, m.beatmap_id, finished_match, updated_map, rating_delta, new_rating, m.target_acc)
    };

    state.refresh_leaderboards();
    tokio::join!(
        state.sync_user(user_id),
        state.sync_map(beatmap_id),
        state.sync_match(match_id)
    );

    let msg = match (result_kind, accuracy_pct) {
        ("WIN", Some(acc)) => format!("Verified {acc:.2}% lazer score — Victory!"),
        ("LOSS", Some(acc)) => format!("Submitted {acc:.2}% lazer score (needed {target_acc:.2}%)."),
        ("RESIGN", _) => "Match resigned.".into(),
        ("TIMEOUT", _) => "Match timed out.".into(),
        _ => "Match settled.".into(),
    };

    Ok(SubmissionResult {
        success: true,
        message: msg,
        match_row: finished_match,
        map: updated_map,
        rating_delta,
        new_rating,
        analysis: None,
    })
}

/// Poll osu! API v2 for a matching osu!lazer score set after the match started.
pub async fn verify_and_submit(
    state: &Arc<AppState>,
    user_id: i64,
    demo_accuracy: Option<f64>,
    demo_passed: Option<bool>,
) -> Result<SubmissionResult> {
    let ongoing = {
        let db = state.db.lock().map_err(|_| anyhow!("db lock poisoned"))?;
        db.get_ongoing_match(user_id)?
    };
    let Some(m) = ongoing else {
        return Ok(SubmissionResult {
            success: false,
            message: "No active match to submit.".into(),
            match_row: None,
            map: None,
            rating_delta: None,
            new_rating: None,
            analysis: None,
        });
    };

    // DEV_MODE simulation path when osu! OAuth keys aren't configured
    if state.config.dev_mode && (!state.config.oauth_configured() || demo_accuracy.is_some()) {
        let acc = demo_accuracy.unwrap_or(96.42).clamp(50.0, 100.0);
        let passed = demo_passed.unwrap_or(true);
        let outcome = if passed && acc >= m.target_acc {
            "WIN"
        } else {
            "LOSS"
        };
        let mut res = settle_match(
            state,
            m.match_id,
            outcome,
            Some(900_000_000 + m.match_id),
            Some(acc),
            Some(m.rate),
            passed,
            false,
        )
        .await?;
        // Generate instant demo UR + per-column + section diagnosis so the UI can be inspected live
        if let Some(ref map) = res.map {
            let synthetic_osu = build_synthetic_osu(map);
            if let Ok(chart) = parse_and_analyze_osu(&synthetic_osu, 1.0) {
                let diag = simulate_demo_analysis(&chart, acc, (m.match_id as u64) * 31 + 7);
                if let Ok(db) = state.db.lock() {
                    let _ = db.save_replay_analysis(m.match_id, Some(900_000_000 + m.match_id), &diag);
                }
                state.sync_match(m.match_id).await;
                res.analysis = Some(diag);
                if let Some(ref mut mr) = res.match_row {
                    mr.has_analysis = true;
                }
            }
        }
        return Ok(res);
    }

    // Real osu! API v2 verification
    let scores = state.osu.get_recent_mania_scores(user_id).await?;
    let started_at: DateTime<Utc> = DateTime::parse_from_rfc3339(&m.created_at)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now() - chrono::Duration::minutes(10));

    let recent_after: Vec<_> = scores
        .into_iter()
        .filter(|s| {
            DateTime::parse_from_rfc3339(&s.ended_at)
                .map(|t| t.with_timezone(&Utc) >= started_at)
                .unwrap_or(false)
        })
        .collect();

    if recent_after.is_empty() {
        return Ok(SubmissionResult {
            success: false,
            message: "No new osu!lazer scores found yet. Finish the map in osu!lazer and try again.".into(),
            match_row: Some(m),
            map: None,
            rating_delta: None,
            new_rating: None,
            analysis: None,
        });
    }

    let on_map: Vec<_> = recent_after
        .into_iter()
        .filter(|s| s.beatmap_id == m.beatmap_id)
        .collect();

    if on_map.is_empty() {
        return Ok(SubmissionResult {
            success: false,
            message: "Found recent scores, but none on the assigned beatmap.".into(),
            match_row: Some(m),
            map: None,
            rating_delta: None,
            new_rating: None,
            analysis: None,
        });
    }

    let mut last_rejection = String::from("Invalid mods or rate.");
    let mut valid_scores = Vec::new();
    for s in on_map {
        // Strict lazer-only check: reject legacy stable scores even if CL mod omitted
        if s.legacy_score_id.is_some() && !s.has_replay {
            last_rejection = "Score appears to be from osu!stable — osuPvM is strictly osu!lazer.".into();
            continue;
        }
        let v = validate_lazer_mods(&s.mods, m.rate);
        if v.valid {
            valid_scores.push((s, v.rate));
        } else if let Some(reason) = v.reason {
            last_rejection = reason;
        }
    }

    if valid_scores.is_empty() {
        return Ok(SubmissionResult {
            success: false,
            message: last_rejection,
            match_row: Some(m),
            map: None,
            rating_delta: None,
            new_rating: None,
            analysis: None,
        });
    }

    // Prefer the highest accuracy valid score played since match start
    valid_scores.sort_by(|a, b| b.0.accuracy.total_cmp(&a.0.accuracy));
    let (best, played_rate) = &valid_scores[0];
    let acc_pct = (best.accuracy * 10_000.0).round() / 100.0;

    if best.passed && acc_pct >= m.target_acc {
        return settle_match(
            state,
            m.match_id,
            "WIN",
            Some(best.id),
            Some(acc_pct),
            Some(*played_rate),
            true,
            best.has_replay,
        )
        .await;
    }

    // Found a passing score below threshold — let them retry until they resign or timeout,
    // OR report exact accuracy so they know how close they were!
    Ok(SubmissionResult {
        success: false,
        message: format!(
            "Found a {acc_pct:.2}% lazer score on this map, below the {:.2}% target. Retry or resign!",
            m.target_acc
        ),
        match_row: Some(m),
        map: None,
        rating_delta: None,
        new_rating: None,
        analysis: None,
    })
}

fn build_synthetic_osu(map: &MapRow) -> String {
    let mut s = format!(
        "osu file format v14\n[General]\nMode: 3\n[Metadata]\nTitle:{}\nArtist:{}\nCreator:{}\nVersion:{}\n[Difficulty]\nCircleSize:{}\nOverallDifficulty:{}\n[TimingPoints]\n0,{:.2},4,1,0,100,1,0\n[HitObjects]\n",
        map.title,
        map.artist,
        map.creator,
        map.version,
        map.keys,
        map.od,
        60_000.0 / map.bpm.max(60.0)
    );
    let keys = map.keys as usize;
    let total_notes = ((map.length_sec.min(120.0)) * (map.stars * 2.2)).clamp(120.0, 900.0) as usize;
    let step_ms = ((map.length_sec.min(120.0) * 1000.0) / total_notes as f64).max(65.0);
    for i in 0..total_notes {
        let col = if map.dominant_skill == "Jack" && i % 3 == 0 {
            (i / 3) % keys
        } else {
            (i * 3 + (i / 8)) % keys
        };
        let x = ((col as f64 + 0.5) * 512.0 / keys as f64).round() as i32;
        let t = (1000.0 + i as f64 * step_ms).round() as i64;
        let is_ln = ((i % 100) as f64 / 100.0) < map.ln_ratio;
        if is_ln {
            let end_t = t + 240;
            s.push_str(&format!("{x},192,{t},128,0,{end_t}:0:0:0:0:\n"));
        } else {
            s.push_str(&format!("{x},192,{t},1,0,0:0:0:0:\n"));
        }
    }
    s
}

pub fn propagate_map_rates(
    all_rates: &[MapRow],
    played_rate: f64,
    user_g: GlickoRating,
    continuous_score: f64,
    is_win: bool,
    tau: f64,
) -> Vec<(f64, GlickoRating, Option<bool>)> {
    let map_score = 1.0 - continuous_score;
    let played_delta = all_rates
        .iter()
        .find(|rm| (rm.rate - played_rate).abs() < 0.005)
        .map(|rm| {
            let rm_g = GlickoRating {
                rating: rm.rating,
                rd: rm.rd,
                sigma: rm.sigma,
            };
            let next_rm = update_rating(
                rm_g,
                &[MatchOutcome {
                    opponent: user_g,
                    score: map_score,
                }],
                tau,
            );
            next_rm.rating - rm.rating
        })
        .unwrap_or(0.0);

    let mut updated_pairs: Vec<(f64, f64, f64, GlickoRating, Option<bool>)> =
        Vec::with_capacity(all_rates.len());
    for rm in all_rates {
        let rm_g = GlickoRating {
            rating: rm.rating,
            rd: rm.rd,
            sigma: rm.sigma,
        };
        let is_exact = (rm.rate - played_rate).abs() < 0.005;
        let should_propagate = if is_win {
            rm.rate <= played_rate + 0.005
        } else {
            rm.rate >= played_rate - 0.005
        };
        if should_propagate {
            let next_rm = update_rating(
                rm_g,
                &[MatchOutcome {
                    opponent: user_g,
                    score: map_score,
                }],
                tau,
            );
            let map_won_inc = if is_exact { Some(!is_win) } else { None };
            updated_pairs.push((
                rm.rate,
                next_rm.rating,
                rm.seed_rating,
                next_rm,
                map_won_inc,
            ));
        } else {
            let dist = (rm.rate - played_rate).abs();
            let damping = 0.45 * (-dist / 0.25).exp() / (1.0 + rm.matches_played as f64);
            let mut shifted = rm_g;
            shifted.rating = (rm.rating + played_delta * damping).clamp(RATING_FLOOR, 2850.0);
            updated_pairs.push((rm.rate, shifted.rating, rm.seed_rating, shifted, None));
        }
    }

    let mut mono: Vec<(f64, f64, f64)> = updated_pairs
        .iter()
        .map(|(r, v, s, _, _)| (*r, *v, *s))
        .collect();
    enforce_rate_monotonicity_with_seed(&mut mono);

    updated_pairs
        .into_iter()
        .enumerate()
        .map(|(i, (rate, _, _, mut g, map_won))| {
            g.rating = mono[i].1;
            (rate, g, map_won)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use osupvm_core::db::Db;

    #[test]
    fn win_shifts_adjacent_rates_and_preserves_seed_monotonicity() {
        let mut db = Db::open_in_memory().unwrap();
        db.seed_demo_catalog().unwrap();
        let before = db.get_map_rates(1840595).unwrap();
        let user_g = GlickoRating {
            rating: 1350.0,
            rd: 120.0,
            sigma: 0.06,
        };
        let after = propagate_map_rates(&before, 1.0, user_g, 0.90, true, 0.5);
        assert_eq!(after.len(), before.len());

        // Played rate (1.0x) and sibling rate (1.1x) should both drop when beaten decisively, with 1.1x staying > 1.0x
        let b10 = before.iter().find(|r| (r.rate - 1.0).abs() < 0.01).unwrap().rating;
        let b11 = before.iter().find(|r| (r.rate - 1.1).abs() < 0.01).unwrap().rating;
        let a10 = after.iter().find(|r| (r.0 - 1.0).abs() < 0.01).unwrap().1.rating;
        let a11 = after.iter().find(|r| (r.0 - 1.1).abs() < 0.01).unwrap().1.rating;

        assert!(a10 < b10, "expected 1.0x rating drop after player win");
        assert!(a11 < b11, "expected damped shift on 1.1x sibling after 1.0x player win");
        for w in after.windows(2) {
            assert!(w[1].1.rating > w[0].1.rating, "monotonicity violated: {:?}", w);
        }
    }
}
