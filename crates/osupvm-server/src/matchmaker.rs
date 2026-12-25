use crate::state::AppState;
use anyhow::{anyhow, Result};
use osupvm_core::db::{MapRow, MatchRow, UserLadderRow};
use ring::rand::{SecureRandom, SystemRandom};
use std::sync::Arc;

pub const MATCH_TIMEOUT_SECS: i64 = 10 * 60; // 10 minutes
const BLACKLIST_LAST_N_MAPSETS: i64 = 10;

pub struct QueueParams {
    pub keys: u8,
    pub mode: String, // "RANKED" | "PRACTICE"
    pub skill_focus: Option<String>,
    pub target_acc: f64,
    pub rating_offset: f64,
    pub pp_mode: bool,
}

fn random_index(len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let mut buf = [0u8; 8];
    let rng = SystemRandom::new();
    let val = if rng.fill(&mut buf).is_ok() {
        u64::from_le_bytes(buf)
    } else {
        osupvm_core::time::unix_now_secs() as u64
    };
    (val as usize) % len
}

pub async fn matchmake(
    state: &Arc<AppState>,
    user_id: i64,
    params: QueueParams,
) -> Result<(MatchRow, MapRow)> {
    let (match_row, map) = {
        let mut db = state.db.write().map_err(|_| anyhow!("db lock poisoned"))?;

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

        let resolved_skill: Option<String> = match params.skill_focus.as_deref() {
            Some(s) if !s.is_empty() && !s.eq_ignore_ascii_case("All") => Some(s.to_string()),
            _ => None,
        };

        let target_rating = (ladder.rating + params.rating_offset).clamp(500.0, 2800.0);
        let strict_pp = params.mode == "PRACTICE" && params.pp_mode;
        // Low-rated players in Ranked start on comfortable 1.0x charts before ramping custom rates
        let only_base_rate = strict_pp || (params.mode == "RANKED" && ladder.rating < 1100.0);

        let mut window = 95.0;
        let mut picked: Option<MapRow> = None;

        for attempt in 0..14 {
            let use_excluded = if attempt < 8 {
                excluded.as_slice()
            } else {
                &[]
            };
            let use_skill = if attempt < 10 {
                resolved_skill.as_deref()
            } else {
                None
            };
            let use_base_only = if strict_pp {
                true
            } else {
                only_base_rate && attempt < 4
            };
            let use_exclude_loved = strict_pp;

            let candidates = db.find_candidate_maps(
                params.keys,
                target_rating - window,
                target_rating + window,
                use_skill,
                use_excluded,
                use_base_only,
                use_exclude_loved,
            )?;

            if !candidates.is_empty() {
                let idx = random_index(candidates.len());
                picked = Some(candidates[idx].clone());
                break;
            }
            window += 120.0;
        }

        let map = picked.ok_or_else(|| {
            if strict_pp {
                anyhow!(
                    "No pp-eligible 1.0x Ranked {}K maps found in the database yet.",
                    params.keys
                )
            } else {
                anyhow!(
                    "No {}K maps available in the database yet. Seed maps with osupvm-indexer.",
                    params.keys
                )
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osu_api::OsuApiClient;
    use crate::state::{AppConfig, LeaderboardCache};
    use osupvm_core::db::Db;
    use osupvm_core::glicko2::target_acc_to_rating_offset;
    use std::sync::RwLock;

    fn test_state() -> Arc<AppState> {
        let mut db = Db::open_in_memory().unwrap();
        db.seed_demo_catalog().unwrap();
        let config = AppConfig {
            host: "127.0.0.1".into(),
            port: 8080,
            public_url: "http://localhost:8080".into(),
            db_path: ":memory:".into(),
            persist_local_db: false,
            osu_client_id: String::new(),
            osu_client_secret: String::new(),
            osu_callback_url: "http://localhost:8080/api/auth/callback".into(),
            session_secret: "test".into(),
            admin_token: String::new(),
            glicko_tau: 0.5,
            dev_mode: true,
        };
        Arc::new(AppState {
            config,
            db: RwLock::new(db),
            cache: RwLock::new(LeaderboardCache::default()),
            osu: OsuApiClient::new(String::new(), String::new(), String::new()),
            firestore: None,
        })
    }

    #[tokio::test]
    async fn practice_high_target_acc_picks_lower_rated_map() {
        let state = test_state();
        {
            let mut db = state.db.write().unwrap();
            db.upsert_user(10, "AccTester", "", "RO", 1500.0, 1500.0)
                .unwrap();
        }
        let (_m98, map98) = matchmake(
            &state,
            10,
            QueueParams {
                keys: 4,
                mode: "PRACTICE".into(),
                skill_focus: Some("All".into()),
                target_acc: 98.0,
                rating_offset: target_acc_to_rating_offset(98.0),
                pp_mode: false,
            },
        )
        .await
        .unwrap();

        let state2 = test_state();
        {
            let mut db = state2.db.write().unwrap();
            db.upsert_user(11, "BaseTester", "", "RO", 1500.0, 1500.0)
                .unwrap();
        }
        let (_m95, map95) = matchmake(
            &state2,
            11,
            QueueParams {
                keys: 4,
                mode: "PRACTICE".into(),
                skill_focus: Some("All".into()),
                target_acc: 95.0,
                rating_offset: target_acc_to_rating_offset(95.0),
                pp_mode: false,
            },
        )
        .await
        .unwrap();

        assert!(
            map98.rating < map95.rating - 150.0,
            "expected 98% practice map ({}) to be significantly lower than 95% ({})",
            map98.rating,
            map95.rating
        );
    }

    #[tokio::test]
    async fn practice_explicit_skill_focus_selects_matching_skill() {
        let state = test_state();
        {
            let mut db = state.db.write().unwrap();
            db.upsert_user(20, "JackTester", "", "RO", 1450.0, 1450.0)
                .unwrap();
        }
        let (m, map) = matchmake(
            &state,
            20,
            QueueParams {
                keys: 4,
                mode: "PRACTICE".into(),
                skill_focus: Some("Jack".into()),
                target_acc: 95.0,
                rating_offset: target_acc_to_rating_offset(95.0),
                pp_mode: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(m.skill_focus.as_deref(), Some("Jack"));
        assert_eq!(map.dominant_skill, "Jack");
    }

    #[tokio::test]
    async fn ranked_matchmake_picks_near_player_rating_in_dense_catalog() {
        use osupvm_core::db::MapImportItem;
        use osupvm_core::glicko2::SkillVector;

        let mut db = Db::open_in_memory().unwrap();
        let mut items = Vec::with_capacity(603);
        let mut id = 3_000_000i64;
        for r in 1500..=1700 {
            for _ in 0..3 {
                items.push(MapImportItem {
                    beatmap_id: id,
                    beatmapset_id: id,
                    rate: 1.0,
                    keys: 4,
                    artist: "Artist".into(),
                    title: format!("Dense {id}"),
                    version: "4K".into(),
                    creator: "Mapper".into(),
                    od: 8.0,
                    bpm: 180.0,
                    length_sec: 120.0,
                    ln_ratio: 0.1,
                    stars: 4.0,
                    initial_rating: r as f64,
                    initial_rd: Some(120.0),
                    seed_rating: Some(r as f64),
                    dominant_skill: "Stream".into(),
                    skills: SkillVector::default(),
                    seed_source: "test".into(),
                    is_loved: false,
                });
                id += 1;
            }
        }
        db.upsert_maps(&items).unwrap();
        db.upsert_user(30, "DenseTester", "", "RO", 1600.0, 1600.0)
            .unwrap();

        let config = AppConfig {
            host: "127.0.0.1".into(),
            port: 8080,
            public_url: "http://localhost:8080".into(),
            db_path: ":memory:".into(),
            persist_local_db: false,
            osu_client_id: String::new(),
            osu_client_secret: String::new(),
            osu_callback_url: "http://localhost:8080/api/auth/callback".into(),
            session_secret: "test".into(),
            admin_token: String::new(),
            glicko_tau: 0.5,
            dev_mode: true,
        };
        let state = Arc::new(AppState {
            config,
            db: RwLock::new(db),
            cache: RwLock::new(LeaderboardCache::default()),
            osu: OsuApiClient::new(String::new(), String::new(), String::new()),
            firestore: None,
        });

        let (_m, map) = matchmake(
            &state,
            30,
            QueueParams {
                keys: 4,
                mode: "RANKED".into(),
                skill_focus: None,
                target_acc: 95.0,
                rating_offset: 0.0,
                pp_mode: false,
            },
        )
        .await
        .unwrap();

        assert!(
            (map.rating - 1600.0).abs() <= 40.0,
            "expected matched map near 1600.0, got {}",
            map.rating
        );
    }

    #[tokio::test]
    async fn practice_pp_mode_only_picks_ranked_1x_maps() {
        use osupvm_core::db::MapImportItem;
        use osupvm_core::glicko2::SkillVector;

        let make_item = |id: i64, rate: f64, rating: f64, is_loved: bool| MapImportItem {
            beatmap_id: id,
            beatmapset_id: id,
            rate,
            keys: 4,
            artist: "Artist".into(),
            title: format!("PP Test {id}"),
            version: "4K".into(),
            creator: "Mapper".into(),
            od: 8.0,
            bpm: 180.0 * rate,
            length_sec: 120.0 / rate,
            ln_ratio: 0.1,
            stars: 4.5,
            initial_rating: rating,
            initial_rd: Some(120.0),
            seed_rating: Some(rating),
            dominant_skill: "Stream".into(),
            skills: SkillVector::default(),
            seed_source: "test".into(),
            is_loved,
        };

        let mut db = Db::open_in_memory().unwrap();
        // Close Loved 1.0x map and Ranked 1.2x map right at player's rating (1600),
        // plus one Ranked 1.0x map further away (1900) requiring window expansion.
        db.upsert_maps(&[
            make_item(4_000_001, 1.0, 1600.0, true),
            make_item(4_000_002, 1.2, 1600.0, false),
            make_item(4_000_003, 1.0, 1900.0, false),
        ])
        .unwrap();
        db.upsert_user(40, "PPTester", "", "RO", 1600.0, 1600.0)
            .unwrap();

        let config = AppConfig {
            host: "127.0.0.1".into(),
            port: 8080,
            public_url: "http://localhost:8080".into(),
            db_path: ":memory:".into(),
            persist_local_db: false,
            osu_client_id: String::new(),
            osu_client_secret: String::new(),
            osu_callback_url: "http://localhost:8080/api/auth/callback".into(),
            session_secret: "test".into(),
            admin_token: String::new(),
            glicko_tau: 0.5,
            dev_mode: true,
        };
        let state = Arc::new(AppState {
            config,
            db: RwLock::new(db),
            cache: RwLock::new(LeaderboardCache::default()),
            osu: OsuApiClient::new(String::new(), String::new(), String::new()),
            firestore: None,
        });

        let (_m, map) = matchmake(
            &state,
            40,
            QueueParams {
                keys: 4,
                mode: "PRACTICE".into(),
                skill_focus: None,
                target_acc: 95.0,
                rating_offset: 0.0,
                pp_mode: true,
            },
        )
        .await
        .unwrap();

        assert_eq!(map.beatmap_id, 4_000_003);
        assert!((map.rate - 1.0).abs() < 1e-6);
        assert!(!map.is_loved);
    }
}
