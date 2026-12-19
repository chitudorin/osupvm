use crate::osu_api::OsuLazerScore;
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
use std::time::Duration;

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
        ("LOSS", Some(acc)) => format!("Settled with {acc:.2}% lazer score (needed {target_acc:.2}%)."),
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

#[derive(Debug, Clone, PartialEq)]
pub struct ValidAttempt {
    pub score_id: i64,
    pub accuracy_pct: f64,
    pub played_rate: f64,
    pub passed: bool,
    pub has_replay: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AttemptLookup {
    Found(ValidAttempt),
    NoRecentScores,
    NoneOnAssignedMap,
    Rejected(String),
}

pub fn select_best_valid_attempt(
    scores: &[OsuLazerScore],
    beatmap_id: i64,
    target_rate: f64,
    started_at: DateTime<Utc>,
) -> AttemptLookup {
    let recent_after: Vec<&OsuLazerScore> = scores
        .iter()
        .filter(|s| {
            DateTime::parse_from_rfc3339(&s.ended_at)
                .map(|t| t.with_timezone(&Utc) >= started_at)
                .unwrap_or(false)
        })
        .collect();

    if recent_after.is_empty() {
        return AttemptLookup::NoRecentScores;
    }

    let on_map: Vec<&OsuLazerScore> = recent_after
        .into_iter()
        .filter(|s| s.beatmap_id == beatmap_id)
        .collect();

    if on_map.is_empty() {
        return AttemptLookup::NoneOnAssignedMap;
    }

    let mut last_rejection = String::from("Invalid mods or rate.");
    let mut valid_scores: Vec<(&OsuLazerScore, f64)> = Vec::new();
    for s in on_map {
        // Strict lazer-only check: reject legacy stable scores even if CL mod omitted
        if s.legacy_score_id.is_some() && !s.has_replay {
            last_rejection =
                "Score appears to be from osu!stable — osuPvM is strictly osu!lazer.".into();
            continue;
        }
        let v = validate_lazer_mods(&s.mods, target_rate);
        if v.valid {
            valid_scores.push((s, v.rate));
        } else if let Some(reason) = v.reason {
            last_rejection = reason;
        }
    }

    if valid_scores.is_empty() {
        return AttemptLookup::Rejected(last_rejection);
    }

    // Prefer passing scores, then highest accuracy played since match start
    valid_scores.sort_by(|a, b| {
        b.0.passed
            .cmp(&a.0.passed)
            .then_with(|| b.0.accuracy.total_cmp(&a.0.accuracy))
    });
    let (best, played_rate) = valid_scores[0];
    let acc_pct = (best.accuracy * 10_000.0).round() / 100.0;

    AttemptLookup::Found(ValidAttempt {
        score_id: best.id,
        accuracy_pct: acc_pct,
        played_rate,
        passed: best.passed,
        has_replay: best.has_replay,
    })
}

fn cached_ongoing_attempt(m: &MatchRow) -> Option<ValidAttempt> {
    match (m.score_id, m.accuracy) {
        (Some(score_id), Some(accuracy_pct)) => Some(ValidAttempt {
            score_id,
            accuracy_pct,
            played_rate: m.played_rate.unwrap_or(m.rate),
            passed: true,
            has_replay: true,
        }),
        _ => None,
    }
}

pub fn pick_best_passing_attempt(
    api_attempt: Option<ValidAttempt>,
    cached_attempt: Option<ValidAttempt>,
) -> Option<ValidAttempt> {
    let api = api_attempt.filter(|a| a.passed);
    let cached = cached_attempt.filter(|a| a.passed);
    match (api, cached) {
        (Some(a), Some(c)) => {
            if a.accuracy_pct >= c.accuracy_pct {
                Some(a)
            } else {
                Some(c)
            }
        }
        (Some(a), None) => Some(a),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    }
}

fn parse_match_started_at(created_at: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(created_at)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now() - chrono::Duration::minutes(10))
}

/// Settle a match on resign or timeout, checking osu! API v2 (plus any cached best attempt)
/// so a valid passing run below target accuracy still gets continuous near-miss Elo softening
/// and replay UR analysis (and a passing run >= target_acc on timeout still gets credited as WIN).
pub async fn settle_abandon(
    state: &Arc<AppState>,
    match_id: i64,
    fallback_kind: &str, // "RESIGN" | "TIMEOUT"
) -> Result<SubmissionResult> {
    let m = {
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
        m
    };

    let cached = cached_ongoing_attempt(&m);
    let api_attempt = if state.config.oauth_configured() {
        match tokio::time::timeout(
            Duration::from_secs(6),
            state.osu.get_recent_mania_scores(m.user_id),
        )
        .await
        {
            Ok(Ok(scores)) => {
                let started_at = parse_match_started_at(&m.created_at);
                match select_best_valid_attempt(&scores, m.beatmap_id, m.rate, started_at) {
                    AttemptLookup::Found(attempt) => Some(attempt),
                    _ => None,
                }
            }
            Ok(Err(e)) => {
                tracing::warn!(
                    "osu! recent score lookup failed during {fallback_kind} for match {}: {e}",
                    m.match_id
                );
                None
            }
            Err(_) => {
                tracing::warn!(
                    "osu! recent score lookup timed out during {fallback_kind} for match {}",
                    m.match_id
                );
                None
            }
        }
    } else {
        None
    };

    if let Some(attempt) = pick_best_passing_attempt(api_attempt, cached) {
        let result_kind = if attempt.accuracy_pct >= m.target_acc {
            "WIN"
        } else {
            "LOSS"
        };
        return settle_match(
            state,
            m.match_id,
            result_kind,
            Some(attempt.score_id),
            Some(attempt.accuracy_pct),
            Some(attempt.played_rate),
            true,
            attempt.has_replay,
        )
        .await;
    }

    settle_match(state, m.match_id, fallback_kind, None, None, None, false, false).await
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
    let started_at = parse_match_started_at(&m.created_at);

    let best = match select_best_valid_attempt(&scores, m.beatmap_id, m.rate, started_at) {
        AttemptLookup::Found(attempt) => attempt,
        AttemptLookup::NoRecentScores => {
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
        AttemptLookup::NoneOnAssignedMap => {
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
        AttemptLookup::Rejected(reason) => {
            return Ok(SubmissionResult {
                success: false,
                message: reason,
                match_row: Some(m),
                map: None,
                rating_delta: None,
                new_rating: None,
                analysis: None,
            });
        }
    };

    if best.passed && best.accuracy_pct >= m.target_acc {
        return settle_match(
            state,
            m.match_id,
            "WIN",
            Some(best.score_id),
            Some(best.accuracy_pct),
            Some(best.played_rate),
            true,
            best.has_replay,
        )
        .await;
    }

    if !best.passed {
        return Ok(SubmissionResult {
            success: false,
            message: format!(
                "Found a failed score on this map — pass with {:.2}%+ to win, or resign.",
                m.target_acc
            ),
            match_row: Some(m),
            map: None,
            rating_delta: None,
            new_rating: None,
            analysis: None,
        });
    }

    // Found a passing score below threshold — record best attempt so resign/timeout applies
    // continuous near-miss Elo softening, while still letting the player retry for >= target_acc.
    let (updated_match, changed) = {
        let db = state.db.lock().map_err(|_| anyhow!("db lock poisoned"))?;
        let changed = db.record_ongoing_attempt(
            m.match_id,
            best.score_id,
            best.accuracy_pct,
            best.played_rate,
        )?;
        let updated = db.get_match(m.match_id)?.unwrap_or(m);
        (updated, changed)
    };
    if changed {
        state.sync_match(updated_match.match_id).await;
    }
    let best_acc = updated_match.accuracy.unwrap_or(best.accuracy_pct);

    Ok(SubmissionResult {
        success: false,
        message: format!(
            "Found a {:.2}% lazer score (below the {:.2}% target). Retry for {:.2}%+, or resign to settle with your best {:.2}% attempt!",
            best.accuracy_pct, updated_match.target_acc, updated_match.target_acc, best_acc
        ),
        match_row: Some(updated_match),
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
    use crate::osu_api::OsuApiClient;
    use crate::state::{AppConfig, LeaderboardCache};
    use osupvm_core::db::Db;
    use osupvm_core::mods::LazerMod;
    use std::sync::{Mutex, RwLock};

    fn test_state() -> Arc<AppState> {
        let mut db = Db::open_in_memory().unwrap();
        db.seed_demo_catalog().unwrap();
        let config = AppConfig {
            host: "127.0.0.1".into(),
            port: 8080,
            public_url: "http://localhost:8080".into(),
            db_path: ":memory:".into(),
            charts_dir: "/tmp".into(),
            web_dir: "./web".into(),
            osu_client_id: String::new(),
            osu_client_secret: String::new(),
            osu_callback_url: "http://localhost:8080/api/auth/callback".into(),
            session_secret: "test".into(),
            admin_token: String::new(),
            glicko_tau: 0.5,
            dev_mode: false,
        };
        Arc::new(AppState {
            config,
            db: Mutex::new(db),
            cache: RwLock::new(LeaderboardCache::default()),
            osu: OsuApiClient::new(String::new(), String::new(), String::new()),
            firestore: None,
        })
    }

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

    #[test]
    fn select_best_valid_attempt_prefers_highest_passing_lazer_score() {
        let started_at = DateTime::parse_from_rfc3339("2026-12-19T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let scores = vec![
            // Older than match start -> ignored
            OsuLazerScore {
                id: 1,
                beatmap_id: 1840595,
                accuracy: 0.98,
                passed: true,
                has_replay: true,
                ended_at: "2026-12-19T11:59:00Z".into(),
                mods: vec![],
                legacy_score_id: None,
            },
            // Disallowed EZ mod -> rejected
            OsuLazerScore {
                id: 2,
                beatmap_id: 1840595,
                accuracy: 0.97,
                passed: true,
                has_replay: true,
                ended_at: "2026-12-19T12:02:00Z".into(),
                mods: vec![LazerMod {
                    acronym: "EZ".into(),
                    settings: None,
                }],
                legacy_score_id: None,
            },
            // Failed score with higher acc -> ranked below passing score
            OsuLazerScore {
                id: 3,
                beatmap_id: 1840595,
                accuracy: 0.96,
                passed: false,
                has_replay: false,
                ended_at: "2026-12-19T12:03:00Z".into(),
                mods: vec![],
                legacy_score_id: None,
            },
            // Valid passing near-miss 94.42%
            OsuLazerScore {
                id: 4,
                beatmap_id: 1840595,
                accuracy: 0.9442,
                passed: true,
                has_replay: true,
                ended_at: "2026-12-19T12:04:00Z".into(),
                mods: vec![],
                legacy_score_id: None,
            },
            // Lower valid passing attempt 92.10%
            OsuLazerScore {
                id: 5,
                beatmap_id: 1840595,
                accuracy: 0.9210,
                passed: true,
                has_replay: true,
                ended_at: "2026-12-19T12:05:00Z".into(),
                mods: vec![],
                legacy_score_id: None,
            },
        ];

        let lookup = select_best_valid_attempt(&scores, 1840595, 1.0, started_at);
        match lookup {
            AttemptLookup::Found(a) => {
                assert_eq!(a.score_id, 4);
                assert!((a.accuracy_pct - 94.42).abs() < 1e-6);
                assert!(a.passed);
                assert!(a.has_replay);
            }
            other => panic!("expected Found, got {other:?}"),
        }
    }

    #[test]
    fn pick_best_passing_attempt_merges_api_and_cached() {
        let cached = ValidAttempt {
            score_id: 10,
            accuracy_pct: 94.42,
            played_rate: 1.0,
            passed: true,
            has_replay: true,
        };
        let lower_api = ValidAttempt {
            score_id: 11,
            accuracy_pct: 93.10,
            played_rate: 1.0,
            passed: true,
            has_replay: true,
        };
        let higher_api = ValidAttempt {
            score_id: 12,
            accuracy_pct: 95.15,
            played_rate: 1.0,
            passed: true,
            has_replay: false,
        };

        assert_eq!(
            pick_best_passing_attempt(Some(lower_api), Some(cached.clone()))
                .unwrap()
                .score_id,
            10
        );
        assert_eq!(
            pick_best_passing_attempt(Some(higher_api), Some(cached))
                .unwrap()
                .score_id,
            12
        );
    }

    #[tokio::test]
    async fn settle_abandon_applies_near_miss_elo_reduction_on_resign() {
        let state_near = test_state();
        let state_blank = test_state();

        let (m_near_id, m_blank_id) = {
            let db1 = state_near.db.lock().unwrap();
            let map = db1.get_map(1840595, 1.0).unwrap().unwrap();
            db1.upsert_user(101, "fakebrin", "", "RO", map.rating, 1400.0)
                .unwrap();
            let m = db1
                .create_match(101, 1840595, 1.0, 4, "RANKED", None, 95.0, map.rating)
                .unwrap();
            // Simulate a 94.42% passing attempt recorded during the match, plus a worse 91.50% retry that shouldn't overwrite it
            assert!(db1.record_ongoing_attempt(m.match_id, 555_001, 94.42, 1.0).unwrap());
            assert!(!db1.record_ongoing_attempt(m.match_id, 555_002, 91.50, 1.0).unwrap());

            let db2 = state_blank.db.lock().unwrap();
            db2.upsert_user(102, "blankresign", "", "RO", map.rating, 1400.0)
                .unwrap();
            let m2 = db2
                .create_match(102, 1840595, 1.0, 4, "RANKED", None, 95.0, map.rating)
                .unwrap();
            (m.match_id, m2.match_id)
        };

        let res_near = settle_abandon(&state_near, m_near_id, "RESIGN").await.unwrap();
        let res_blank = settle_abandon(&state_blank, m_blank_id, "RESIGN").await.unwrap();

        let mr_near = res_near.match_row.unwrap();
        let mr_blank = res_blank.match_row.unwrap();
        assert_eq!(mr_near.result, "LOSS");
        assert_eq!(mr_near.score_id, Some(555_001));
        assert!((mr_near.accuracy.unwrap() - 94.42).abs() < 1e-6);

        assert_eq!(mr_blank.result, "RESIGN");
        assert_eq!(mr_blank.accuracy, None);

        let delta_near = res_near.rating_delta.unwrap();
        let delta_blank = res_blank.rating_delta.unwrap();
        assert!(delta_near < 0.0 && delta_blank < 0.0);
        // 94.42% near-miss should lose roughly half as much Elo as a blank 0.0 resign
        assert!(
            delta_near.abs() < delta_blank.abs() * 0.65,
            "expected near-miss loss ({delta_near}) to be much smaller than blank resign ({delta_blank})"
        );
    }

    #[tokio::test]
    async fn settle_abandon_credits_win_on_timeout_if_target_met() {
        let state = test_state();
        let match_id = {
            let db = state.db.lock().unwrap();
            let map = db.get_map(1840595, 1.0).unwrap().unwrap();
            db.upsert_user(201, "latewin", "", "RO", map.rating, 1400.0)
                .unwrap();
            let m = db
                .create_match(201, 1840595, 1.0, 4, "RANKED", None, 95.0, map.rating)
                .unwrap();
            db.record_ongoing_attempt(m.match_id, 777_001, 95.35, 1.0).unwrap();
            m.match_id
        };

        let res = settle_abandon(&state, match_id, "TIMEOUT").await.unwrap();
        let mr = res.match_row.unwrap();
        assert_eq!(mr.result, "WIN");
        assert!(res.rating_delta.unwrap() > 0.0);
    }
}
