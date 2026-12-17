use crate::state::AppState;
use anyhow::{anyhow, Result};
use osupvm_core::db::{MapRow, MatchRow, UserLadderRow};
use rand::Rng;
use std::sync::Arc;

pub const MATCH_TIMEOUT_SECS: i64 = 10 * 60; // 10 minutes
const BLACKLIST_LAST_N_MAPSETS: i64 = 10;

pub struct QueueParams {
    pub keys: u8,
    pub mode: String, // "RANKED" | "PRACTICE"
    pub skill_focus: Option<String>,
    pub target_acc: f64,
    pub rating_offset: f64,
}

pub async fn matchmake(state: &Arc<AppState>, user_id: i64, params: QueueParams) -> Result<(MatchRow, MapRow)> {
    let (match_row, map) = {
        let db = state.db.lock().map_err(|_| anyhow!("db lock poisoned"))?;

        // Return existing active match if still within timeout
        if let Some(ongoing) = db.get_ongoing_match(user_id)? {
            if let Some(map) = db.get_map(ongoing.beatmap_id, ongoing.rate)? {
                return Ok((ongoing, map));
            }
        }

        let ladder: UserLadderRow = db
            .get_user_ladder(user_id, params.keys)?
            .ok_or_else(|| anyhow!("user ladder not found"))?;

        let excluded = db.recent_mapset_ids(user_id, BLACKLIST_LAST_N_MAPSETS)?;

        // Resolve "Weakest" skill focus automatically from player's skillset vector
        let resolved_skill: Option<String> = match params.skill_focus.as_deref() {
            Some(s) if s.eq_ignore_ascii_case("Weakest") => {
                let pairs = [
                    ("Stream", ladder.skills.stream),
                    ("Chordstream", ladder.skills.chordstream),
                    ("Jack", ladder.skills.jack),
                    ("Tech", ladder.skills.tech),
                    ("LN", ladder.skills.ln),
                    ("Stamina", ladder.skills.stamina),
                ];
                pairs
                    .iter()
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(name, _)| (*name).to_string())
            }
            Some(s) if !s.is_empty() && !s.eq_ignore_ascii_case("All") => Some(s.to_string()),
            _ => None,
        };

        let target_rating = (ladder.rating + params.rating_offset).clamp(500.0, 2800.0);
        // Low-rated players in Ranked start on comfortable 1.0x charts before ramping custom rates
        let only_base_rate = params.mode == "RANKED" && ladder.rating < 1100.0;

        let mut window = 95.0;
        let mut picked: Option<MapRow> = None;

        for attempt in 0..14 {
            let use_excluded = if attempt < 8 { excluded.as_slice() } else { &[] };
            let use_skill = if attempt < 10 {
                resolved_skill.as_deref()
            } else {
                None
            };
            let use_base_only = only_base_rate && attempt < 4;

            let candidates = db.find_candidate_maps(
                params.keys,
                (target_rating - window).max(500.0),
                target_rating + window,
                use_skill,
                use_excluded,
                use_base_only,
            )?;

            if !candidates.is_empty() {
                let mut rng = rand::thread_rng();
                let idx = rng.gen_range(0..candidates.len());
                picked = Some(candidates[idx].clone());
                break;
            }
            window += 120.0;
        }

        let map = picked.ok_or_else(|| {
            anyhow!(
                "No {}K maps available in the database yet. Seed maps with osupvm-indexer.",
                params.keys
            )
        })?;

        let match_row = db.create_match(
            user_id,
            map.beatmap_id,
            map.rate,
            params.keys,
            &params.mode,
            resolved_skill.as_deref(),
            params.target_acc,
            ladder.rating,
        )?;
        (match_row, map)
    };
    state.sync_match(match_row.match_id).await;

    Ok((match_row, map))
}
