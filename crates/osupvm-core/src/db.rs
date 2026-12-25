use crate::glicko2::{letter_rank, GlickoRating, SkillVector, DEFAULT_RD, DEFAULT_SIGMA};
use crate::time::{format_rfc3339, parse_rfc3339_secs, unix_now_secs};
use anyhow::{bail, Result};
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const RANKED_USER_THRESHOLD: i64 = 10;
pub const RANKED_MAP_THRESHOLD: i64 = 5;
const NUM_SHARDS: usize = 64;
const DB_MAGIC: &[u8; 8] = b"OPVMDB01";
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const MAX_HISTORY_LEN: usize = 200;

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
    #[serde(default, skip_serializing_if = "SkillVector::is_zero")]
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
    #[serde(default)]
    pub is_loved: bool,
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
    #[serde(default)]
    pub skills: SkillVector,
    pub seed_source: String,
    #[serde(default)]
    pub is_loved: bool,
}

// ============================================================================
// Compact encoding helpers
// ============================================================================

#[inline]
pub fn skill_to_id(s: &str) -> u8 {
    match s.trim().to_ascii_lowercase().as_str() {
        "stream" => 0,
        "chordstream" => 1,
        "jack" => 2,
        "tech" => 3,
        "ln" => 4,
        "stamina" => 5,
        _ => 6,
    }
}

#[inline]
pub fn id_to_skill(id: u8) -> &'static str {
    match id {
        0 => "Stream",
        1 => "Chordstream",
        2 => "Jack",
        3 => "Tech",
        4 => "LN",
        5 => "Stamina",
        _ => "Hybrid",
    }
}

#[inline]
fn skill_filter_to_id(s: Option<&str>) -> Option<u8> {
    let raw = s?.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("All") {
        return None;
    }
    Some(match raw.to_ascii_lowercase().as_str() {
        "stream" => 0,
        "chordstream" => 1,
        "jack" => 2,
        "tech" => 3,
        "ln" => 4,
        "stamina" => 5,
        "hybrid" => 6,
        _ => 255, // unknown filter matches nothing
    })
}

#[inline]
pub fn mode_to_id(mode: &str) -> u8 {
    if mode.eq_ignore_ascii_case("PRACTICE") {
        1
    } else {
        0
    }
}

#[inline]
pub fn id_to_mode(id: u8) -> &'static str {
    if id == 1 {
        "PRACTICE"
    } else {
        "RANKED"
    }
}

#[inline]
pub fn result_to_id(res: &str) -> u8 {
    match res {
        "WIN" => 1,
        "LOSS" => 2,
        "RESIGN" => 3,
        "TIMEOUT" => 4,
        _ => 0, // ONGOING
    }
}

#[inline]
pub fn id_to_result(id: u8) -> &'static str {
    match id {
        1 => "WIN",
        2 => "LOSS",
        3 => "RESIGN",
        4 => "TIMEOUT",
        _ => "ONGOING",
    }
}

#[inline]
fn rate_to_bp(rate: f64) -> u16 {
    (rate * 100.0).round().clamp(1.0, 500.0) as u16
}

#[inline]
fn bp_to_rate(bp: u16) -> f64 {
    (bp as f64) / 100.0
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    if needle_lower.len() > h.len() {
        return false;
    }
    h.windows(needle_lower.len())
        .any(|w| w.iter().zip(needle_lower).all(|(&a, &b)| a.to_ascii_lowercase() == b))
}

// ============================================================================
// Internal arena structs
// ============================================================================

#[derive(Default)]
struct TextArena {
    buf: String,
}

impl TextArena {
    #[inline]
    fn push(&mut self, s: &str) -> (u32, u16) {
        if s.is_empty() {
            return (0, 0);
        }
        let mut len = s.len().min(u16::MAX as usize);
        while len > 0 && !s.is_char_boundary(len) {
            len -= 1;
        }
        let off = self.buf.len() as u32;
        self.buf.push_str(&s[..len]);
        (off, len as u16)
    }

    #[inline]
    fn get(&self, off: u32, len: u16) -> &str {
        if len == 0 {
            return "";
        }
        let start = off as usize;
        &self.buf[start..start + len as usize]
    }
}

#[derive(Clone, Copy)]
struct BeatmapMeta {
    beatmap_id: i64,
    beatmapset_id: i64,
    artist_off: u32,
    title_off: u32,
    version_off: u32,
    creator_off: u32,
    first_rate: u32,
    artist_len: u16,
    title_len: u16,
    version_len: u16,
    creator_len: u16,
    base_bpm_x10: u16,
    base_len_x10: u16,
    ln_ratio_x1000: u16,
    od_x10: u8,
    keys: u8,
    is_loved: bool,
}

#[derive(Clone, Copy)]
struct MapRateEntry {
    beatmap_idx: u32,
    next_rate: u32,
    rating: f32,
    seed_rating: f32,
    rd: f32,
    wins: u32,
    matches_played: u32,
    rate_bp: u16,
    stars_bp: u16,
    sigma_x10000: u16,
    dominant_skill: u8,
    seed_source_id: u8,
}

#[derive(Clone, Copy)]
struct CompactLadder {
    rating: f64,
    rd: f64,
    sigma: f64,
    wins: u32,
    matches_played: u32,
    updated_at_secs: i64,
}

#[derive(Clone, Copy)]
struct CompactHistoryPoint {
    ts_secs: i64,
    rating: f32,
    rd: f32,
    matches_played: u32,
}

struct UserRecord {
    user: UserRow,
    created_at_secs: i64,
    ladder_4k: Option<CompactLadder>,
    ladder_7k: Option<CompactLadder>,
    history_4k: Vec<CompactHistoryPoint>,
    history_7k: Vec<CompactHistoryPoint>,
}

#[derive(Clone, Copy)]
struct CompactMatch {
    match_id: i64,
    user_id: i64,
    beatmap_id: i64,
    score_id: i64,
    created_at_secs: i64,
    completed_at_secs: i64,
    rating_before: f32,
    rating_after: f32,
    target_acc_bp: u16,
    accuracy_bp: u16,
    rate_bp: u16,
    played_rate_bp: u16,
    keys: u8,
    mode: u8,
    result: u8,
    skill_focus: u8, // 255 = None, else 0..=6
}

// ============================================================================
// Binary persistence helpers (little-endian + deflate)
// ============================================================================

#[inline]
fn w_u8(out: &mut Vec<u8>, v: u8) {
    out.push(v);
}
#[inline]
fn w_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn w_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn w_i64(out: &mut Vec<u8>, v: i64) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn w_f32(out: &mut Vec<u8>, v: f32) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn w_f64(out: &mut Vec<u8>, v: f64) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn w_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    let len = b.len().min(u16::MAX as usize) as u16;
    w_u16(out, len);
    out.extend_from_slice(&b[..len as usize]);
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.pos + n > self.buf.len() {
            bail!("unexpected EOF in DB snapshot");
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn str(&mut self) -> Result<String> {
        let len = self.u16()? as usize;
        let bytes = self.take(len)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn deflate_fast(raw: &[u8]) -> Result<Vec<u8>> {
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(raw)?;
    Ok(enc.finish()?)
}

fn inflate_all(compressed: &[u8]) -> Result<Vec<u8>> {
    let mut dec = DeflateDecoder::new(compressed);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)?;
    Ok(out)
}

// ============================================================================
// Db
// ============================================================================

pub struct Db {
    path: Option<PathBuf>,
    text: TextArena,
    seed_sources: Vec<Box<str>>,
    seed_source_map: HashMap<String, u8>,

    beatmaps: Vec<BeatmapMeta>,
    rates: Vec<MapRateEntry>,
    beatmap_by_id: HashMap<i64, u32>,
    shards: Box<[Vec<u32>; NUM_SHARDS]>,
    rating_idx_4k: Vec<u32>,
    rating_idx_7k: Vec<u32>,
    maps_4k_count: usize,
    maps_7k_count: usize,

    users: HashMap<i64, UserRecord>,
    matches: Vec<CompactMatch>,
    match_by_id: HashMap<i64, usize>,
    user_matches: HashMap<i64, Vec<usize>>,
    ongoing_by_user: HashMap<i64, usize>,
    next_match_id: i64,

    cached_maps_blob: Option<Vec<u8>>,
    defer_save: bool,
    dirty: bool,
}

impl Db {
    fn new_empty(path: Option<PathBuf>) -> Self {
        let shards_vec: Vec<Vec<u32>> = (0..NUM_SHARDS).map(|_| Vec::new()).collect();
        let shards: Box<[Vec<u32>; NUM_SHARDS]> = shards_vec.into_boxed_slice().try_into().unwrap();
        Self {
            path,
            text: TextArena::default(),
            seed_sources: Vec::new(),
            seed_source_map: HashMap::new(),
            beatmaps: Vec::new(),
            rates: Vec::new(),
            beatmap_by_id: HashMap::new(),
            shards,
            rating_idx_4k: Vec::new(),
            rating_idx_7k: Vec::new(),
            maps_4k_count: 0,
            maps_7k_count: 0,
            users: HashMap::new(),
            matches: Vec::new(),
            match_by_id: HashMap::new(),
            user_matches: HashMap::new(),
            ongoing_by_user: HashMap::new(),
            next_match_id: 1,
            cached_maps_blob: None,
            defer_save: false,
            dirty: false,
        }
    }

    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let p = path.as_ref().to_path_buf();
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut db = Self::new_empty(Some(p.clone()));
        if p.exists() {
            let bytes = std::fs::read(&p)?;
            if bytes.len() >= 16 && &bytes[..16] == SQLITE_MAGIC {
                let mut bak = p.as_os_str().to_os_string();
                bak.push(".sqlite.bak");
                let _ = std::fs::rename(&p, &bak);
            } else if bytes.len() >= 16 && &bytes[..8] == DB_MAGIC {
                db.load_binary_bytes(&bytes)?;
            }
        }
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        Ok(Self::new_empty(None))
    }

    fn intern_seed_source(&mut self, s: &str) -> u8 {
        if let Some(&id) = self.seed_source_map.get(s) {
            return id;
        }
        if self.seed_sources.len() >= 255 {
            return 0;
        }
        let id = self.seed_sources.len() as u8;
        self.seed_sources.push(s.into());
        self.seed_source_map.insert(s.to_string(), id);
        id
    }

    fn rebuild_rating_indices(&mut self) {
        self.rating_idx_4k.clear();
        self.rating_idx_7k.clear();
        self.maps_4k_count = 0;
        self.maps_7k_count = 0;
        for (ri, r) in self.rates.iter().enumerate() {
            let keys = self.beatmaps[r.beatmap_idx as usize].keys;
            if keys == 7 {
                self.rating_idx_7k.push(ri as u32);
                self.maps_7k_count += 1;
            } else {
                self.rating_idx_4k.push(ri as u32);
                self.maps_4k_count += 1;
            }
        }
        let rates = &self.rates;
        self.rating_idx_4k
            .sort_unstable_by(|&a, &b| rates[a as usize].rating.total_cmp(&rates[b as usize].rating));
        self.rating_idx_7k
            .sort_unstable_by(|&a, &b| rates[a as usize].rating.total_cmp(&rates[b as usize].rating));
    }

    fn encode_maps_blob(&self) -> Result<Vec<u8>> {
        let mut raw = Vec::with_capacity(self.beatmaps.len() * 64 + self.rates.len() * 24 + 64);
        w_u8(&mut raw, self.seed_sources.len() as u8);
        for s in &self.seed_sources {
            w_str(&mut raw, s);
        }
        w_u32(&mut raw, self.beatmaps.len() as u32);
        for bm in &self.beatmaps {
            w_i64(&mut raw, bm.beatmap_id);
            w_i64(&mut raw, bm.beatmapset_id);
            w_str(&mut raw, self.text.get(bm.artist_off, bm.artist_len));
            w_str(&mut raw, self.text.get(bm.title_off, bm.title_len));
            w_str(&mut raw, self.text.get(bm.version_off, bm.version_len));
            w_str(&mut raw, self.text.get(bm.creator_off, bm.creator_len));
            w_u16(&mut raw, bm.base_bpm_x10);
            w_u16(&mut raw, bm.base_len_x10);
            w_u16(&mut raw, bm.ln_ratio_x1000);
            w_u8(&mut raw, bm.od_x10);
            w_u8(&mut raw, (bm.keys & 0x7f) | if bm.is_loved { 0x80 } else { 0 });
            w_u32(&mut raw, bm.first_rate);
        }
        w_u32(&mut raw, self.rates.len() as u32);
        for r in &self.rates {
            w_u32(&mut raw, r.beatmap_idx);
            w_u32(&mut raw, r.next_rate);
            w_f32(&mut raw, r.rating);
            w_f32(&mut raw, r.seed_rating);
            w_f32(&mut raw, r.rd);
            w_u32(&mut raw, r.wins);
            w_u32(&mut raw, r.matches_played);
            w_u16(&mut raw, r.rate_bp);
            w_u16(&mut raw, r.stars_bp);
            w_u16(&mut raw, r.sigma_x10000);
            w_u8(&mut raw, r.dominant_skill);
            w_u8(&mut raw, r.seed_source_id);
        }
        deflate_fast(&raw)
    }

    fn encode_state_blob(&self) -> Result<Vec<u8>> {
        let mut raw = Vec::with_capacity(self.users.len() * 128 + self.matches.len() * 64 + 64);
        w_u32(&mut raw, self.users.len() as u32);
        for rec in self.users.values() {
            w_i64(&mut raw, rec.user.user_id);
            w_str(&mut raw, &rec.user.username);
            w_str(&mut raw, &rec.user.avatar_url);
            w_str(&mut raw, &rec.user.country_code);
            w_u8(&mut raw, u8::from(rec.user.banned));
            w_i64(&mut raw, rec.created_at_secs);
            for lad in [&rec.ladder_4k, &rec.ladder_7k] {
                if let Some(l) = lad {
                    w_u8(&mut raw, 1);
                    w_f64(&mut raw, l.rating);
                    w_f64(&mut raw, l.rd);
                    w_f64(&mut raw, l.sigma);
                    w_u32(&mut raw, l.wins);
                    w_u32(&mut raw, l.matches_played);
                    w_i64(&mut raw, l.updated_at_secs);
                } else {
                    w_u8(&mut raw, 0);
                }
            }
            for hist in [&rec.history_4k, &rec.history_7k] {
                w_u16(&mut raw, hist.len().min(u16::MAX as usize) as u16);
                for pt in hist.iter().take(u16::MAX as usize) {
                    w_i64(&mut raw, pt.ts_secs);
                    w_f32(&mut raw, pt.rating);
                    w_f32(&mut raw, pt.rd);
                    w_u32(&mut raw, pt.matches_played);
                }
            }
        }
        w_i64(&mut raw, self.next_match_id);
        w_u32(&mut raw, self.matches.len() as u32);
        for m in &self.matches {
            w_i64(&mut raw, m.match_id);
            w_i64(&mut raw, m.user_id);
            w_i64(&mut raw, m.beatmap_id);
            w_i64(&mut raw, m.score_id);
            w_i64(&mut raw, m.created_at_secs);
            w_i64(&mut raw, m.completed_at_secs);
            w_f32(&mut raw, m.rating_before);
            w_f32(&mut raw, m.rating_after);
            w_u16(&mut raw, m.target_acc_bp);
            w_u16(&mut raw, m.accuracy_bp);
            w_u16(&mut raw, m.rate_bp);
            w_u16(&mut raw, m.played_rate_bp);
            w_u8(&mut raw, m.keys);
            w_u8(&mut raw, m.mode);
            w_u8(&mut raw, m.result);
            w_u8(&mut raw, m.skill_focus);
        }
        deflate_fast(&raw)
    }

    fn load_binary_bytes(&mut self, data: &[u8]) -> Result<()> {
        if data.len() < 16 || &data[..8] != DB_MAGIC {
            bail!("invalid DB magic");
        }
        let maps_len = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        let maps_end = 12 + maps_len;
        if maps_end + 4 > data.len() {
            bail!("truncated DB maps blob");
        }
        let maps_blob = &data[12..maps_end];
        let state_len = u32::from_le_bytes(data[maps_end..maps_end + 4].try_into().unwrap()) as usize;
        let state_end = maps_end + 4 + state_len;
        if state_end > data.len() {
            bail!("truncated DB state blob");
        }
        let state_blob = &data[maps_end + 4..state_end];

        // Decode maps
        let maps_raw = inflate_all(maps_blob)?;
        let mut r = Reader::new(&maps_raw);
        let src_count = r.u8()? as usize;
        self.seed_sources.clear();
        self.seed_source_map.clear();
        for i in 0..src_count {
            let s = r.str()?;
            self.seed_source_map.insert(s.clone(), i as u8);
            self.seed_sources.push(s.into_boxed_str());
        }
        let bm_count = r.u32()? as usize;
        self.beatmaps.clear();
        self.beatmaps.reserve(bm_count);
        self.beatmap_by_id.clear();
        self.beatmap_by_id.reserve(bm_count);
        for s in self.shards.iter_mut() {
            s.clear();
        }
        for i in 0..bm_count {
            let beatmap_id = r.i64()?;
            let beatmapset_id = r.i64()?;
            let artist = r.str()?;
            let title = r.str()?;
            let version = r.str()?;
            let creator = r.str()?;
            let base_bpm_x10 = r.u16()?;
            let base_len_x10 = r.u16()?;
            let ln_ratio_x1000 = r.u16()?;
            let od_x10 = r.u8()?;
            let keys_raw = r.u8()?;
            let is_loved = (keys_raw & 0x80) != 0;
            let keys = keys_raw & 0x7f;
            let first_rate = r.u32()?;
            let (artist_off, artist_len) = self.text.push(&artist);
            let (title_off, title_len) = self.text.push(&title);
            let (version_off, version_len) = self.text.push(&version);
            let (creator_off, creator_len) = self.text.push(&creator);
            let idx = i as u32;
            self.beatmaps.push(BeatmapMeta {
                beatmap_id,
                beatmapset_id,
                artist_off,
                title_off,
                version_off,
                creator_off,
                first_rate,
                artist_len,
                title_len,
                version_len,
                creator_len,
                base_bpm_x10,
                base_len_x10,
                ln_ratio_x1000,
                od_x10,
                keys,
                is_loved,
            });
            self.beatmap_by_id.insert(beatmap_id, idx);
            let shard = (beatmap_id.unsigned_abs() % (NUM_SHARDS as u64)) as usize;
            self.shards[shard].push(idx);
        }
        let rate_count = r.u32()? as usize;
        self.rates.clear();
        self.rates.reserve(rate_count);
        for _ in 0..rate_count {
            self.rates.push(MapRateEntry {
                beatmap_idx: r.u32()?,
                next_rate: r.u32()?,
                rating: r.f32()?,
                seed_rating: r.f32()?,
                rd: r.f32()?,
                wins: r.u32()?,
                matches_played: r.u32()?,
                rate_bp: r.u16()?,
                stars_bp: r.u16()?,
                sigma_x10000: r.u16()?,
                dominant_skill: r.u8()?,
                seed_source_id: r.u8()?,
            });
        }
        self.rebuild_rating_indices();
        self.cached_maps_blob = Some(maps_blob.to_vec());

        // Decode state (users + matches)
        let state_raw = inflate_all(state_blob)?;
        let mut r = Reader::new(&state_raw);
        let user_count = r.u32()? as usize;
        self.users.clear();
        self.users.reserve(user_count);
        for _ in 0..user_count {
            let user_id = r.i64()?;
            let username = r.str()?;
            let avatar_url = r.str()?;
            let country_code = r.str()?;
            let banned = r.u8()? != 0;
            let created_at_secs = r.i64()?;
            let mut ladders = [None, None];
            for slot in &mut ladders {
                if r.u8()? != 0 {
                    *slot = Some(CompactLadder {
                        rating: r.f64()?,
                        rd: r.f64()?,
                        sigma: r.f64()?,
                        wins: r.u32()?,
                        matches_played: r.u32()?,
                        updated_at_secs: r.i64()?,
                    });
                }
            }
            let mut hists = [Vec::new(), Vec::new()];
            for slot in &mut hists {
                let n = r.u16()? as usize;
                slot.reserve(n);
                for _ in 0..n {
                    slot.push(CompactHistoryPoint {
                        ts_secs: r.i64()?,
                        rating: r.f32()?,
                        rd: r.f32()?,
                        matches_played: r.u32()?,
                    });
                }
            }
            let [history_4k, history_7k] = hists;
            self.users.insert(
                user_id,
                UserRecord {
                    user: UserRow {
                        user_id,
                        username,
                        avatar_url,
                        country_code,
                        banned,
                    },
                    created_at_secs,
                    ladder_4k: ladders[0],
                    ladder_7k: ladders[1],
                    history_4k,
                    history_7k,
                },
            );
        }

        self.next_match_id = r.i64()?;
        let match_count = r.u32()? as usize;
        self.matches.clear();
        self.matches.reserve(match_count);
        self.match_by_id.clear();
        self.match_by_id.reserve(match_count);
        self.user_matches.clear();
        self.ongoing_by_user.clear();
        for _ in 0..match_count {
            let m = CompactMatch {
                match_id: r.i64()?,
                user_id: r.i64()?,
                beatmap_id: r.i64()?,
                score_id: r.i64()?,
                created_at_secs: r.i64()?,
                completed_at_secs: r.i64()?,
                rating_before: r.f32()?,
                rating_after: r.f32()?,
                target_acc_bp: r.u16()?,
                accuracy_bp: r.u16()?,
                rate_bp: r.u16()?,
                played_rate_bp: r.u16()?,
                keys: r.u8()?,
                mode: r.u8()?,
                result: r.u8()?,
                skill_focus: r.u8()?,
            };
            let idx = self.matches.len();
            self.match_by_id.insert(m.match_id, idx);
            self.user_matches.entry(m.user_id).or_default().push(idx);
            if m.result == 0 {
                self.ongoing_by_user.insert(m.user_id, idx);
            }
            self.matches.push(m);
        }
        Ok(())
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty && self.path.is_some()
    }

    pub fn flush(&mut self) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let Some(ref path) = self.path else {
            self.dirty = false;
            return Ok(());
        };
        if self.cached_maps_blob.is_none() {
            self.cached_maps_blob = Some(self.encode_maps_blob()?);
        }
        let maps_blob = self.cached_maps_blob.as_ref().unwrap();
        let state_blob = self.encode_state_blob()?;

        let mut out = Vec::with_capacity(16 + maps_blob.len() + state_blob.len());
        out.extend_from_slice(DB_MAGIC);
        w_u32(&mut out, maps_blob.len() as u32);
        out.extend_from_slice(maps_blob);
        w_u32(&mut out, state_blob.len() as u32);
        out.extend_from_slice(&state_blob);

        let mut tmp = path.as_os_str().to_os_string();
        tmp.push(".tmp");
        let tmp_path = PathBuf::from(tmp);
        std::fs::write(&tmp_path, &out)?;
        std::fs::rename(&tmp_path, path)?;
        self.dirty = false;
        Ok(())
    }

    pub fn save_if_persistent(&mut self) -> Result<()> {
        if self.path.is_none() {
            return Ok(());
        }
        self.dirty = true;
        if self.defer_save {
            return Ok(());
        }
        self.flush()
    }

    fn materialize_map(&self, ri: usize) -> MapRow {
        let r = &self.rates[ri];
        let bm = &self.beatmaps[r.beatmap_idx as usize];
        let rate = bp_to_rate(r.rate_bp);
        let base_bpm = (bm.base_bpm_x10 as f64) / 10.0;
        let base_len = (bm.base_len_x10 as f64) / 10.0;
        let bpm = (base_bpm * rate * 10.0).round() / 10.0;
        let length_sec = if rate > 0.0 {
            (base_len / rate * 10.0).round() / 10.0
        } else {
            base_len
        };
        let rating = r.rating as f64;
        let raw_seed = r.seed_rating as f64;
        let seed_rating = if raw_seed > 0.0 { raw_seed } else { rating };
        let mp = r.matches_played as i64;
        let seed_source = self
            .seed_sources
            .get(r.seed_source_id as usize)
            .map(|s| s.as_ref())
            .unwrap_or("builtin")
            .to_string();

        MapRow {
            beatmap_id: bm.beatmap_id,
            beatmapset_id: bm.beatmapset_id,
            rate,
            keys: bm.keys,
            artist: self.text.get(bm.artist_off, bm.artist_len).to_string(),
            title: self.text.get(bm.title_off, bm.title_len).to_string(),
            version: self.text.get(bm.version_off, bm.version_len).to_string(),
            creator: self.text.get(bm.creator_off, bm.creator_len).to_string(),
            od: (bm.od_x10 as f64) / 10.0,
            bpm,
            length_sec,
            ln_ratio: (bm.ln_ratio_x1000 as f64) / 1000.0,
            stars: (r.stars_bp as f64) / 100.0,
            dominant_skill: id_to_skill(r.dominant_skill).to_string(),
            skills: SkillVector::default(),
            seed_source,
            rating,
            seed_rating,
            rd: r.rd as f64,
            sigma: (r.sigma_x10000 as f64) / 10_000.0,
            wins: r.wins as i64,
            matches_played: mp,
            letter_rank: letter_rank(rating, mp, RANKED_MAP_THRESHOLD).to_string(),
            is_loved: bm.is_loved,
        }
    }

    fn materialize_match(&self, m: &CompactMatch) -> MatchRow {
        MatchRow {
            match_id: m.match_id,
            user_id: m.user_id,
            beatmap_id: m.beatmap_id,
            rate: bp_to_rate(m.rate_bp),
            keys: m.keys,
            mode: id_to_mode(m.mode).to_string(),
            skill_focus: if m.skill_focus == 255 {
                None
            } else {
                Some(id_to_skill(m.skill_focus).to_string())
            },
            target_acc: (m.target_acc_bp as f64) / 100.0,
            result: id_to_result(m.result).to_string(),
            score_id: if m.score_id == 0 {
                None
            } else {
                Some(m.score_id)
            },
            accuracy: if m.accuracy_bp == u16::MAX {
                None
            } else {
                Some((m.accuracy_bp as f64) / 100.0)
            },
            played_rate: if m.played_rate_bp == 0 {
                None
            } else {
                Some(bp_to_rate(m.played_rate_bp))
            },
            rating_before: m.rating_before as f64,
            rating_after: if m.rating_after.is_nan() {
                None
            } else {
                Some(m.rating_after as f64)
            },
            created_at: format_rfc3339(m.created_at_secs),
            completed_at: if m.completed_at_secs == 0 {
                None
            } else {
                Some(format_rfc3339(m.completed_at_secs))
            },
        }
    }

    fn find_rate_idx(&self, beatmap_id: i64, rate: f64) -> Option<usize> {
        let &bi = self.beatmap_by_id.get(&beatmap_id)?;
        let target_bp = rate_to_bp(rate);
        let mut cur = self.beatmaps[bi as usize].first_rate;
        while cur != u32::MAX {
            let entry = &self.rates[cur as usize];
            if entry.rate_bp == target_bp {
                return Some(cur as usize);
            }
            cur = entry.next_rate;
        }
        None
    }

    // ========================================================================
    // Users & Ladders
    // ========================================================================

    pub fn upsert_user(
        &mut self,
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
        &mut self,
        user_id: i64,
        username: &str,
        avatar_url: &str,
        country_code: &str,
        initial_4k_rating: f64,
        initial_4k_rd: f64,
        initial_7k_rating: f64,
        initial_7k_rd: f64,
    ) -> Result<UserRow> {
        let now = unix_now_secs();
        let rec = self.users.entry(user_id).or_insert_with(|| UserRecord {
            user: UserRow {
                user_id,
                username: username.to_string(),
                avatar_url: avatar_url.to_string(),
                country_code: country_code.to_string(),
                banned: false,
            },
            created_at_secs: now,
            ladder_4k: None,
            ladder_7k: None,
            history_4k: Vec::new(),
            history_7k: Vec::new(),
        });
        rec.user.username = username.to_string();
        rec.user.avatar_url = avatar_url.to_string();
        rec.user.country_code = country_code.to_string();

        if rec.ladder_4k.is_none() {
            rec.ladder_4k = Some(CompactLadder {
                rating: initial_4k_rating,
                rd: initial_4k_rd.clamp(75.0, 250.0),
                sigma: DEFAULT_SIGMA,
                wins: 0,
                matches_played: 0,
                updated_at_secs: now,
            });
        }
        if rec.ladder_7k.is_none() {
            rec.ladder_7k = Some(CompactLadder {
                rating: initial_7k_rating,
                rd: initial_7k_rd.clamp(75.0, 250.0),
                sigma: DEFAULT_SIGMA,
                wins: 0,
                matches_played: 0,
                updated_at_secs: now,
            });
        }
        let user = rec.user.clone();
        self.save_if_persistent()?;
        Ok(user)
    }

    pub fn get_user(&self, user_id: i64) -> Result<Option<UserRow>> {
        Ok(self.users.get(&user_id).map(|r| r.user.clone()))
    }

    pub fn all_user_ids(&self) -> Result<Vec<i64>> {
        let mut ids: Vec<i64> = self.users.keys().copied().collect();
        ids.sort_unstable();
        Ok(ids)
    }

    pub fn get_user_ladder(&self, user_id: i64, keys: u8) -> Result<Option<UserLadderRow>> {
        let Some(rec) = self.users.get(&user_id) else {
            return Ok(None);
        };
        if rec.user.banned {
            return Ok(None);
        }
        let lad = if keys == 7 {
            rec.ladder_7k
        } else {
            rec.ladder_4k
        };
        Ok(lad.map(|l| {
            let mp = l.matches_played as i64;
            UserLadderRow {
                user_id: rec.user.user_id,
                username: rec.user.username.clone(),
                avatar_url: rec.user.avatar_url.clone(),
                country_code: rec.user.country_code.clone(),
                keys,
                rating: l.rating,
                rd: l.rd,
                sigma: l.sigma,
                wins: l.wins as i64,
                matches_played: mp,
                letter_rank: letter_rank(l.rating, mp, RANKED_USER_THRESHOLD).to_string(),
                global_rank: None,
            }
        }))
    }

    pub fn update_user_ladder(
        &mut self,
        user_id: i64,
        keys: u8,
        g: GlickoRating,
        won: bool,
    ) -> Result<()> {
        let now = unix_now_secs();
        if let Some(rec) = self.users.get_mut(&user_id) {
            let (lad_opt, hist) = if keys == 7 {
                (&mut rec.ladder_7k, &mut rec.history_7k)
            } else {
                (&mut rec.ladder_4k, &mut rec.history_4k)
            };
            if let Some(l) = lad_opt.as_mut() {
                l.rating = g.rating;
                l.rd = g.rd;
                l.sigma = g.sigma;
                if won {
                    l.wins += 1;
                }
                l.matches_played += 1;
                l.updated_at_secs = now;
                if hist.len() >= MAX_HISTORY_LEN {
                    hist.remove(0);
                }
                hist.push(CompactHistoryPoint {
                    ts_secs: now,
                    rating: g.rating as f32,
                    rd: g.rd as f32,
                    matches_played: l.matches_played,
                });
            }
        }
        self.save_if_persistent()?;
        Ok(())
    }

    pub fn get_user_history(&self, user_id: i64, keys: u8) -> Result<Vec<HistoryPoint>> {
        let Some(rec) = self.users.get(&user_id) else {
            return Ok(Vec::new());
        };
        let hist = if keys == 7 {
            &rec.history_7k
        } else {
            &rec.history_4k
        };
        Ok(hist
            .iter()
            .take(MAX_HISTORY_LEN)
            .map(|pt| HistoryPoint {
                timestamp: format_rfc3339(pt.ts_secs),
                rating: pt.rating as f64,
                rd: pt.rd as f64,
                matches_played: pt.matches_played as i64,
            })
            .collect())
    }

    // ========================================================================
    // Maps
    // ========================================================================

    pub fn upsert_maps(&mut self, items: &[MapImportItem]) -> Result<usize> {
        let mut count = 0usize;
        for m in items {
            let rate_bp = rate_to_bp(m.rate);
            let rate = bp_to_rate(rate_bp);
            let rd = m.initial_rd.unwrap_or(DEFAULT_RD).clamp(75.0, 250.0) as f32;
            let rating = m.initial_rating as f32;
            let seed_r = m
                .seed_rating
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(m.initial_rating) as f32;
            let od_x10 = (m.od * 10.0).round().clamp(0.0, 255.0) as u8;
            let base_bpm_x10 = if rate > 0.0 {
                ((m.bpm / rate) * 10.0).round().clamp(0.0, u16::MAX as f64) as u16
            } else {
                (m.bpm * 10.0).round().clamp(0.0, u16::MAX as f64) as u16
            };
            let base_len_x10 = ((m.length_sec * rate) * 10.0)
                .round()
                .clamp(0.0, u16::MAX as f64) as u16;
            let ln_ratio_x1000 = (m.ln_ratio * 1000.0).round().clamp(0.0, 1000.0) as u16;
            let stars_bp = (m.stars * 100.0).round().clamp(0.0, u16::MAX as f64) as u16;
            let dom_id = skill_to_id(&m.dominant_skill);
            let src_id = self.intern_seed_source(&m.seed_source);

            let bi = if let Some(&existing_bi) = self.beatmap_by_id.get(&m.beatmap_id) {
                let bm = &mut self.beatmaps[existing_bi as usize];
                bm.od_x10 = od_x10;
                bm.base_bpm_x10 = base_bpm_x10;
                bm.base_len_x10 = base_len_x10;
                bm.ln_ratio_x1000 = ln_ratio_x1000;
                bm.is_loved = m.is_loved;
                existing_bi
            } else {
                let (artist_off, artist_len) = self.text.push(&m.artist);
                let (title_off, title_len) = self.text.push(&m.title);
                let (version_off, version_len) = self.text.push(&m.version);
                let (creator_off, creator_len) = self.text.push(&m.creator);
                let idx = self.beatmaps.len() as u32;
                self.beatmaps.push(BeatmapMeta {
                    beatmap_id: m.beatmap_id,
                    beatmapset_id: m.beatmapset_id,
                    artist_off,
                    title_off,
                    version_off,
                    creator_off,
                    first_rate: u32::MAX,
                    artist_len,
                    title_len,
                    version_len,
                    creator_len,
                    base_bpm_x10,
                    base_len_x10,
                    ln_ratio_x1000,
                    od_x10,
                    keys: m.keys,
                    is_loved: m.is_loved,
                });
                self.beatmap_by_id.insert(m.beatmap_id, idx);
                let shard = (m.beatmap_id.unsigned_abs() % (NUM_SHARDS as u64)) as usize;
                self.shards[shard].push(idx);
                idx
            };

            let mut found = None;
            let mut cur = self.beatmaps[bi as usize].first_rate;
            while cur != u32::MAX {
                if self.rates[cur as usize].rate_bp == rate_bp {
                    found = Some(cur as usize);
                    break;
                }
                cur = self.rates[cur as usize].next_rate;
            }

            if let Some(ri) = found {
                let entry = &mut self.rates[ri];
                entry.stars_bp = stars_bp;
                entry.dominant_skill = dom_id;
                entry.seed_source_id = src_id;
                entry.seed_rating = seed_r;
                if entry.matches_played == 0 {
                    entry.rating = rating;
                    entry.rd = rd;
                }
            } else {
                let ri = self.rates.len() as u32;
                let head = self.beatmaps[bi as usize].first_rate;
                self.beatmaps[bi as usize].first_rate = ri;
                self.rates.push(MapRateEntry {
                    beatmap_idx: bi,
                    next_rate: head,
                    rating,
                    seed_rating: seed_r,
                    rd,
                    wins: 0,
                    matches_played: 0,
                    rate_bp,
                    stars_bp,
                    sigma_x10000: (DEFAULT_SIGMA * 10_000.0).round() as u16,
                    dominant_skill: dom_id,
                    seed_source_id: src_id,
                });
            }
            count += 1;
        }
        if count > 0 {
            self.rebuild_rating_indices();
            self.cached_maps_blob = None;
            self.save_if_persistent()?;
        }
        Ok(count)
    }

    pub fn restore_map_rows(&mut self, rows: &[MapRow]) -> Result<usize> {
        let mut count = 0usize;
        for m in rows {
            let rate_bp = rate_to_bp(m.rate);
            let rate = bp_to_rate(rate_bp);
            let rating = m.rating as f32;
            let seed_r = if m.seed_rating > 0.0 {
                m.seed_rating
            } else {
                m.rating
            } as f32;
            let rd = m.rd as f32;
            let sigma_x10000 = (m.sigma * 10_000.0).round().clamp(0.0, u16::MAX as f64) as u16;
            let od_x10 = (m.od * 10.0).round().clamp(0.0, 255.0) as u8;
            let base_bpm_x10 = if rate > 0.0 {
                ((m.bpm / rate) * 10.0).round().clamp(0.0, u16::MAX as f64) as u16
            } else {
                (m.bpm * 10.0).round().clamp(0.0, u16::MAX as f64) as u16
            };
            let base_len_x10 = ((m.length_sec * rate) * 10.0)
                .round()
                .clamp(0.0, u16::MAX as f64) as u16;
            let ln_ratio_x1000 = (m.ln_ratio * 1000.0).round().clamp(0.0, 1000.0) as u16;
            let stars_bp = (m.stars * 100.0).round().clamp(0.0, u16::MAX as f64) as u16;
            let dom_id = skill_to_id(&m.dominant_skill);
            let src_id = self.intern_seed_source(&m.seed_source);

            let bi = if let Some(&existing_bi) = self.beatmap_by_id.get(&m.beatmap_id) {
                let bm = &self.beatmaps[existing_bi as usize];
                let need_artist = self.text.get(bm.artist_off, bm.artist_len) != m.artist;
                let need_title = self.text.get(bm.title_off, bm.title_len) != m.title;
                let need_version = self.text.get(bm.version_off, bm.version_len) != m.version;
                let need_creator = self.text.get(bm.creator_off, bm.creator_len) != m.creator;
                let artist_span = if need_artist {
                    Some(self.text.push(&m.artist))
                } else {
                    None
                };
                let title_span = if need_title {
                    Some(self.text.push(&m.title))
                } else {
                    None
                };
                let version_span = if need_version {
                    Some(self.text.push(&m.version))
                } else {
                    None
                };
                let creator_span = if need_creator {
                    Some(self.text.push(&m.creator))
                } else {
                    None
                };
                let bm = &mut self.beatmaps[existing_bi as usize];
                bm.beatmapset_id = m.beatmapset_id;
                bm.keys = m.keys;
                bm.od_x10 = od_x10;
                bm.base_bpm_x10 = base_bpm_x10;
                bm.base_len_x10 = base_len_x10;
                bm.ln_ratio_x1000 = ln_ratio_x1000;
                bm.is_loved = m.is_loved;
                if let Some((o, l)) = artist_span {
                    bm.artist_off = o;
                    bm.artist_len = l;
                }
                if let Some((o, l)) = title_span {
                    bm.title_off = o;
                    bm.title_len = l;
                }
                if let Some((o, l)) = version_span {
                    bm.version_off = o;
                    bm.version_len = l;
                }
                if let Some((o, l)) = creator_span {
                    bm.creator_off = o;
                    bm.creator_len = l;
                }
                existing_bi
            } else {
                let (artist_off, artist_len) = self.text.push(&m.artist);
                let (title_off, title_len) = self.text.push(&m.title);
                let (version_off, version_len) = self.text.push(&m.version);
                let (creator_off, creator_len) = self.text.push(&m.creator);
                let idx = self.beatmaps.len() as u32;
                self.beatmaps.push(BeatmapMeta {
                    beatmap_id: m.beatmap_id,
                    beatmapset_id: m.beatmapset_id,
                    artist_off,
                    title_off,
                    version_off,
                    creator_off,
                    first_rate: u32::MAX,
                    artist_len,
                    title_len,
                    version_len,
                    creator_len,
                    base_bpm_x10,
                    base_len_x10,
                    ln_ratio_x1000,
                    od_x10,
                    keys: m.keys,
                    is_loved: m.is_loved,
                });
                self.beatmap_by_id.insert(m.beatmap_id, idx);
                let shard = (m.beatmap_id.unsigned_abs() % (NUM_SHARDS as u64)) as usize;
                self.shards[shard].push(idx);
                idx
            };

            let mut found = None;
            let mut cur = self.beatmaps[bi as usize].first_rate;
            while cur != u32::MAX {
                if self.rates[cur as usize].rate_bp == rate_bp {
                    found = Some(cur as usize);
                    break;
                }
                cur = self.rates[cur as usize].next_rate;
            }
            if let Some(ri) = found {
                let entry = &mut self.rates[ri];
                entry.rating = rating;
                entry.seed_rating = seed_r;
                entry.rd = rd;
                entry.sigma_x10000 = sigma_x10000;
                entry.wins = m.wins.max(0) as u32;
                entry.matches_played = m.matches_played.max(0) as u32;
                entry.stars_bp = stars_bp;
                entry.dominant_skill = dom_id;
                entry.seed_source_id = src_id;
            } else {
                let ri = self.rates.len() as u32;
                let head = self.beatmaps[bi as usize].first_rate;
                self.beatmaps[bi as usize].first_rate = ri;
                self.rates.push(MapRateEntry {
                    beatmap_idx: bi,
                    next_rate: head,
                    rating,
                    seed_rating: seed_r,
                    rd,
                    wins: m.wins.max(0) as u32,
                    matches_played: m.matches_played.max(0) as u32,
                    rate_bp,
                    stars_bp,
                    sigma_x10000,
                    dominant_skill: dom_id,
                    seed_source_id: src_id,
                });
            }
            count += 1;
        }
        if count > 0 {
            self.rebuild_rating_indices();
            self.cached_maps_blob = None;
            self.save_if_persistent()?;
        }
        Ok(count)
    }

    pub fn export_all_maps(&self) -> Result<Vec<MapRow>> {
        let mut out = Vec::with_capacity(self.rates.len());
        for ri in 0..self.rates.len() {
            out.push(self.materialize_map(ri));
        }
        out.sort_unstable_by(|a, b| a.beatmap_id.cmp(&b.beatmap_id).then_with(|| a.rate.total_cmp(&b.rate)));
        Ok(out)
    }

    pub fn get_map(&self, beatmap_id: i64, rate: f64) -> Result<Option<MapRow>> {
        Ok(self.find_rate_idx(beatmap_id, rate).map(|ri| self.materialize_map(ri)))
    }

    pub fn get_map_rates(&self, beatmap_id: i64) -> Result<Vec<MapRow>> {
        let Some(&bi) = self.beatmap_by_id.get(&beatmap_id) else {
            return Ok(Vec::new());
        };
        let mut rows = Vec::new();
        let mut cur = self.beatmaps[bi as usize].first_rate;
        while cur != u32::MAX {
            rows.push(self.materialize_map(cur as usize));
            cur = self.rates[cur as usize].next_rate;
        }
        rows.sort_unstable_by(|a, b| a.rate.total_cmp(&b.rate));
        Ok(rows)
    }

    pub fn update_map_rating(
        &mut self,
        beatmap_id: i64,
        rate: f64,
        g: GlickoRating,
        map_won: Option<bool>,
    ) -> Result<()> {
        let Some(ri) = self.find_rate_idx(beatmap_id, rate) else {
            return Ok(());
        };
        let entry = &mut self.rates[ri];
        let old_rating = entry.rating;
        let new_rating = g.rating as f32;
        entry.rating = new_rating;
        entry.rd = g.rd as f32;
        entry.sigma_x10000 = (g.sigma * 10_000.0).round().clamp(0.0, u16::MAX as f64) as u16;
        if let Some(won) = map_won {
            if won {
                entry.wins += 1;
            }
            entry.matches_played += 1;
        }
        let keys = self.beatmaps[entry.beatmap_idx as usize].keys;
        if (new_rating - old_rating).abs() > 1e-6 {
            let idx_vec = if keys == 7 {
                &mut self.rating_idx_7k
            } else {
                &mut self.rating_idx_4k
            };
            let target = ri as u32;
            if let Some(pos) = idx_vec.iter().position(|&x| x == target) {
                idx_vec.remove(pos);
                let rates = &self.rates;
                let insert_pos =
                    idx_vec.partition_point(|&x| rates[x as usize].rating < new_rating);
                idx_vec.insert(insert_pos, target);
            }
        }
        self.cached_maps_blob = None;
        self.save_if_persistent()?;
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
        exclude_loved: bool,
    ) -> Result<Vec<MapRow>> {
        let skill_id = skill_filter_to_id(skill_focus);
        let idx_vec = if keys == 7 {
            &self.rating_idx_7k
        } else {
            &self.rating_idx_4k
        };
        let min_r = min_rating as f32;
        let max_r = max_rating as f32;
        if min_r > max_r {
            return Ok(Vec::new());
        }
        let start = idx_vec.partition_point(|&ri| self.rates[ri as usize].rating < min_r);
        let end = idx_vec.partition_point(|&ri| self.rates[ri as usize].rating <= max_r);
        if start >= end {
            return Ok(Vec::new());
        }

        let slice = &idx_vec[start..end];
        let center = (0.5 * (min_rating + max_rating)) as f32;
        let mid = slice.partition_point(|&ri| self.rates[ri as usize].rating < center);

        let matches_filters = |ri: usize| -> bool {
            let r = &self.rates[ri];
            if only_base_rate && r.rate_bp != 100 {
                return false;
            }
            if exclude_loved && self.beatmaps[r.beatmap_idx as usize].is_loved {
                return false;
            }
            if let Some(sid) = skill_id {
                if r.dominant_skill != sid {
                    return false;
                }
            }
            if !excluded_mapsets.is_empty() {
                let bsid = self.beatmaps[r.beatmap_idx as usize].beatmapset_id;
                if excluded_mapsets.contains(&bsid) {
                    return false;
                }
            }
            true
        };

        let next_left = |mut pos: Option<usize>| -> Option<usize> {
            while let Some(idx) = pos {
                if matches_filters(slice[idx] as usize) {
                    return Some(idx);
                }
                pos = idx.checked_sub(1);
            }
            None
        };
        let next_right = |mut idx: usize| -> Option<usize> {
            while idx < slice.len() {
                if matches_filters(slice[idx] as usize) {
                    return Some(idx);
                }
                idx += 1;
            }
            None
        };

        let mut left = next_left(mid.checked_sub(1));
        let mut right = next_right(mid);
        let mut prefer_left = true;
        let mut out = Vec::with_capacity(200);

        while out.len() < 200 {
            match (left, right) {
                (Some(li), Some(ri)) => {
                    let dl = (center - self.rates[slice[li] as usize].rating).abs();
                    let dr = (self.rates[slice[ri] as usize].rating - center).abs();
                    let take_left = if (dl - dr).abs() <= 1e-4 {
                        let choice = prefer_left;
                        prefer_left = !prefer_left;
                        choice
                    } else {
                        dl < dr
                    };
                    if take_left {
                        out.push(self.materialize_map(slice[li] as usize));
                        left = next_left(li.checked_sub(1));
                    } else {
                        out.push(self.materialize_map(slice[ri] as usize));
                        right = next_right(ri + 1);
                    }
                }
                (Some(li), None) => {
                    out.push(self.materialize_map(slice[li] as usize));
                    left = next_left(li.checked_sub(1));
                }
                (None, Some(ri)) => {
                    out.push(self.materialize_map(slice[ri] as usize));
                    right = next_right(ri + 1);
                }
                (None, None) => break,
            }
        }
        Ok(out)
    }

    pub fn recent_mapset_ids(&self, user_id: i64, limit: i64) -> Result<Vec<i64>> {
        let Some(idxs) = self.user_matches.get(&user_id) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let cap = limit.max(0) as usize;
        for &idx in idxs.iter().rev() {
            if out.len() >= cap {
                break;
            }
            let m = &self.matches[idx];
            if let Some(&bi) = self.beatmap_by_id.get(&m.beatmap_id) {
                let bsid = self.beatmaps[bi as usize].beatmapset_id;
                if !out.contains(&bsid) {
                    out.push(bsid);
                }
            }
        }
        Ok(out)
    }

    pub fn existing_beatmap_ids(&self) -> Result<HashSet<i64>> {
        Ok(self.beatmap_by_id.keys().copied().collect())
    }

    pub fn map_count(&self) -> Result<i64> {
        Ok(self.rates.len() as i64)
    }

    pub fn all_beatmap_ids(&self) -> Result<Vec<i64>> {
        let mut ids: Vec<i64> = self.beatmap_by_id.keys().copied().collect();
        ids.sort_unstable();
        Ok(ids)
    }

    pub fn get_maps_in_shard(&self, shard: usize, num_shards: usize) -> Result<Vec<MapRow>> {
        let mut rows = Vec::new();
        if num_shards == NUM_SHARDS && shard < NUM_SHARDS {
            for &bi in &self.shards[shard] {
                let mut cur = self.beatmaps[bi as usize].first_rate;
                while cur != u32::MAX {
                    rows.push(self.materialize_map(cur as usize));
                    cur = self.rates[cur as usize].next_rate;
                }
            }
        } else {
            for (bi, bm) in self.beatmaps.iter().enumerate() {
                if (bm.beatmap_id.unsigned_abs() % num_shards as u64) as usize == shard {
                    let mut cur = self.beatmaps[bi].first_rate;
                    while cur != u32::MAX {
                        rows.push(self.materialize_map(cur as usize));
                        cur = self.rates[cur as usize].next_rate;
                    }
                }
            }
        }
        rows.sort_unstable_by(|a, b| a.beatmap_id.cmp(&b.beatmap_id).then_with(|| a.rate.total_cmp(&b.rate)));
        Ok(rows)
    }

    pub fn get_maps_by_beatmap_ids(&self, beatmap_ids: &[i64]) -> Result<Vec<MapRow>> {
        if beatmap_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut ids = beatmap_ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        let mut out = Vec::new();
        for bid in ids {
            if let Some(&bi) = self.beatmap_by_id.get(&bid) {
                let start = out.len();
                let mut cur = self.beatmaps[bi as usize].first_rate;
                while cur != u32::MAX {
                    out.push(self.materialize_map(cur as usize));
                    cur = self.rates[cur as usize].next_rate;
                }
                out[start..].sort_unstable_by(|a, b| a.rate.total_cmp(&b.rate));
            }
        }
        Ok(out)
    }

    // ========================================================================
    // Matches
    // ========================================================================

    pub fn get_ongoing_match(&self, user_id: i64) -> Result<Option<MatchRow>> {
        let Some(&idx) = self.ongoing_by_user.get(&user_id) else {
            return Ok(None);
        };
        let m = &self.matches[idx];
        if m.result == 0 {
            Ok(Some(self.materialize_match(m)))
        } else {
            Ok(None)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_match(
        &mut self,
        user_id: i64,
        beatmap_id: i64,
        rate: f64,
        keys: u8,
        mode: &str,
        skill_focus: Option<&str>,
        target_acc: f64,
        rating_before: f64,
    ) -> Result<MatchRow> {
        let id = self.next_match_id;
        self.next_match_id += 1;
        let now = unix_now_secs();
        let m = CompactMatch {
            match_id: id,
            user_id,
            beatmap_id,
            score_id: 0,
            created_at_secs: now,
            completed_at_secs: 0,
            rating_before: rating_before as f32,
            rating_after: f32::NAN,
            target_acc_bp: (target_acc * 100.0).round().clamp(0.0, 10_000.0) as u16,
            accuracy_bp: u16::MAX,
            rate_bp: rate_to_bp(rate),
            played_rate_bp: 0,
            keys,
            mode: mode_to_id(mode),
            result: 0,
            skill_focus: skill_focus
                .filter(|s| !s.is_empty())
                .map(skill_to_id)
                .unwrap_or(255),
        };
        let idx = self.matches.len();
        self.matches.push(m);
        self.match_by_id.insert(id, idx);
        self.user_matches.entry(user_id).or_default().push(idx);
        self.ongoing_by_user.insert(user_id, idx);
        self.save_if_persistent()?;
        Ok(self.materialize_match(&m))
    }

    pub fn get_match(&self, match_id: i64) -> Result<Option<MatchRow>> {
        Ok(self
            .match_by_id
            .get(&match_id)
            .map(|&idx| self.materialize_match(&self.matches[idx])))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_match(
        &mut self,
        match_id: i64,
        result: &str,
        score_id: Option<i64>,
        accuracy: Option<f64>,
        played_rate: Option<f64>,
        rating_after: Option<f64>,
    ) -> Result<()> {
        let now = unix_now_secs();
        if let Some(&idx) = self.match_by_id.get(&match_id) {
            let m = &mut self.matches[idx];
            m.result = result_to_id(result);
            m.score_id = score_id.unwrap_or(0);
            m.accuracy_bp = accuracy
                .map(|a| (a * 100.0).round().clamp(0.0, 10_000.0) as u16)
                .unwrap_or(u16::MAX);
            m.played_rate_bp = played_rate.map(rate_to_bp).unwrap_or(0);
            m.rating_after = rating_after.map(|r| r as f32).unwrap_or(f32::NAN);
            m.completed_at_secs = now;
            if self.ongoing_by_user.get(&m.user_id) == Some(&idx) {
                self.ongoing_by_user.remove(&m.user_id);
            }
            self.save_if_persistent()?;
        }
        Ok(())
    }

    /// Persist the best valid passing attempt seen so far on an ONGOING match so
    /// resign/timeout settlement still applies continuous near-miss Elo even if the
    /// score later scrolls out of osu!'s recent scores window.
    pub fn record_ongoing_attempt(
        &mut self,
        match_id: i64,
        score_id: i64,
        accuracy: f64,
        played_rate: f64,
    ) -> Result<bool> {
        let acc_bp = (accuracy * 100.0).round().clamp(0.0, 10_000.0) as u16;
        if let Some(&idx) = self.match_by_id.get(&match_id) {
            let m = &mut self.matches[idx];
            if m.result == 0 && (m.accuracy_bp == u16::MAX || acc_bp > m.accuracy_bp) {
                m.score_id = score_id;
                m.accuracy_bp = acc_bp;
                m.played_rate_bp = rate_to_bp(played_rate);
                self.save_if_persistent()?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn get_expired_ongoing_matches(&self, timeout_secs: i64) -> Result<Vec<MatchRow>> {
        let cutoff = unix_now_secs() - timeout_secs;
        let mut out = Vec::new();
        for &idx in self.ongoing_by_user.values() {
            let m = &self.matches[idx];
            if m.result == 0 && m.created_at_secs <= cutoff {
                out.push(self.materialize_match(m));
            }
        }
        Ok(out)
    }

    pub fn get_user_matches(&self, user_id: i64, limit: i64) -> Result<Vec<(MatchRow, MapRow)>> {
        let Some(idxs) = self.user_matches.get(&user_id) else {
            return Ok(Vec::new());
        };
        let cap = limit.max(0) as usize;
        let mut out = Vec::new();
        for &idx in idxs.iter().rev() {
            if out.len() >= cap {
                break;
            }
            let m = &self.matches[idx];
            if m.mode == 0 && m.result != 0 {
                if let Some(ri) = self.find_rate_idx(m.beatmap_id, bp_to_rate(m.rate_bp)) {
                    out.push((self.materialize_match(m), self.materialize_map(ri)));
                }
            }
        }
        Ok(out)
    }

    pub fn get_matches_in_shard(&self, shard: usize, num_shards: usize) -> Result<Vec<MatchRow>> {
        let mut out = Vec::new();
        for m in &self.matches {
            if (m.user_id.unsigned_abs() % num_shards as u64) as usize == shard {
                out.push(self.materialize_match(m));
            }
        }
        out.sort_unstable_by_key(|m| m.match_id);
        Ok(out)
    }

    pub fn all_matches(&self) -> Result<Vec<MatchRow>> {
        let mut out: Vec<MatchRow> = self.matches.iter().map(|m| self.materialize_match(m)).collect();
        out.sort_unstable_by_key(|m| m.match_id);
        Ok(out)
    }

    // ========================================================================
    // Leaderboards & Stats
    // ========================================================================

    pub fn get_user_leaderboard(
        &self,
        keys: u8,
        include_unranked: bool,
        limit: i64,
    ) -> Result<Vec<UserLadderRow>> {
        let min_matches = if include_unranked {
            0
        } else {
            RANKED_USER_THRESHOLD as u32
        };
        let mut rows: Vec<UserLadderRow> = Vec::new();
        for rec in self.users.values() {
            if rec.user.banned {
                continue;
            }
            let lad = if keys == 7 {
                rec.ladder_7k
            } else {
                rec.ladder_4k
            };
            if let Some(l) = lad {
                if l.matches_played >= min_matches {
                    let mp = l.matches_played as i64;
                    rows.push(UserLadderRow {
                        user_id: rec.user.user_id,
                        username: rec.user.username.clone(),
                        avatar_url: rec.user.avatar_url.clone(),
                        country_code: rec.user.country_code.clone(),
                        keys,
                        rating: l.rating,
                        rd: l.rd,
                        sigma: l.sigma,
                        wins: l.wins as i64,
                        matches_played: mp,
                        letter_rank: letter_rank(l.rating, mp, RANKED_USER_THRESHOLD).to_string(),
                        global_rank: None,
                    });
                }
            }
        }
        rows.sort_unstable_by(|a, b| b.rating.total_cmp(&a.rating));
        let cap = limit.max(0) as usize;
        if rows.len() > cap {
            rows.truncate(cap);
        }
        for (i, row) in rows.iter_mut().enumerate() {
            if row.matches_played >= RANKED_USER_THRESHOLD {
                row.global_rank = Some(i + 1);
            }
        }
        Ok(rows)
    }

    pub fn get_map_leaderboard(
        &self,
        keys: u8,
        skill: Option<&str>,
        search: Option<&str>,
        limit: i64,
    ) -> Result<Vec<MapRow>> {
        let skill_id = skill_filter_to_id(skill);
        let needle_storage: Vec<u8> = search
            .map(|q| q.trim().to_ascii_lowercase().into_bytes())
            .unwrap_or_default();
        let has_q = !needle_storage.is_empty();
        let idx_vec = if keys == 7 {
            &self.rating_idx_7k
        } else {
            &self.rating_idx_4k
        };
        let cap = limit.max(0) as usize;
        let mut out = Vec::with_capacity(cap.min(150));

        for &ri_u32 in idx_vec.iter().rev() {
            let ri = ri_u32 as usize;
            let r = &self.rates[ri];
            if let Some(sid) = skill_id {
                if r.dominant_skill != sid {
                    continue;
                }
            }
            if has_q {
                let bm = &self.beatmaps[r.beatmap_idx as usize];
                let title = self.text.get(bm.title_off, bm.title_len);
                let artist = self.text.get(bm.artist_off, bm.artist_len);
                let version = self.text.get(bm.version_off, bm.version_len);
                if !contains_ascii_ci(title, &needle_storage)
                    && !contains_ascii_ci(artist, &needle_storage)
                    && !contains_ascii_ci(version, &needle_storage)
                {
                    continue;
                }
            }
            out.push(self.materialize_map(ri));
            if out.len() >= cap {
                break;
            }
        }
        Ok(out)
    }

    pub fn get_global_stats(&self) -> Result<GlobalStats> {
        let since_24h = unix_now_secs() - 86_400;
        let mut matches_24h = 0i64;
        let mut active_users = HashSet::new();
        for m in self.matches.iter().rev() {
            if m.created_at_secs >= since_24h {
                matches_24h += 1;
                active_users.insert(m.user_id);
            } else {
                // Matches are appended chronologically; allow a small out-of-order buffer during restores
                if m.match_id == self.matches.last().map(|x| x.match_id).unwrap_or(0) {
                    continue;
                }
                break;
            }
        }
        Ok(GlobalStats {
            total_users: self.users.len() as i64,
            active_24h_users: active_users.len() as i64,
            total_maps_4k: self.maps_4k_count as i64,
            total_maps_7k: self.maps_7k_count as i64,
            total_matches: self.matches.len() as i64,
            matches_24h,
        })
    }

    pub fn decay_all_user_rds(&mut self, tau: f64) -> Result<usize> {
        let mut updated = 0usize;
        for rec in self.users.values_mut() {
            for lad_opt in [&mut rec.ladder_4k, &mut rec.ladder_7k] {
                if let Some(l) = lad_opt.as_mut() {
                    let next = crate::glicko2::update_rating(
                        GlickoRating {
                            rating: l.rating,
                            rd: l.rd,
                            sigma: l.sigma,
                        },
                        &[],
                        tau,
                    );
                    l.rd = next.rd;
                    updated += 1;
                }
            }
        }
        if updated > 0 {
            self.save_if_persistent()?;
        }
        Ok(updated)
    }

    // ========================================================================
    // Snapshots & Restore
    // ========================================================================

    pub fn restore_user_snapshot(
        &mut self,
        user: &UserRow,
        ladder_4k: Option<&UserLadderRow>,
        ladder_7k: Option<&UserLadderRow>,
        history_4k: &[HistoryPoint],
        history_7k: &[HistoryPoint],
    ) -> Result<()> {
        let now = unix_now_secs();
        let to_compact_lad = |l: &UserLadderRow| CompactLadder {
            rating: l.rating,
            rd: l.rd,
            sigma: l.sigma,
            wins: l.wins.max(0) as u32,
            matches_played: l.matches_played.max(0) as u32,
            updated_at_secs: now,
        };
        let to_compact_hist = |hist: &[HistoryPoint]| -> Vec<CompactHistoryPoint> {
            let start = hist.len().saturating_sub(MAX_HISTORY_LEN);
            hist[start..]
                .iter()
                .map(|pt| CompactHistoryPoint {
                    ts_secs: parse_rfc3339_secs(&pt.timestamp).unwrap_or(now),
                    rating: pt.rating as f32,
                    rd: pt.rd as f32,
                    matches_played: pt.matches_played.max(0) as u32,
                })
                .collect()
        };
        self.users.insert(
            user.user_id,
            UserRecord {
                user: user.clone(),
                created_at_secs: now,
                ladder_4k: ladder_4k.map(to_compact_lad),
                ladder_7k: ladder_7k.map(to_compact_lad),
                history_4k: to_compact_hist(history_4k),
                history_7k: to_compact_hist(history_7k),
            },
        );
        self.save_if_persistent()?;
        Ok(())
    }

    pub fn restore_match_snapshot(&mut self, m: &MatchRow) -> Result<()> {
        let cm = CompactMatch {
            match_id: m.match_id,
            user_id: m.user_id,
            beatmap_id: m.beatmap_id,
            score_id: m.score_id.unwrap_or(0),
            created_at_secs: parse_rfc3339_secs(&m.created_at).unwrap_or_else(unix_now_secs),
            completed_at_secs: m
                .completed_at
                .as_deref()
                .and_then(parse_rfc3339_secs)
                .unwrap_or(0),
            rating_before: m.rating_before as f32,
            rating_after: m.rating_after.map(|v| v as f32).unwrap_or(f32::NAN),
            target_acc_bp: (m.target_acc * 100.0).round().clamp(0.0, 10_000.0) as u16,
            accuracy_bp: m
                .accuracy
                .map(|a| (a * 100.0).round().clamp(0.0, 10_000.0) as u16)
                .unwrap_or(u16::MAX),
            rate_bp: rate_to_bp(m.rate),
            played_rate_bp: m.played_rate.map(rate_to_bp).unwrap_or(0),
            keys: m.keys,
            mode: mode_to_id(&m.mode),
            result: result_to_id(&m.result),
            skill_focus: m
                .skill_focus
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(skill_to_id)
                .unwrap_or(255),
        };
        if cm.match_id >= self.next_match_id {
            self.next_match_id = cm.match_id + 1;
        }
        if let Some(&idx) = self.match_by_id.get(&cm.match_id) {
            self.matches[idx] = cm;
            if cm.result == 0 {
                self.ongoing_by_user.insert(cm.user_id, idx);
            } else if self.ongoing_by_user.get(&cm.user_id) == Some(&idx) {
                self.ongoing_by_user.remove(&cm.user_id);
            }
        } else {
            let idx = self.matches.len();
            self.matches.push(cm);
            self.match_by_id.insert(cm.match_id, idx);
            self.user_matches.entry(cm.user_id).or_default().push(idx);
            if cm.result == 0 {
                self.ongoing_by_user.insert(cm.user_id, idx);
            }
        }
        self.save_if_persistent()?;
        Ok(())
    }

    pub fn set_defer_save(&mut self, defer: bool) {
        self.defer_save = defer;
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
                    is_loved: false,
                });
            }
        }
        self.upsert_maps(&items)
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_schema_seed_and_match_flow() {
        let mut db = Db::open_in_memory().unwrap();
        let seeded = db.seed_demo_catalog().unwrap();
        assert!(seeded >= 40);
        let u = db
            .upsert_user(12345, "TestPlayer", "", "RO", 1500.0, 1300.0)
            .unwrap();
        assert_eq!(u.username, "TestPlayer");
        let ladder = db.get_user_ladder(12345, 4).unwrap().unwrap();
        assert_eq!(ladder.rating, 1500.0);
        let cands = db
            .find_candidate_maps(4, 1200.0, 1800.0, None, &[], false, false)
            .unwrap();
        assert!(!cands.is_empty());
    }

    #[test]
    fn get_user_matches_returns_only_completed_ranked_matches() {
        let mut db = Db::open_in_memory().unwrap();
        db.seed_demo_catalog().unwrap();
        db.upsert_user(555, "RankedOnlyUser", "", "RO", 1420.0, 1280.0)
            .unwrap();

        let m_ranked_done = db
            .create_match(555, 1840595, 1.0, 4, "RANKED", None, 95.0, 1420.0)
            .unwrap();
        db.finish_match(
            m_ranked_done.match_id,
            "WIN",
            Some(1),
            Some(97.0),
            Some(1.0),
            Some(1435.0),
        )
        .unwrap();

        let m_prac_done = db
            .create_match(555, 1840595, 1.0, 4, "PRACTICE", Some("Stream"), 98.0, 1435.0)
            .unwrap();
        db.finish_match(
            m_prac_done.match_id,
            "RESIGN",
            None,
            None,
            None,
            Some(1435.0),
        )
        .unwrap();

        let _m_ranked_ongoing = db
            .create_match(555, 1840595, 1.0, 4, "RANKED", None, 95.0, 1435.0)
            .unwrap();

        let list = db.get_user_matches(555, 30).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0.match_id, m_ranked_done.match_id);
        assert_eq!(list[0].0.mode, "RANKED");
        assert_eq!(list[0].0.result, "WIN");
        assert_eq!(list[0].1.beatmap_id, 1840595);

        let legacy_ladder: UserLadderRow = serde_json::from_value(serde_json::json!({
            "user_id": 1,
            "username": "Old",
            "avatar_url": "",
            "country_code": "RO",
            "keys": 4,
            "rating": 1400.0,
            "rd": 120.0,
            "sigma": 0.06,
            "wins": 5,
            "matches_played": 10,
            "letter_rank": "S",
            "global_rank": 1,
            "skills": {"stream": 10.0, "chordstream": 0.0, "jack": 0.0, "tech": 0.0, "ln": 0.0, "stamina": 0.0}
        }))
        .unwrap();
        assert_eq!(legacy_ladder.user_id, 1);

        let legacy_match: MatchRow = serde_json::from_value(serde_json::json!({
            "match_id": 9,
            "user_id": 1,
            "beatmap_id": 1840595,
            "rate": 1.0,
            "keys": 4,
            "mode": "RANKED",
            "skill_focus": null,
            "target_acc": 95.0,
            "result": "WIN",
            "score_id": 123,
            "accuracy": 96.5,
            "played_rate": 1.0,
            "rating_before": 1400.0,
            "rating_after": 1420.0,
            "created_at": "2026-12-19T00:00:00Z",
            "completed_at": "2026-12-19T00:05:00Z",
            "has_analysis": true
        }))
        .unwrap();
        assert_eq!(legacy_match.match_id, 9);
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
            is_loved: false,
        };
        db.upsert_maps(std::slice::from_ref(&item)).unwrap();
        let row = db.get_map(4242, 1.0).unwrap().unwrap();
        assert_eq!(row.rd, 112.0);
        assert_eq!(row.seed_rating, 1400.0);

        let mut unplayed_recalc = item.clone();
        unplayed_recalc.initial_rating = 1520.0;
        unplayed_recalc.initial_rd = Some(195.0);
        unplayed_recalc.seed_rating = Some(1520.0);
        db.upsert_maps(std::slice::from_ref(&unplayed_recalc))
            .unwrap();
        let row2 = db.get_map(4242, 1.0).unwrap().unwrap();
        assert_eq!(row2.rating, 1520.0);
        assert_eq!(row2.rd, 195.0);
        assert_eq!(row2.seed_rating, 1520.0);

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
        assert!(!legacy_row.is_loved);
    }

    #[test]
    fn binary_persistence_roundtrip_and_ci_search() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("osupvm_db_test_{}.db", unix_now_secs()));
        let _ = std::fs::remove_file(&path);
        {
            let mut db = Db::open(&path).unwrap();
            db.seed_demo_catalog().unwrap();
            let mut loved_map = make_test_map(9_999_001, 1500.0);
            loved_map.is_loved = true;
            let ranked_map = make_test_map(9_999_002, 1500.0);
            db.upsert_maps(&[loved_map, ranked_map]).unwrap();
            db.upsert_user(77, "PersistUser", "https://a.test/u.png", "RO", 1450.0, 1300.0)
                .unwrap();
            let m = db
                .create_match(77, 1840595, 1.0, 4, "RANKED", None, 95.0, 1450.0)
                .unwrap();
            db.finish_match(m.match_id, "WIN", Some(42), Some(96.42), Some(1.0), Some(1468.5))
                .unwrap();
            db.update_user_ladder(
                77,
                4,
                GlickoRating {
                    rating: 1468.5,
                    rd: 132.0,
                    sigma: 0.06,
                },
                true,
            )
            .unwrap();
        }
        {
            let db = Db::open(&path).unwrap();
            assert_eq!(db.map_count().unwrap(), 86);
            assert!(db.get_map(9_999_001, 1.0).unwrap().unwrap().is_loved);
            assert!(!db.get_map(9_999_002, 1.0).unwrap().unwrap().is_loved);
            let lad = db.get_user_ladder(77, 4).unwrap().unwrap();
            assert!((lad.rating - 1468.5).abs() < 1e-4);
            assert_eq!(lad.wins, 1);
            let hist = db.get_user_history(77, 4).unwrap();
            assert_eq!(hist.len(), 1);
            let ms = db.get_user_matches(77, 10).unwrap();
            assert_eq!(ms.len(), 1);
            assert!((ms[0].0.accuracy.unwrap() - 96.42).abs() < 1e-6);

            let search_res = db
                .get_map_leaderboard(4, None, Some("freedom DIVE"), 50)
                .unwrap();
            assert_eq!(search_res.len(), 6);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn contains_ascii_ci_matches_substrings() {
        assert!(contains_ascii_ci("Freedom Dive", b"dive"));
        assert!(contains_ascii_ci("C18H27NO3", b"h27n"));
        assert!(!contains_ascii_ci("Altale", b"freedom"));
        assert!(contains_ascii_ci("Altale", b""));
    }

    fn make_test_map(id: i64, rating: f64) -> MapImportItem {
        MapImportItem {
            beatmap_id: id,
            beatmapset_id: id,
            rate: 1.0,
            keys: 4,
            artist: "Artist".into(),
            title: format!("Map {id}"),
            version: "4K".into(),
            creator: "Mapper".into(),
            od: 8.0,
            bpm: 180.0,
            length_sec: 120.0,
            ln_ratio: 0.1,
            stars: 4.0,
            initial_rating: rating,
            initial_rd: Some(120.0),
            seed_rating: Some(rating),
            dominant_skill: "Stream".into(),
            skills: SkillVector::default(),
            seed_source: "test".into(),
            is_loved: false,
        }
    }

    #[test]
    fn find_candidate_maps_filters_base_rate_and_loved() {
        let mut db = Db::open_in_memory().unwrap();
        let mut loved_1x = make_test_map(5001, 1600.0);
        loved_1x.is_loved = true;
        let mut ranked_12x = make_test_map(5002, 1600.0);
        ranked_12x.rate = 1.2;
        let ranked_1x = make_test_map(5003, 1600.0);
        db.upsert_maps(&[loved_1x, ranked_12x, ranked_1x]).unwrap();

        let all = db
            .find_candidate_maps(4, 1500.0, 1700.0, None, &[], false, false)
            .unwrap();
        assert_eq!(all.len(), 3);

        let pp_only = db
            .find_candidate_maps(4, 1500.0, 1700.0, None, &[], true, true)
            .unwrap();
        assert_eq!(pp_only.len(), 1);
        assert_eq!(pp_only[0].beatmap_id, 5003);
        assert!((pp_only[0].rate - 1.0).abs() < 1e-6);
        assert!(!pp_only[0].is_loved);
    }

    #[test]
    fn find_candidate_maps_centers_on_window_midpoint_when_dense() {
        let mut db = Db::open_in_memory().unwrap();
        let mut items = Vec::with_capacity(603);
        let mut id = 1_000_000i64;
        for r in 1500..=1700 {
            for _ in 0..3 {
                items.push(make_test_map(id, r as f64));
                id += 1;
            }
        }
        db.upsert_maps(&items).unwrap();

        let cands = db
            .find_candidate_maps(4, 1505.0, 1695.0, None, &[], false, false)
            .unwrap();
        assert_eq!(cands.len(), 200);

        let mean = cands.iter().map(|m| m.rating).sum::<f64>() / cands.len() as f64;
        assert!(
            (mean - 1600.0).abs() <= 2.0,
            "expected mean near 1600.0, got {mean}"
        );

        let max_dist = cands
            .iter()
            .map(|m| (m.rating - 1600.0).abs())
            .fold(0.0_f64, f64::max);
        assert!(
            max_dist < 40.0,
            "expected max distance < 40.0, got {max_dist}"
        );

        let below = cands.iter().filter(|m| m.rating < 1600.0).count();
        let above = cands.iter().filter(|m| m.rating > 1600.0).count();
        assert!(below >= 80, "expected >= 80 maps below 1600, got {below}");
        assert!(above >= 80, "expected >= 80 maps above 1600, got {above}");
    }

    #[test]
    fn find_candidate_maps_handles_ties_and_edge_bounds() {
        let mut db = Db::open_in_memory().unwrap();
        let mut items = Vec::with_capacity(300);
        let mut id = 2_000_000i64;
        for _ in 0..150 {
            items.push(make_test_map(id, 1599.0));
            id += 1;
        }
        for _ in 0..150 {
            items.push(make_test_map(id, 1601.0));
            id += 1;
        }
        db.upsert_maps(&items).unwrap();

        // Inverted range returns empty without panicking.
        let inverted = db
            .find_candidate_maps(4, 1700.0, 1500.0, None, &[], false, false)
            .unwrap();
        assert!(inverted.is_empty());

        // Ties split evenly below and above center.
        let tied = db
            .find_candidate_maps(4, 1505.0, 1695.0, None, &[], false, false)
            .unwrap();
        assert_eq!(tied.len(), 200);
        assert_eq!(tied.iter().filter(|m| (m.rating - 1599.0).abs() < 1e-3).count(), 100);
        assert_eq!(tied.iter().filter(|m| (m.rating - 1601.0).abs() < 1e-3).count(), 100);

        // Only maps above midpoint (mid == 0).
        let above_only = db
            .find_candidate_maps(4, 1400.0, 1650.0, None, &[], false, false)
            .unwrap();
        assert_eq!(above_only.len(), 200);
        assert_eq!(above_only.iter().filter(|m| (m.rating - 1599.0).abs() < 1e-3).count(), 150);
        assert_eq!(above_only.iter().filter(|m| (m.rating - 1601.0).abs() < 1e-3).count(), 50);

        // Only maps below midpoint (mid == slice.len()).
        let below_only = db
            .find_candidate_maps(4, 1550.0, 1800.0, None, &[], false, false)
            .unwrap();
        assert_eq!(below_only.len(), 200);
        assert_eq!(below_only.iter().filter(|m| (m.rating - 1601.0).abs() < 1e-3).count(), 150);
        assert_eq!(below_only.iter().filter(|m| (m.rating - 1599.0).abs() < 1e-3).count(), 50);
    }
}
