use crate::glicko2::{letter_rank, GlickoRating, SkillVector, DEFAULT_RD, DEFAULT_SIGMA};
use crate::replay::ReplayAnalysis;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const RANKED_USER_THRESHOLD: i64 = 10;
pub const RANKED_MAP_THRESHOLD: i64 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRow {
    pub user_id: i64,
    pub username: String,
    pub avatar_url: String,
    pub country_code: String,
    pub banned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserLadderRow {
    pub user_id: i64,
    pub username: String,
    pub avatar_url: String,
    pub country_code: String,
    pub keys: u8,
    pub rating: f64,
    pub rd: f64,
    pub sigma: f64,
    pub wins: i64,
    pub matches_played: i64,
    pub letter_rank: String,
    pub global_rank: Option<usize>,
    pub skills: SkillVector,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapRow {
    pub beatmap_id: i64,
    pub beatmapset_id: i64,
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
    pub dominant_skill: String,
    pub skills: SkillVector,
    pub seed_source: String,
    pub rating: f64,
    #[serde(default)]
    pub seed_rating: f64,
    pub rd: f64,
    pub sigma: f64,
    pub wins: i64,
    pub matches_played: i64,
    pub letter_rank: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchRow {
    pub match_id: i64,
    pub user_id: i64,
    pub beatmap_id: i64,
    pub rate: f64,
    pub keys: u8,
    pub mode: String, // "RANKED" | "PRACTICE"
    pub skill_focus: Option<String>,
    pub target_acc: f64,
    pub result: String, // "ONGOING" | "WIN" | "LOSS" | "RESIGN" | "TIMEOUT"
    pub score_id: Option<i64>,
    pub accuracy: Option<f64>,
    pub played_rate: Option<f64>,
    pub rating_before: f64,
    pub rating_after: Option<f64>,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub has_analysis: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryPoint {
    pub timestamp: String,
    pub rating: f64,
    pub rd: f64,
    pub matches_played: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalStats {
    pub total_users: i64,
    pub active_24h_users: i64,
    pub total_maps_4k: i64,
    pub total_maps_7k: i64,
    pub total_matches: i64,
    pub matches_24h: i64,
    pub analyzed_replays: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapImportItem {
    pub beatmap_id: i64,
    pub beatmapset_id: i64,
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
    #[serde(default)]
    pub initial_rd: Option<f64>,
    #[serde(default)]
    pub seed_rating: Option<f64>,
    pub dominant_skill: String,
    pub skills: SkillVector,
    pub seed_source: String,
}

pub struct Db {
    conn: Connection,
}

impl Db {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        if let Some(parent) = path.as_ref().parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        let db = Self { conn };
        db.configure_pragmas()?;
        db.migrate()?;
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn configure_pragmas(&self) -> Result<()> {
        // Tuned for ultra-low RAM (16 MB page cache) + high-concurrency WAL reads
        self.conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA cache_size = -16000;
            PRAGMA temp_store = MEMORY;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;
            ",
        )?;
        Ok(())
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS users (
                user_id INTEGER PRIMARY KEY,
                username TEXT NOT NULL,
                avatar_url TEXT NOT NULL DEFAULT '',
                country_code TEXT NOT NULL DEFAULT 'XX',
                banned INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS user_ladders (
                user_id INTEGER NOT NULL,
                keys INTEGER NOT NULL CHECK (keys IN (4, 7)),
                rating REAL NOT NULL DEFAULT 1500.0,
                rd REAL NOT NULL DEFAULT 150.0,
                sigma REAL NOT NULL DEFAULT 0.06,
                wins INTEGER NOT NULL DEFAULT 0,
                matches_played INTEGER NOT NULL DEFAULT 0,
                skills_json TEXT NOT NULL DEFAULT '{}',
                updated_at TEXT NOT NULL,
                PRIMARY KEY (user_id, keys),
                FOREIGN KEY (user_id) REFERENCES users(user_id)
            );
            CREATE INDEX IF NOT EXISTS idx_user_ladders_rank ON user_ladders(keys, rating DESC);

            CREATE TABLE IF NOT EXISTS maps (
                beatmap_id INTEGER NOT NULL,
                rate REAL NOT NULL,
                beatmapset_id INTEGER NOT NULL,
                keys INTEGER NOT NULL CHECK (keys IN (4, 7)),
                artist TEXT NOT NULL,
                title TEXT NOT NULL,
                version TEXT NOT NULL,
                creator TEXT NOT NULL,
                od REAL NOT NULL DEFAULT 8.0,
                bpm REAL NOT NULL DEFAULT 160.0,
                length_sec REAL NOT NULL DEFAULT 150.0,
                ln_ratio REAL NOT NULL DEFAULT 0.0,
                stars REAL NOT NULL DEFAULT 4.0,
                dominant_skill TEXT NOT NULL DEFAULT 'Stream',
                skills_json TEXT NOT NULL DEFAULT '{}',
                seed_source TEXT NOT NULL DEFAULT 'builtin',
                rating REAL NOT NULL DEFAULT 1500.0,
                seed_rating REAL NOT NULL DEFAULT 0.0,
                rd REAL NOT NULL DEFAULT 150.0,
                sigma REAL NOT NULL DEFAULT 0.06,
                wins INTEGER NOT NULL DEFAULT 0,
                matches_played INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (beatmap_id, rate)
            );
            CREATE INDEX IF NOT EXISTS idx_maps_matchmake ON maps(keys, rating);
            CREATE INDEX IF NOT EXISTS idx_maps_skill ON maps(keys, dominant_skill, rating);

            CREATE TABLE IF NOT EXISTS matches (
                match_id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id INTEGER NOT NULL,
                beatmap_id INTEGER NOT NULL,
                rate REAL NOT NULL,
                keys INTEGER NOT NULL,
                mode TEXT NOT NULL DEFAULT 'RANKED',
                skill_focus TEXT,
                target_acc REAL NOT NULL DEFAULT 95.0,
                result TEXT NOT NULL DEFAULT 'ONGOING',
                score_id INTEGER,
                accuracy REAL,
                played_rate REAL,
                rating_before REAL NOT NULL,
                rating_after REAL,
                created_at TEXT NOT NULL,
                completed_at TEXT,
                FOREIGN KEY (user_id) REFERENCES users(user_id),
                FOREIGN KEY (beatmap_id, rate) REFERENCES maps(beatmap_id, rate)
            );
            CREATE INDEX IF NOT EXISTS idx_matches_user ON matches(user_id, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_matches_ongoing ON matches(result, created_at);

            CREATE TABLE IF NOT EXISTS user_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id INTEGER NOT NULL,
                keys INTEGER NOT NULL,
                rating REAL NOT NULL,
                rd REAL NOT NULL,
                matches_played INTEGER NOT NULL,
                timestamp TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_user_history ON user_history(user_id, keys, timestamp);

            CREATE TABLE IF NOT EXISTS replay_analyses (
                match_id INTEGER PRIMARY KEY,
                score_id INTEGER,
                analysis_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                FOREIGN KEY (match_id) REFERENCES matches(match_id)
            );

            CREATE TABLE IF NOT EXISTS replay_queue (
                match_id INTEGER PRIMARY KEY,
                score_id INTEGER NOT NULL,
                beatmap_id INTEGER NOT NULL,
                rate REAL NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                next_retry_at TEXT NOT NULL
            );
            ",
        )?;

        // Idempotent migration for existing SQLite databases created before `seed_rating`
        let mut has_seed_rating = false;
        {
            let mut stmt = self.conn.prepare("PRAGMA table_info(maps)")?;
            let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for c in cols.flatten() {
                if c == "seed_rating" {
                    has_seed_rating = true;
                    break;
                }
            }
        }
        if !has_seed_rating {
            self.conn.execute_batch(
                "ALTER TABLE maps ADD COLUMN seed_rating REAL NOT NULL DEFAULT 0.0;
                 UPDATE maps SET seed_rating = rating WHERE seed_rating <= 0.0;",
            )?;
        }
        Ok(())
    }

    pub fn upsert_user(
        &self,
        user_id: i64,
        username: &str,
        avatar_url: &str,
        country_code: &str,
        initial_4k_rating: f64,
        initial_7k_rating: f64,
    ) -> Result<UserRow> {
        self.upsert_user_with_rd(
            user_id,
            username,
            avatar_url,
            country_code,
            initial_4k_rating,
            DEFAULT_RD,
            initial_7k_rating,
            DEFAULT_RD,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_user_with_rd(
        &self,
        user_id: i64,
        username: &str,
        avatar_url: &str,
        country_code: &str,
        initial_4k_rating: f64,
        initial_4k_rd: f64,
        initial_7k_rating: f64,
        initial_7k_rd: f64,
    ) -> Result<UserRow> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO users (user_id, username, avatar_url, country_code, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(user_id) DO UPDATE SET
               username = excluded.username,
               avatar_url = excluded.avatar_url,
               country_code = excluded.country_code",
            params![user_id, username, avatar_url, country_code, now],
        )?;

        let zero_skills = serde_json::to_string(&SkillVector::default())?;
        for (keys, rating, rd) in [
            (4u8, initial_4k_rating, initial_4k_rd),
            (7u8, initial_7k_rating, initial_7k_rd),
        ] {
            self.conn.execute(
                "INSERT OR IGNORE INTO user_ladders
                 (user_id, keys, rating, rd, sigma, wins, matches_played, skills_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, ?6, ?7)",
                params![
                    user_id,
                    keys,
                    rating,
                    rd.clamp(75.0, 250.0),
                    DEFAULT_SIGMA,
                    zero_skills,
                    now
                ],
            )?;
        }

        self.get_user(user_id)?
            .ok_or_else(|| anyhow::anyhow!("user disappeared after upsert"))
    }

    pub fn get_user(&self, user_id: i64) -> Result<Option<UserRow>> {
        self.conn
            .query_row(
                "SELECT user_id, username, avatar_url, country_code, banned FROM users WHERE user_id = ?1",
                params![user_id],
                |r| {
                    Ok(UserRow {
                        user_id: r.get(0)?,
                        username: r.get(1)?,
                        avatar_url: r.get(2)?,
                        country_code: r.get(3)?,
                        banned: r.get::<_, i64>(4)? != 0,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_user_ladder(&self, user_id: i64, keys: u8) -> Result<Option<UserLadderRow>> {
        self.conn
            .query_row(
                "SELECT u.user_id, u.username, u.avatar_url, u.country_code,
                        l.keys, l.rating, l.rd, l.sigma, l.wins, l.matches_played, l.skills_json
                 FROM users u
                 JOIN user_ladders l ON u.user_id = l.user_id
                 WHERE u.user_id = ?1 AND l.keys = ?2 AND u.banned = 0",
                params![user_id, keys],
                |r| {
                    let rating: f64 = r.get(5)?;
                    let mp: i64 = r.get(9)?;
                    let skills_str: String = r.get(10)?;
                    let skills: SkillVector = serde_json::from_str(&skills_str).unwrap_or_default();
                    Ok(UserLadderRow {
                        user_id: r.get(0)?,
                        username: r.get(1)?,
                        avatar_url: r.get(2)?,
                        country_code: r.get(3)?,
                        keys: r.get::<_, i64>(4)? as u8,
                        rating,
                        rd: r.get(6)?,
                        sigma: r.get(7)?,
                        wins: r.get(8)?,
                        matches_played: mp,
                        letter_rank: letter_rank(rating, mp, RANKED_USER_THRESHOLD).to_string(),
                        global_rank: None,
                        skills,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn update_user_ladder(
        &self,
        user_id: i64,
        keys: u8,
        g: GlickoRating,
        won: bool,
        skills: SkillVector,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let skills_json = serde_json::to_string(&skills)?;
        let win_inc = if won { 1 } else { 0 };
        self.conn.execute(
            "UPDATE user_ladders
             SET rating = ?1, rd = ?2, sigma = ?3,
                 wins = wins + ?4, matches_played = matches_played + 1,
                 skills_json = ?5, updated_at = ?6
             WHERE user_id = ?7 AND keys = ?8",
            params![g.rating, g.rd, g.sigma, win_inc, skills_json, now, user_id, keys],
        )?;
        let mp: i64 = self.conn.query_row(
            "SELECT matches_played FROM user_ladders WHERE user_id = ?1 AND keys = ?2",
            params![user_id, keys],
            |r| r.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO user_history (user_id, keys, rating, rd, matches_played, timestamp)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![user_id, keys, g.rating, g.rd, mp, now],
        )?;
        Ok(())
    }

    pub fn get_user_history(&self, user_id: i64, keys: u8) -> Result<Vec<HistoryPoint>> {
        let mut stmt = self.conn.prepare(
            "SELECT timestamp, rating, rd, matches_played
             FROM user_history
             WHERE user_id = ?1 AND keys = ?2
             ORDER BY id ASC LIMIT 200",
        )?;
        let rows = stmt
            .query_map(params![user_id, keys], |r| {
                Ok(HistoryPoint {
                    timestamp: r.get(0)?,
                    rating: r.get(1)?,
                    rd: r.get(2)?,
                    matches_played: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn upsert_maps(&mut self, items: &[MapImportItem]) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let mut count = 0usize;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO maps (
                    beatmap_id, rate, beatmapset_id, keys, artist, title, version, creator,
                    od, bpm, length_sec, ln_ratio, stars, dominant_skill, skills_json,
                    seed_source, rating, seed_rating, rd, sigma
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)
                 ON CONFLICT(beatmap_id, rate) DO UPDATE SET
                    od = excluded.od,
                    bpm = excluded.bpm,
                    length_sec = excluded.length_sec,
                    ln_ratio = excluded.ln_ratio,
                    stars = excluded.stars,
                    dominant_skill = excluded.dominant_skill,
                    skills_json = excluded.skills_json,
                    seed_source = excluded.seed_source,
                    seed_rating = excluded.seed_rating,
                    rating = CASE WHEN maps.matches_played = 0 THEN excluded.rating ELSE maps.rating END,
                    rd = CASE WHEN maps.matches_played = 0 THEN excluded.rd ELSE maps.rd END",
            )?;
            for m in items {
                let skills_json = serde_json::to_string(&m.skills.rounded_4dp())?;
                let rate_r = (m.rate * 100.0).round() / 100.0;
                let rd = m.initial_rd.unwrap_or(DEFAULT_RD).clamp(75.0, 250.0);
                let seed_r = m
                    .seed_rating
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(m.initial_rating);
                stmt.execute(params![
                    m.beatmap_id,
                    rate_r,
                    m.beatmapset_id,
                    m.keys,
                    m.artist,
                    m.title,
                    m.version,
                    m.creator,
                    m.od,
                    m.bpm,
                    m.length_sec,
                    m.ln_ratio,
                    m.stars,
                    m.dominant_skill,
                    skills_json,
                    m.seed_source,
                    m.initial_rating,
                    seed_r,
                    rd,
                    DEFAULT_SIGMA
                ])?;
                count += 1;
            }
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn export_all_maps(&self) -> Result<Vec<MapRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT beatmap_id, beatmapset_id, rate, keys, artist, title, version, creator,
                    od, bpm, length_sec, ln_ratio, stars, dominant_skill, skills_json,
                    seed_source, rating, rd, sigma, wins, matches_played, seed_rating
             FROM maps ORDER BY beatmap_id ASC, rate ASC",
        )?;
        let rows = stmt
            .query_map([], row_to_map)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_map(&self, beatmap_id: i64, rate: f64) -> Result<Option<MapRow>> {
        let rate_r = (rate * 100.0).round() / 100.0;
        self.conn
            .query_row(
                "SELECT beatmap_id, beatmapset_id, rate, keys, artist, title, version, creator,
                        od, bpm, length_sec, ln_ratio, stars, dominant_skill, skills_json,
                        seed_source, rating, rd, sigma, wins, matches_played, seed_rating
                 FROM maps WHERE beatmap_id = ?1 AND ABS(rate - ?2) < 0.005",
                params![beatmap_id, rate_r],
                row_to_map,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_map_rates(&self, beatmap_id: i64) -> Result<Vec<MapRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT beatmap_id, beatmapset_id, rate, keys, artist, title, version, creator,
                    od, bpm, length_sec, ln_ratio, stars, dominant_skill, skills_json,
                    seed_source, rating, rd, sigma, wins, matches_played, seed_rating
             FROM maps WHERE beatmap_id = ?1 ORDER BY rate ASC",
        )?;
        let rows = stmt
            .query_map(params![beatmap_id], row_to_map)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn update_map_rating(
        &self,
        beatmap_id: i64,
        rate: f64,
        g: GlickoRating,
        map_won: Option<bool>,
    ) -> Result<()> {
        let rate_r = (rate * 100.0).round() / 100.0;
        match map_won {
            Some(won) => {
                let w = if won { 1 } else { 0 };
                self.conn.execute(
                    "UPDATE maps SET rating = ?1, rd = ?2, sigma = ?3,
                     wins = wins + ?4, matches_played = matches_played + 1
                     WHERE beatmap_id = ?5 AND ABS(rate - ?6) < 0.005",
                    params![g.rating, g.rd, g.sigma, w, beatmap_id, rate_r],
                )?;
            }
            None => {
                self.conn.execute(
                    "UPDATE maps SET rating = ?1, rd = ?2, sigma = ?3
                     WHERE beatmap_id = ?4 AND ABS(rate - ?5) < 0.005",
                    params![g.rating, g.rd, g.sigma, beatmap_id, rate_r],
                )?;
            }
        }
        Ok(())
    }

    pub fn find_candidate_maps(
        &self,
        keys: u8,
        min_rating: f64,
        max_rating: f64,
        skill_focus: Option<&str>,
        excluded_mapsets: &[i64],
        only_base_rate: bool,
    ) -> Result<Vec<MapRow>> {
        let mut sql = String::from(
            "SELECT beatmap_id, beatmapset_id, rate, keys, artist, title, version, creator,
                    od, bpm, length_sec, ln_ratio, stars, dominant_skill, skills_json,
                    seed_source, rating, rd, sigma, wins, matches_played, seed_rating
             FROM maps
             WHERE keys = ?1 AND rating >= ?2 AND rating <= ?3",
        );
        if only_base_rate {
            sql.push_str(" AND ABS(rate - 1.0) < 0.005");
        }
        if let Some(sk) = skill_focus {
            if !sk.eq_ignore_ascii_case("All") && !sk.is_empty() {
                sql.push_str(&format!(
                    " AND LOWER(dominant_skill) = '{}'",
                    sk.replace('\'', "").to_lowercase()
                ));
            }
        }
        if !excluded_mapsets.is_empty() {
            let ids: Vec<String> = excluded_mapsets.iter().map(|i| i.to_string()).collect();
            sql.push_str(&format!(" AND beatmapset_id NOT IN ({})", ids.join(",")));
        }
        sql.push_str(" LIMIT 200");

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![keys, min_rating, max_rating], row_to_map)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn recent_mapset_ids(&self, user_id: i64, limit: i64) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT mp.beatmapset_id
             FROM matches m
             JOIN maps mp ON mp.beatmap_id = m.beatmap_id AND ABS(mp.rate - m.rate) < 0.005
             WHERE m.user_id = ?1
             ORDER BY m.match_id DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![user_id, limit], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn existing_beatmap_ids(&self) -> Result<std::collections::HashSet<i64>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT beatmap_id FROM maps")?;
        let ids = stmt
            .query_map([], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<std::collections::HashSet<i64>, _>>()?;
        Ok(ids)
    }

    pub fn get_ongoing_match(&self, user_id: i64) -> Result<Option<MatchRow>> {
        self.conn
            .query_row(
                "SELECT m.match_id, m.user_id, m.beatmap_id, m.rate, m.keys, m.mode, m.skill_focus,
                        m.target_acc, m.result, m.score_id, m.accuracy, m.played_rate,
                        m.rating_before, m.rating_after, m.created_at, m.completed_at,
                        EXISTS(SELECT 1 FROM replay_analyses ra WHERE ra.match_id = m.match_id)
                 FROM matches m
                 WHERE m.user_id = ?1 AND m.result = 'ONGOING'
                 ORDER BY m.match_id DESC LIMIT 1",
                params![user_id],
                row_to_match,
            )
            .optional()
            .map_err(Into::into)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_match(
        &self,
        user_id: i64,
        beatmap_id: i64,
        rate: f64,
        keys: u8,
        mode: &str,
        skill_focus: Option<&str>,
        target_acc: f64,
        rating_before: f64,
    ) -> Result<MatchRow> {
        let now = Utc::now().to_rfc3339();
        let rate_r = (rate * 100.0).round() / 100.0;
        self.conn.execute(
            "INSERT INTO matches (
                user_id, beatmap_id, rate, keys, mode, skill_focus, target_acc, result, rating_before, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'ONGOING', ?8, ?9)",
            params![user_id, beatmap_id, rate_r, keys, mode, skill_focus, target_acc, rating_before, now],
        )?;
        let id = self.conn.last_insert_rowid();
        self.get_match(id)?
            .ok_or_else(|| anyhow::anyhow!("created match missing"))
    }

    pub fn get_match(&self, match_id: i64) -> Result<Option<MatchRow>> {
        self.conn
            .query_row(
                "SELECT m.match_id, m.user_id, m.beatmap_id, m.rate, m.keys, m.mode, m.skill_focus,
                        m.target_acc, m.result, m.score_id, m.accuracy, m.played_rate,
                        m.rating_before, m.rating_after, m.created_at, m.completed_at,
                        EXISTS(SELECT 1 FROM replay_analyses ra WHERE ra.match_id = m.match_id)
                 FROM matches m WHERE m.match_id = ?1",
                params![match_id],
                row_to_match,
            )
            .optional()
            .map_err(Into::into)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_match(
        &self,
        match_id: i64,
        result: &str,
        score_id: Option<i64>,
        accuracy: Option<f64>,
        played_rate: Option<f64>,
        rating_after: Option<f64>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE matches
             SET result = ?1, score_id = ?2, accuracy = ?3, played_rate = ?4,
                 rating_after = ?5, completed_at = ?6
             WHERE match_id = ?7",
            params![result, score_id, accuracy, played_rate, rating_after, now, match_id],
        )?;
        Ok(())
    }

    /// Persist the best valid passing attempt seen so far on an ONGOING match so
    /// resign/timeout settlement still applies continuous near-miss Elo even if the
    /// score later scrolls out of osu!'s recent scores window.
    pub fn record_ongoing_attempt(
        &self,
        match_id: i64,
        score_id: i64,
        accuracy: f64,
        played_rate: f64,
    ) -> Result<bool> {
        let updated = self.conn.execute(
            "UPDATE matches
             SET score_id = ?1, accuracy = ?2, played_rate = ?3
             WHERE match_id = ?4
               AND result = 'ONGOING'
               AND (accuracy IS NULL OR ?2 > accuracy)",
            params![score_id, accuracy, played_rate, match_id],
        )?;
        Ok(updated > 0)
    }

    pub fn get_expired_ongoing_matches(&self, timeout_secs: i64) -> Result<Vec<MatchRow>> {
        let cutoff = (Utc::now() - chrono::Duration::seconds(timeout_secs)).to_rfc3339();
        let mut stmt = self.conn.prepare(
            "SELECT m.match_id, m.user_id, m.beatmap_id, m.rate, m.keys, m.mode, m.skill_focus,
                    m.target_acc, m.result, m.score_id, m.accuracy, m.played_rate,
                    m.rating_before, m.rating_after, m.created_at, m.completed_at, 0
             FROM matches m
             WHERE m.result = 'ONGOING' AND m.created_at <= ?1",
        )?;
        let rows = stmt
            .query_map(params![cutoff], row_to_match)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_user_matches(&self, user_id: i64, limit: i64) -> Result<Vec<(MatchRow, MapRow)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.match_id, m.user_id, m.beatmap_id, m.rate, m.keys, m.mode, m.skill_focus,
                    m.target_acc, m.result, m.score_id, m.accuracy, m.played_rate,
                    m.rating_before, m.rating_after, m.created_at, m.completed_at,
                    EXISTS(SELECT 1 FROM replay_analyses ra WHERE ra.match_id = m.match_id),
                    mp.beatmap_id, mp.beatmapset_id, mp.rate, mp.keys, mp.artist, mp.title, mp.version, mp.creator,
                    mp.od, mp.bpm, mp.length_sec, mp.ln_ratio, mp.stars, mp.dominant_skill, mp.skills_json,
                    mp.seed_source, mp.rating, mp.rd, mp.sigma, mp.wins, mp.matches_played, mp.seed_rating
             FROM matches m
             JOIN maps mp ON mp.beatmap_id = m.beatmap_id AND ABS(mp.rate - m.rate) < 0.005
             WHERE m.user_id = ?1
             ORDER BY m.match_id DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![user_id, limit], |r| {
                let m = row_to_match(r)?;
                let mp = row_to_map_offset(r, 17)?;
                Ok((m, mp))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn save_replay_analysis(
        &self,
        match_id: i64,
        score_id: Option<i64>,
        analysis: &ReplayAnalysis,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let json = serde_json::to_string(analysis)?;
        self.conn.execute(
            "INSERT OR REPLACE INTO replay_analyses (match_id, score_id, analysis_json, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![match_id, score_id, json, now],
        )?;
        self.conn.execute(
            "DELETE FROM replay_queue WHERE match_id = ?1",
            params![match_id],
        )?;
        Ok(())
    }

    pub fn get_replay_analysis(&self, match_id: i64) -> Result<Option<ReplayAnalysis>> {
        let json_opt: Option<String> = self
            .conn
            .query_row(
                "SELECT analysis_json FROM replay_analyses WHERE match_id = ?1",
                params![match_id],
                |r| r.get(0),
            )
            .optional()?;
        match json_opt {
            Some(j) => Ok(Some(serde_json::from_str(&j)?)),
            None => Ok(None),
        }
    }

    pub fn enqueue_replay(&self, match_id: i64, score_id: i64, beatmap_id: i64, rate: f64) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT OR IGNORE INTO replay_queue (match_id, score_id, beatmap_id, rate, attempts, next_retry_at)
             VALUES (?1, ?2, ?3, ?4, 0, ?5)",
            params![match_id, score_id, beatmap_id, rate, now],
        )?;
        Ok(())
    }

    pub fn pop_next_replay_job(&self) -> Result<Option<(i64, i64, i64, f64, i64)>> {
        let now = Utc::now().to_rfc3339();
        self.conn
            .query_row(
                "SELECT match_id, score_id, beatmap_id, rate, attempts
                 FROM replay_queue
                 WHERE next_retry_at <= ?1 AND attempts < 4
                 ORDER BY next_retry_at ASC LIMIT 1",
                params![now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn defer_replay_job(&self, match_id: i64, attempts: i64) -> Result<()> {
        let backoff = (Utc::now() + chrono::Duration::seconds(30 * (attempts + 1))).to_rfc3339();
        self.conn.execute(
            "UPDATE replay_queue SET attempts = ?1, next_retry_at = ?2 WHERE match_id = ?3",
            params![attempts + 1, backoff, match_id],
        )?;
        Ok(())
    }

    pub fn get_user_leaderboard(&self, keys: u8, include_unranked: bool, limit: i64) -> Result<Vec<UserLadderRow>> {
        let min_matches = if include_unranked { 0 } else { RANKED_USER_THRESHOLD };
        let mut stmt = self.conn.prepare(
            "SELECT u.user_id, u.username, u.avatar_url, u.country_code,
                    l.keys, l.rating, l.rd, l.sigma, l.wins, l.matches_played, l.skills_json
             FROM users u
             JOIN user_ladders l ON u.user_id = l.user_id
             WHERE l.keys = ?1 AND u.banned = 0 AND l.matches_played >= ?2
             ORDER BY l.rating DESC LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![keys, min_matches, limit], |r| {
                let rating: f64 = r.get(5)?;
                let mp: i64 = r.get(9)?;
                let skills_str: String = r.get(10)?;
                let skills: SkillVector = serde_json::from_str(&skills_str).unwrap_or_default();
                Ok(UserLadderRow {
                    user_id: r.get(0)?,
                    username: r.get(1)?,
                    avatar_url: r.get(2)?,
                    country_code: r.get(3)?,
                    keys: r.get::<_, i64>(4)? as u8,
                    rating,
                    rd: r.get(6)?,
                    sigma: r.get(7)?,
                    wins: r.get(8)?,
                    matches_played: mp,
                    letter_rank: letter_rank(rating, mp, RANKED_USER_THRESHOLD).to_string(),
                    global_rank: None,
                    skills,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut out = rows;
        for (i, row) in out.iter_mut().enumerate() {
            if row.matches_played >= RANKED_USER_THRESHOLD {
                row.global_rank = Some(i + 1);
            }
        }
        Ok(out)
    }

    pub fn get_map_leaderboard(
        &self,
        keys: u8,
        skill: Option<&str>,
        search: Option<&str>,
        limit: i64,
    ) -> Result<Vec<MapRow>> {
        let mut sql = String::from(
            "SELECT beatmap_id, beatmapset_id, rate, keys, artist, title, version, creator,
                    od, bpm, length_sec, ln_ratio, stars, dominant_skill, skills_json,
                    seed_source, rating, rd, sigma, wins, matches_played, seed_rating
             FROM maps WHERE keys = ?1",
        );
        if let Some(sk) = skill {
            if !sk.is_empty() && !sk.eq_ignore_ascii_case("All") {
                sql.push_str(&format!(
                    " AND LOWER(dominant_skill) = '{}'",
                    sk.replace('\'', "").to_lowercase()
                ));
            }
        }
        if let Some(q) = search {
            if !q.trim().is_empty() {
                let clean = q.trim().replace('\'', "").to_lowercase();
                sql.push_str(&format!(
                    " AND (LOWER(title) LIKE '%{clean}%' OR LOWER(artist) LIKE '%{clean}%' OR LOWER(version) LIKE '%{clean}%')"
                ));
            }
        }
        sql.push_str(" ORDER BY rating DESC LIMIT ?2");

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![keys, limit], row_to_map)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_global_stats(&self) -> Result<GlobalStats> {
        let since_24h = (Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
        let total_users: i64 = self.conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
        let active_24h_users: i64 = self.conn.query_row(
            "SELECT COUNT(DISTINCT user_id) FROM matches WHERE created_at >= ?1",
            params![since_24h],
            |r| r.get(0),
        )?;
        let total_maps_4k: i64 = self.conn.query_row("SELECT COUNT(*) FROM maps WHERE keys = 4", [], |r| r.get(0))?;
        let total_maps_7k: i64 = self.conn.query_row("SELECT COUNT(*) FROM maps WHERE keys = 7", [], |r| r.get(0))?;
        let total_matches: i64 = self.conn.query_row("SELECT COUNT(*) FROM matches", [], |r| r.get(0))?;
        let matches_24h: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM matches WHERE created_at >= ?1",
            params![since_24h],
            |r| r.get(0),
        )?;
        let analyzed_replays: i64 = self.conn.query_row("SELECT COUNT(*) FROM replay_analyses", [], |r| r.get(0))?;
        Ok(GlobalStats {
            total_users,
            active_24h_users,
            total_maps_4k,
            total_maps_7k,
            total_matches,
            matches_24h,
            analyzed_replays,
        })
    }

    pub fn decay_all_user_rds(&self, tau: f64) -> Result<usize> {
        let mut stmt = self
            .conn
            .prepare("SELECT user_id, keys, rating, rd, sigma FROM user_ladders")?;
        let rows: Vec<(i64, i64, f64, f64, f64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);

        let mut updated = 0usize;
        for (uid, keys, rating, rd, sigma) in rows {
            let next = crate::glicko2::update_rating(
                GlickoRating { rating, rd, sigma },
                &[],
                tau,
            );
            self.conn.execute(
                "UPDATE user_ladders SET rd = ?1 WHERE user_id = ?2 AND keys = ?3",
                params![next.rd, uid, keys],
            )?;
            updated += 1;
        }
        Ok(updated)
    }

    pub fn map_count(&self) -> Result<i64> {
        self.conn
            .query_row("SELECT COUNT(*) FROM maps", [], |r| r.get(0))
            .map_err(Into::into)
    }

    pub fn all_beatmap_ids(&self) -> Result<Vec<i64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT beatmap_id FROM maps ORDER BY beatmap_id ASC")?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_maps_in_shard(&self, shard: usize, num_shards: usize) -> Result<Vec<MapRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT beatmap_id, beatmapset_id, rate, keys, artist, title, version, creator,
                    od, bpm, length_sec, ln_ratio, stars, dominant_skill, skills_json,
                    seed_source, rating, rd, sigma, wins, matches_played, seed_rating
             FROM maps
             WHERE (ABS(beatmap_id) % ?1) = ?2
             ORDER BY beatmap_id ASC, rate ASC",
        )?;
        let rows = stmt
            .query_map(params![num_shards as i64, shard as i64], row_to_map)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_maps_by_beatmap_ids(&self, beatmap_ids: &[i64]) -> Result<Vec<MapRow>> {
        if beatmap_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut ids: Vec<i64> = beatmap_ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        let mut out = Vec::new();
        for chunk in ids.chunks(250) {
            let id_list = chunk
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT beatmap_id, beatmapset_id, rate, keys, artist, title, version, creator,
                        od, bpm, length_sec, ln_ratio, stars, dominant_skill, skills_json,
                        seed_source, rating, rd, sigma, wins, matches_played, seed_rating
                 FROM maps
                 WHERE beatmap_id IN ({id_list})
                 ORDER BY beatmap_id ASC, rate ASC"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt
                .query_map([], row_to_map)?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            out.extend(rows);
        }
        Ok(out)
    }

    pub fn restore_map_rows(&mut self, rows: &[MapRow]) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let mut count = 0usize;
        {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO maps (
                    beatmap_id, rate, beatmapset_id, keys, artist, title, version, creator,
                    od, bpm, length_sec, ln_ratio, stars, dominant_skill, skills_json,
                    seed_source, rating, seed_rating, rd, sigma, wins, matches_played
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
            )?;
            for m in rows {
                let skills_json = serde_json::to_string(&m.skills.rounded_4dp())?;
                let rate_r = (m.rate * 100.0).round() / 100.0;
                let seed_r = if m.seed_rating > 0.0 {
                    m.seed_rating
                } else {
                    m.rating
                };
                stmt.execute(params![
                    m.beatmap_id,
                    rate_r,
                    m.beatmapset_id,
                    m.keys,
                    m.artist,
                    m.title,
                    m.version,
                    m.creator,
                    m.od,
                    m.bpm,
                    m.length_sec,
                    m.ln_ratio,
                    m.stars,
                    m.dominant_skill,
                    skills_json,
                    m.seed_source,
                    m.rating,
                    seed_r,
                    m.rd,
                    m.sigma,
                    m.wins,
                    m.matches_played
                ])?;
                count += 1;
            }
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn restore_user_snapshot(
        &self,
        user: &UserRow,
        ladder_4k: Option<&UserLadderRow>,
        ladder_7k: Option<&UserLadderRow>,
        history_4k: &[HistoryPoint],
        history_7k: &[HistoryPoint],
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT OR REPLACE INTO users (user_id, username, avatar_url, country_code, banned, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                user.user_id,
                user.username,
                user.avatar_url,
                user.country_code,
                if user.banned { 1 } else { 0 },
                now
            ],
        )?;

        for l in [ladder_4k, ladder_7k].into_iter().flatten() {
            let skills_json = serde_json::to_string(&l.skills)?;
            self.conn.execute(
                "INSERT OR REPLACE INTO user_ladders
                 (user_id, keys, rating, rd, sigma, wins, matches_played, skills_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    l.user_id,
                    l.keys,
                    l.rating,
                    l.rd,
                    l.sigma,
                    l.wins,
                    l.matches_played,
                    skills_json,
                    now
                ],
            )?;
        }

        self.conn.execute(
            "DELETE FROM user_history WHERE user_id = ?1",
            params![user.user_id],
        )?;
        for (keys, hist) in [(4u8, history_4k), (7u8, history_7k)] {
            for pt in hist {
                self.conn.execute(
                    "INSERT INTO user_history (user_id, keys, rating, rd, matches_played, timestamp)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![user.user_id, keys, pt.rating, pt.rd, pt.matches_played, pt.timestamp],
                )?;
            }
        }
        Ok(())
    }

    pub fn restore_match_snapshot(
        &self,
        m: &MatchRow,
        analysis: Option<&ReplayAnalysis>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO matches (
                match_id, user_id, beatmap_id, rate, keys, mode, skill_focus, target_acc,
                result, score_id, accuracy, played_rate, rating_before, rating_after,
                created_at, completed_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                m.match_id,
                m.user_id,
                m.beatmap_id,
                m.rate,
                m.keys,
                m.mode,
                m.skill_focus,
                m.target_acc,
                m.result,
                m.score_id,
                m.accuracy,
                m.played_rate,
                m.rating_before,
                m.rating_after,
                m.created_at,
                m.completed_at
            ],
        )?;
        if let Some(a) = analysis {
            self.save_replay_analysis(m.match_id, m.score_id, a)?;
        }
        Ok(())
    }

    /// Seed a realistic curated starter catalog of 4K & 7K osu!mania maps across lazer rates
    /// when starting with an empty database in DEV_MODE.
    pub fn seed_demo_catalog(&mut self) -> Result<usize> {
        let templates = [
            // (beatmap_id, set_id, keys, artist, title, version, creator, od, bpm, len, ln_ratio, base_sr, skill, vec)
            (1840595, 881010, 4, "xi", "Freedom Dive", "4K Another", "osuplayer111", 8.0, 222.0, 248.0, 0.04, 4.9, "Stream", SkillVector { stream: 0.55, chordstream: 0.2, jack: 0.05, tech: 0.05, ln: 0.03, stamina: 0.12 }),
            (1967252, 941812, 4, "Camellia", "GHOST", "4K Spectral", "Malk", 8.5, 210.0, 290.0, 0.14, 5.8, "Tech", SkillVector { stream: 0.18, chordstream: 0.22, jack: 0.12, tech: 0.34, ln: 0.06, stamina: 0.08 }),
            (2248105, 1072241, 4, "LeaF", "MopeMope", "4K Chordjack", "Kura", 8.0, 175.0, 134.0, 0.06, 5.2, "Jack", SkillVector { stream: 0.05, chordstream: 0.2, jack: 0.58, tech: 0.08, ln: 0.04, stamina: 0.05 }),
            (2511902, 1205411, 4, "t+pazolite", "CENSORED!!", "4K Handstream", "Raveille", 8.0, 195.0, 152.0, 0.08, 4.4, "Chordstream", SkillVector { stream: 0.15, chordstream: 0.5, jack: 0.1, tech: 0.1, ln: 0.05, stamina: 0.1 }),
            (2714921, 1309812, 4, "Silentroom", "Nhelv", "4K Inverse LN", "Underjoy", 8.5, 174.0, 176.0, 0.68, 5.5, "LN", SkillVector { stream: 0.06, chordstream: 0.08, jack: 0.06, tech: 0.18, ln: 0.54, stamina: 0.08 }),
            (2154911, 1024881, 4, "M2U", "A Bella!", "4K Normal", "Wisp", 7.5, 160.0, 138.0, 0.12, 3.1, "Stream", SkillVector { stream: 0.52, chordstream: 0.18, jack: 0.08, tech: 0.1, ln: 0.08, stamina: 0.04 }),
            (2884012, 1391021, 4, "Frums", "Credits", "4K EX", "SillyFangirl", 8.0, 185.0, 166.0, 0.22, 6.4, "Stamina", SkillVector { stream: 0.22, chordstream: 0.24, jack: 0.12, tech: 0.1, ln: 0.08, stamina: 0.24 }),
            (3105514, 1510299, 4, "Sakuzyo", "Altale", "4K Release", "Koi", 8.0, 140.0, 158.0, 0.58, 3.8, "LN", SkillVector { stream: 0.08, chordstream: 0.08, jack: 0.04, tech: 0.18, ln: 0.58, stamina: 0.04 }),
            // 7K pool
            (1425912, 672410, 7, "xi", "Blue Zenith", "7K Another", "Sho", 8.0, 200.0, 245.0, 0.08, 5.4, "Chordstream", SkillVector { stream: 0.22, chordstream: 0.44, jack: 0.06, tech: 0.08, ln: 0.06, stamina: 0.14 }),
            (1778421, 845112, 7, "SHK", "Identity Part 4", "7K MX", "Jinjin", 8.0, 180.0, 132.0, 0.05, 4.1, "Stream", SkillVector { stream: 0.52, chordstream: 0.22, jack: 0.08, tech: 0.08, ln: 0.04, stamina: 0.06 }),
            (2441098, 1172301, 7, "Team Grimoire", "C18H27NO3", "7K Overjoy", "Nivrad", 8.5, 210.0, 164.0, 0.16, 6.6, "Tech", SkillVector { stream: 0.16, chordstream: 0.22, jack: 0.16, tech: 0.30, ln: 0.08, stamina: 0.08 }),
            (2659021, 1277890, 7, "Aoi", "Re:End of a Dream", "7K LN Master", "Kuro", 8.5, 212.0, 182.0, 0.62, 5.9, "LN", SkillVector { stream: 0.08, chordstream: 0.12, jack: 0.05, tech: 0.16, ln: 0.51, stamina: 0.08 }),
            (2911033, 1404210, 7, "P*Light", "TRIGGER HAPPY", "7K Jack", "Vex", 8.0, 182.0, 141.0, 0.07, 4.8, "Jack", SkillVector { stream: 0.1, chordstream: 0.22, jack: 0.48, tech: 0.1, ln: 0.04, stamina: 0.06 }),
            (3012944, 1465110, 7, "Nhato", "Miss You", "7K Hyper", "Raku", 7.5, 138.0, 165.0, 0.20, 3.2, "Stream", SkillVector { stream: 0.48, chordstream: 0.22, jack: 0.04, tech: 0.08, ln: 0.12, stamina: 0.06 }),
        ];

        let rates: [f64; 6] = [0.85, 0.9, 1.0, 1.1, 1.2, 1.3];
        let mut items = Vec::with_capacity(templates.len() * rates.len());
        for (bid, bsid, keys, artist, title, ver, creator, od, bpm, len, ln_r, sr, dom, sk) in templates {
            let sr: f64 = sr;
            for rate in rates {
                let scaled_sr = (sr * rate.powf(0.85) * 100.0).round() / 100.0;
                let init_rating = crate::glicko2::star_to_rating(scaled_sr).round();
                items.push(MapImportItem {
                    beatmap_id: bid,
                    beatmapset_id: bsid,
                    rate,
                    keys,
                    artist: artist.into(),
                    title: title.into(),
                    version: ver.into(),
                    creator: creator.into(),
                    od,
                    bpm: (bpm * rate * 10.0).round() / 10.0,
                    length_sec: (len / rate * 10.0).round() / 10.0,
                    ln_ratio: ln_r,
                    stars: scaled_sr,
                    initial_rating: init_rating,
                    initial_rd: None,
                    seed_rating: None,
                    dominant_skill: dom.into(),
                    skills: sk,
                    seed_source: "demo-seed".into(),
                });
            }
        }
        self.upsert_maps(&items)
    }
}

fn row_to_map(r: &rusqlite::Row<'_>) -> rusqlite::Result<MapRow> {
    row_to_map_offset(r, 0)
}

fn row_to_map_offset(r: &rusqlite::Row<'_>, off: usize) -> rusqlite::Result<MapRow> {
    let rating: f64 = r.get(off + 16)?;
    let mp: i64 = r.get(off + 20)?;
    let raw_seed: f64 = r.get(off + 21)?;
    let seed_rating = if raw_seed > 0.0 { raw_seed } else { rating };
    let skills_str: String = r.get(off + 14)?;
    let skills: SkillVector = serde_json::from_str(&skills_str).unwrap_or_default();
    Ok(MapRow {
        beatmap_id: r.get(off)?,
        beatmapset_id: r.get(off + 1)?,
        rate: r.get(off + 2)?,
        keys: r.get::<_, i64>(off + 3)? as u8,
        artist: r.get(off + 4)?,
        title: r.get(off + 5)?,
        version: r.get(off + 6)?,
        creator: r.get(off + 7)?,
        od: r.get(off + 8)?,
        bpm: r.get(off + 9)?,
        length_sec: r.get(off + 10)?,
        ln_ratio: r.get(off + 11)?,
        stars: r.get(off + 12)?,
        dominant_skill: r.get(off + 13)?,
        skills,
        seed_source: r.get(off + 15)?,
        rating,
        seed_rating,
        rd: r.get(off + 17)?,
        sigma: r.get(off + 18)?,
        wins: r.get(off + 19)?,
        matches_played: mp,
        letter_rank: letter_rank(rating, mp, RANKED_MAP_THRESHOLD).to_string(),
    })
}

fn row_to_match(r: &rusqlite::Row<'_>) -> rusqlite::Result<MatchRow> {
    Ok(MatchRow {
        match_id: r.get(0)?,
        user_id: r.get(1)?,
        beatmap_id: r.get(2)?,
        rate: r.get(3)?,
        keys: r.get::<_, i64>(4)? as u8,
        mode: r.get(5)?,
        skill_focus: r.get(6)?,
        target_acc: r.get(7)?,
        result: r.get(8)?,
        score_id: r.get(9)?,
        accuracy: r.get(10)?,
        played_rate: r.get(11)?,
        rating_before: r.get(12)?,
        rating_after: r.get(13)?,
        created_at: r.get(14)?,
        completed_at: r.get(15)?,
        has_analysis: r.get::<_, i64>(16)? != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_schema_seed_and_match_flow() {
        let mut db = Db::open_in_memory().unwrap();
        let seeded = db.seed_demo_catalog().unwrap();
        assert!(seeded >= 40);
        let u = db.upsert_user(12345, "TestPlayer", "", "RO", 1500.0, 1300.0).unwrap();
        assert_eq!(u.username, "TestPlayer");
        let ladder = db.get_user_ladder(12345, 4).unwrap().unwrap();
        assert_eq!(ladder.rating, 1500.0);
        let cands = db.find_candidate_maps(4, 1200.0, 1800.0, None, &[], false).unwrap();
        assert!(!cands.is_empty());
    }

    #[test]
    fn upsert_preserves_played_rating_and_updates_seed_rating_and_rd() {
        let mut db = Db::open_in_memory().unwrap();
        let item = MapImportItem {
            beatmap_id: 4242,
            beatmapset_id: 100,
            rate: 1.0,
            keys: 4,
            artist: "Art".into(),
            title: "Song".into(),
            version: "Hard".into(),
            creator: "Mapper".into(),
            od: 8.5,
            bpm: 180.0,
            length_sec: 120.0,
            ln_ratio: 0.05,
            stars: 4.5,
            initial_rating: 1400.0,
            initial_rd: Some(112.0),
            seed_rating: Some(1400.0),
            dominant_skill: "Stream".into(),
            skills: SkillVector {
                stream: 0.7123456,
                ..SkillVector::default()
            },
            seed_source: "ms-calc-v2+xdc1".into(),
        };
        db.upsert_maps(std::slice::from_ref(&item)).unwrap();
        let row = db.get_map(4242, 1.0).unwrap().unwrap();
        assert_eq!(row.rd, 112.0);
        assert_eq!(row.seed_rating, 1400.0);

        // Unplayed map gets new initial_rating + rd + seed_rating
        let mut unplayed_recalc = item.clone();
        unplayed_recalc.initial_rating = 1520.0;
        unplayed_recalc.initial_rd = Some(195.0);
        unplayed_recalc.seed_rating = Some(1520.0);
        db.upsert_maps(std::slice::from_ref(&unplayed_recalc)).unwrap();
        let row2 = db.get_map(4242, 1.0).unwrap().unwrap();
        assert_eq!(row2.rating, 1520.0);
        assert_eq!(row2.rd, 195.0);
        assert_eq!(row2.seed_rating, 1520.0);

        // Played map preserves live rating & rd, while still updating seed_rating
        db.update_map_rating(
            4242,
            1.0,
            GlickoRating {
                rating: 1610.0,
                rd: 95.0,
                sigma: 0.06,
            },
            Some(true),
        )
        .unwrap();
        let mut played_recalc = item;
        played_recalc.initial_rating = 1560.0;
        played_recalc.initial_rd = Some(130.0);
        played_recalc.seed_rating = Some(1560.0);
        db.upsert_maps(&[played_recalc]).unwrap();
        let row3 = db.get_map(4242, 1.0).unwrap().unwrap();
        assert_eq!(row3.rating, 1610.0);
        assert_eq!(row3.rd, 95.0);
        assert_eq!(row3.seed_rating, 1560.0);

        let batch = db.get_maps_by_beatmap_ids(&[4242, 999999]).unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].beatmap_id, 4242);

        // Legacy JSON missing `seed_rating` deserializes cleanly
        let legacy_json = serde_json::json!({
            "beatmap_id": 1,
            "beatmapset_id": 2,
            "rate": 1.0,
            "keys": 4,
            "artist": "A",
            "title": "T",
            "version": "V",
            "creator": "C",
            "od": 8.0,
            "bpm": 160.0,
            "length_sec": 120.0,
            "ln_ratio": 0.0,
            "stars": 4.0,
            "dominant_skill": "Stream",
            "skills": {"stream": 1.0, "chordstream": 0.0, "jack": 0.0, "tech": 0.0, "ln": 0.0, "stamina": 0.0},
            "seed_source": "rosu-pp",
            "rating": 1350.0,
            "rd": 150.0,
            "sigma": 0.06,
            "wins": 0,
            "matches_played": 0,
            "letter_rank": "Z"
        });
        let legacy_row: MapRow = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(legacy_row.seed_rating, 0.0);
    }
}
