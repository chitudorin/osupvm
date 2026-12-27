use crate::http_client::{url_encode, HttpClient};
use anyhow::{bail, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use flate2::read::{DeflateDecoder, GzDecoder};
use flate2::write::DeflateEncoder;
use flate2::Compression;
use osupvm_core::db::{
    id_to_mode, id_to_result, mode_to_id, result_to_id, Db, HistoryPoint, MapRow, MatchRow,
    UserLadderRow, UserRow, RANKED_MAP_THRESHOLD, RANKED_USER_THRESHOLD,
};
use osupvm_core::glicko2::{letter_rank, DEFAULT_SIGMA};
use osupvm_core::time::{format_rfc3339, parse_rfc3339_secs, unix_now_secs};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::time::Duration;
use tokio::sync::Mutex;

/// 64 deterministic shards (`beatmap_id % 64`) pack beatmaps in compact binary `B3` format
/// inside Firestore `bytesValue` field `"p"` (<= 64 reads per cold start, zero base64 storage penalty).
pub const NUM_MAP_SHARDS: usize = 64;
/// 16 deterministic shards (`user_id % 16`) pack match history into <= 16 Firestore reads.
pub const NUM_MATCH_SHARDS: usize = 16;

const GZIP_SHARD_PREFIX: &str = "gz:";
const B2_MAGIC: &[u8; 2] = b"B2";
const B3_MAGIC: &[u8; 2] = b"B3";
const U2_MAGIC: &[u8; 2] = b"U2";
const MS2_MAGIC: &[u8; 3] = b"MS2";

pub fn map_shard_of(beatmap_id: i64) -> usize {
    (beatmap_id.unsigned_abs() % (NUM_MAP_SHARDS as u64)) as usize
}

pub fn match_shard_of(user_id: i64) -> usize {
    (user_id.unsigned_abs() % (NUM_MATCH_SHARDS as u64)) as usize
}

// ============================================================================
// Varint & compact binary helpers
// ============================================================================

#[inline]
fn put_uvarint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(((v as u8) & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
fn put_svarint(out: &mut Vec<u8>, v: i64) {
    let zz = ((v << 1) ^ (v >> 63)) as u64;
    put_uvarint(out, zz);
}

#[inline]
fn put_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    put_uvarint(out, b.len() as u64);
    out.extend_from_slice(b);
}

struct BinReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn u8(&mut self) -> Result<u8> {
        if self.pos >= self.buf.len() {
            bail!("unexpected EOF");
        }
        let v = self.buf[self.pos];
        self.pos += 1;
        Ok(v)
    }
    fn f32(&mut self) -> Result<f32> {
        if self.pos + 4 > self.buf.len() {
            bail!("unexpected EOF");
        }
        let v = f32::from_le_bytes(self.buf[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        Ok(v)
    }
    fn f64(&mut self) -> Result<f64> {
        if self.pos + 8 > self.buf.len() {
            bail!("unexpected EOF");
        }
        let v = f64::from_le_bytes(self.buf[self.pos..self.pos + 8].try_into().unwrap());
        self.pos += 8;
        Ok(v)
    }
    fn uvarint(&mut self) -> Result<u64> {
        let mut res = 0u64;
        let mut shift = 0u32;
        loop {
            let b = self.u8()?;
            res |= ((b & 0x7f) as u64) << shift;
            if (b & 0x80) == 0 {
                return Ok(res);
            }
            shift += 7;
            if shift >= 70 {
                bail!("varint overflow");
            }
        }
    }
    fn svarint(&mut self) -> Result<i64> {
        let zz = self.uvarint()?;
        Ok(((zz >> 1) as i64) ^ -((zz & 1) as i64))
    }
    fn str(&mut self) -> Result<String> {
        let len = self.uvarint()? as usize;
        if self.pos + len > self.buf.len() {
            bail!("unexpected EOF reading string");
        }
        let s = String::from_utf8_lossy(&self.buf[self.pos..self.pos + len]).into_owned();
        self.pos += len;
        Ok(s)
    }
}

fn deflate_best(raw: &[u8]) -> Result<Vec<u8>> {
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
    enc.write_all(raw)?;
    Ok(enc.finish()?)
}

fn inflate_bytes(data: &[u8]) -> Result<Vec<u8>> {
    let mut dec = DeflateDecoder::new(data);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)?;
    Ok(out)
}

#[inline]
fn is_near_int(v: f64) -> bool {
    v.is_finite() && (v - v.round()).abs() < 1e-4 && v >= 0.0 && v <= 100_000.0
}

// ============================================================================
// Binary Format B3: Map Shards (stored in Firestore bytesValue "p")
// (B2 legacy reader retained for seamless cold-start migration)
// ============================================================================

pub fn encode_shard_b3(rows: &[MapRow]) -> Result<Vec<u8>> {
    let mut by_bid: BTreeMap<i64, Vec<&MapRow>> = BTreeMap::new();
    let mut src_table: Vec<String> = Vec::new();
    let mut src_map: BTreeMap<&str, u8> = BTreeMap::new();

    for r in rows {
        by_bid.entry(r.beatmap_id).or_default().push(r);
        if !src_map.contains_key(r.seed_source.as_str()) && src_table.len() < 255 {
            let id = src_table.len() as u8;
            src_map.insert(r.seed_source.as_str(), id);
            src_table.push(r.seed_source.clone());
        }
    }

    let mut raw = Vec::with_capacity(rows.len() * 23 + 64);
    put_uvarint(&mut raw, src_table.len() as u64);
    for s in &src_table {
        put_str(&mut raw, s);
    }

    put_uvarint(&mut raw, by_bid.len() as u64);
    let mut prev_bid = 0i64;
    let mut prev_bsid = 0i64;

    for (bid, mut rates) in by_bid {
        rates.sort_unstable_by(|a, b| a.rate.total_cmp(&b.rate));
        let first = rates[0];
        let rate0 = if first.rate > 0.01 { first.rate } else { 1.0 };

        put_svarint(&mut raw, bid - prev_bid);
        prev_bid = bid;
        put_svarint(&mut raw, first.beatmapset_id - prev_bsid);
        prev_bsid = first.beatmapset_id;

        let od_x10 = (first.od * 10.0).round().clamp(0.0, 127.0) as u8;
        let keys_od = (if first.keys == 7 { 0x80 } else { 0 }) | od_x10;
        raw.push(keys_od);

        let base_bpm_x10 = ((first.bpm / rate0) * 10.0).round().clamp(0.0, 65535.0) as u64;
        let base_len_x10 = ((first.length_sec * rate0) * 10.0)
            .round()
            .clamp(0.0, 65535.0) as u64;
        let ln_x1000 = (first.ln_ratio * 1000.0).round().clamp(0.0, 1000.0) as u64;
        put_uvarint(&mut raw, base_bpm_x10);
        put_uvarint(&mut raw, base_len_x10);
        put_uvarint(&mut raw, ln_x1000);

        put_str(&mut raw, &first.artist);
        put_str(&mut raw, &first.title);
        put_str(&mut raw, &first.version);
        put_str(&mut raw, &first.creator);

        put_uvarint(&mut raw, rates.len() as u64);
        let mut prev_rating_int = 0i64;
        for rm in rates {
            let has_sigma = (rm.sigma - DEFAULT_SIGMA).abs() > 1e-4;
            let eff_seed = if rm.seed_rating > 0.0 {
                rm.seed_rating
            } else {
                rm.rating
            };
            let has_seed = (eff_seed - rm.rating).abs() > 1e-2;
            let has_stats = rm.wins != 0 || rm.matches_played != 0;
            let int_rating = is_near_int(rm.rating);
            let int_rd = is_near_int(rm.rd);
            let int_seed = is_near_int(eff_seed);

            let mut flags = 0u8;
            if has_sigma {
                flags |= 1 << 0;
            }
            if has_seed {
                flags |= 1 << 1;
            }
            if has_stats {
                flags |= 1 << 2;
            }
            if int_rating {
                flags |= 1 << 3;
            }
            if int_rd {
                flags |= 1 << 4;
            }
            if int_seed {
                flags |= 1 << 5;
            }
            raw.push(flags);

            let rate_bp = (rm.rate * 100.0).round().clamp(1.0, 255.0) as u8;
            raw.push(rate_bp);
            let stars_bp = (rm.stars * 100.0).round().clamp(0.0, 65535.0) as u64;
            put_uvarint(&mut raw, stars_bp);

            let src_id = src_map.get(rm.seed_source.as_str()).copied().unwrap_or(0);
            raw.push(src_id);

            if int_rating {
                let ri = rm.rating.round() as i64;
                put_svarint(&mut raw, ri - prev_rating_int);
                prev_rating_int = ri;
            } else {
                raw.extend_from_slice(&(rm.rating as f32).to_le_bytes());
                prev_rating_int = rm.rating.round() as i64;
            }
            if int_rd {
                put_uvarint(&mut raw, rm.rd.round() as u64);
            } else {
                raw.extend_from_slice(&(rm.rd as f32).to_le_bytes());
            }
            if has_sigma {
                let sig_x10000 = (rm.sigma * 10_000.0).round().clamp(0.0, 65535.0) as u64;
                put_uvarint(&mut raw, sig_x10000);
            }
            if has_seed {
                if int_seed {
                    put_svarint(&mut raw, eff_seed.round() as i64 - prev_rating_int);
                } else {
                    raw.extend_from_slice(&(eff_seed as f32).to_le_bytes());
                }
            }
            if has_stats {
                put_uvarint(&mut raw, rm.wins.max(0) as u64);
                put_uvarint(&mut raw, rm.matches_played.max(0) as u64);
            }
        }
    }

    let compressed = deflate_best(&raw)?;
    let mut out = Vec::with_capacity(2 + compressed.len());
    out.extend_from_slice(B3_MAGIC);
    out.extend_from_slice(&compressed);
    Ok(out)
}

fn decode_shard_binary(body: &[u8], has_legacy_dom: bool) -> Result<Vec<MapRow>> {
    let raw = inflate_bytes(body)?;
    let mut r = BinReader::new(&raw);

    let src_count = r.uvarint()? as usize;
    let mut src_table = Vec::with_capacity(src_count);
    for _ in 0..src_count {
        src_table.push(r.str()?);
    }

    let bm_count = r.uvarint()? as usize;
    let mut out = Vec::with_capacity(bm_count * 6);
    let mut prev_bid = 0i64;
    let mut prev_bsid = 0i64;

    for _ in 0..bm_count {
        let bid = prev_bid + r.svarint()?;
        prev_bid = bid;
        let bsid = prev_bsid + r.svarint()?;
        prev_bsid = bsid;

        let keys_od = r.u8()?;
        let keys = if (keys_od & 0x80) != 0 { 7 } else { 4 };
        let od = ((keys_od & 0x7f) as f64) / 10.0;

        let base_bpm = (r.uvarint()? as f64) / 10.0;
        let base_len = (r.uvarint()? as f64) / 10.0;
        let ln_ratio = (r.uvarint()? as f64) / 1000.0;

        let artist = r.str()?;
        let title = r.str()?;
        let version = r.str()?;
        let creator = r.str()?;

        let rate_count = r.uvarint()? as usize;
        let mut prev_rating_int = 0i64;
        for _ in 0..rate_count {
            let flags = r.u8()?;
            let has_sigma = (flags & (1 << 0)) != 0;
            let has_seed = (flags & (1 << 1)) != 0;
            let has_stats = (flags & (1 << 2)) != 0;
            let int_rating = (flags & (1 << 3)) != 0;
            let int_rd = (flags & (1 << 4)) != 0;
            let int_seed = (flags & (1 << 5)) != 0;

            let rate_bp = r.u8()?;
            let rate = (rate_bp as f64) / 100.0;
            let stars = (r.uvarint()? as f64) / 100.0;
            if has_legacy_dom {
                let _legacy_dom = r.u8()?;
            }
            let src_id = r.u8()? as usize;

            let rating = if int_rating {
                let ri = prev_rating_int + r.svarint()?;
                prev_rating_int = ri;
                ri as f64
            } else {
                let v = r.f32()? as f64;
                prev_rating_int = v.round() as i64;
                v
            };
            let rd = if int_rd {
                r.uvarint()? as f64
            } else {
                r.f32()? as f64
            };
            let sigma = if has_sigma {
                (r.uvarint()? as f64) / 10_000.0
            } else {
                DEFAULT_SIGMA
            };
            let seed_rating = if has_seed {
                if int_seed {
                    (prev_rating_int + r.svarint()?) as f64
                } else {
                    r.f32()? as f64
                }
            } else {
                rating
            };
            let (wins, mp) = if has_stats {
                (r.uvarint()? as i64, r.uvarint()? as i64)
            } else {
                (0, 0)
            };

            let bpm = (base_bpm * rate * 10.0).round() / 10.0;
            let length_sec = if rate > 0.0 {
                (base_len / rate * 10.0).round() / 10.0
            } else {
                base_len
            };
            let seed_source = src_table
                .get(src_id)
                .cloned()
                .unwrap_or_else(|| "builtin".into());

            out.push(MapRow {
                beatmap_id: bid,
                beatmapset_id: bsid,
                rate,
                keys,
                artist: artist.clone(),
                title: title.clone(),
                version: version.clone(),
                creator: creator.clone(),
                od,
                bpm,
                length_sec,
                ln_ratio,
                stars,
                seed_source,
                rating,
                seed_rating,
                rd,
                sigma,
                wins,
                matches_played: mp,
                letter_rank: letter_rank(rating, mp, RANKED_MAP_THRESHOLD).to_string(),
            });
        }
    }
    Ok(out)
}

pub fn decode_shard_b3(data: &[u8]) -> Result<Vec<MapRow>> {
    if data.len() < 2 || &data[..2] != B3_MAGIC {
        bail!("invalid B3 shard header");
    }
    decode_shard_binary(&data[2..], false)
}

pub fn decode_shard_b2(data: &[u8]) -> Result<Vec<MapRow>> {
    if data.len() < 2 || &data[..2] != B2_MAGIC {
        bail!("invalid B2 shard header");
    }
    decode_shard_binary(&data[2..], true)
}

pub fn decode_shard_payload(raw: &str) -> Result<Vec<MapRow>> {
    if let Some(b64) = raw.strip_prefix(GZIP_SHARD_PREFIX) {
        let gz = BASE64.decode(b64)?;
        let mut decoder = GzDecoder::new(gz.as_slice());
        let mut json_bytes = Vec::new();
        decoder.read_to_end(&mut json_bytes)?;
        Ok(serde_json::from_slice(&json_bytes)?)
    } else {
        Ok(serde_json::from_str(raw)?)
    }
}

pub fn decode_shard_field(field: &FsFieldData) -> Result<Vec<MapRow>> {
    match field {
        FsFieldData::Bytes(b) => {
            if b.starts_with(B3_MAGIC) {
                decode_shard_b3(b)
            } else if b.starts_with(B2_MAGIC) {
                decode_shard_b2(b)
            } else {
                let s = String::from_utf8_lossy(b);
                decode_shard_payload(&s)
            }
        }
        FsFieldData::Str(s) => decode_shard_payload(s),
    }
}

// ============================================================================
// Binary Format U2: User Snapshots (deduplicated metadata + delta timestamps)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSnapshot {
    pub user: UserRow,
    pub ladder_4k: Option<UserLadderRow>,
    pub ladder_7k: Option<UserLadderRow>,
    pub history_4k: Vec<HistoryPoint>,
    pub history_7k: Vec<HistoryPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchSnapshot {
    pub match_row: MatchRow,
}

pub fn encode_user_u2(snap: &UserSnapshot) -> Result<Vec<u8>> {
    let mut raw = Vec::with_capacity(256);
    put_svarint(&mut raw, snap.user.user_id);
    put_str(&mut raw, &snap.user.username);
    put_str(&mut raw, &snap.user.avatar_url);
    put_str(&mut raw, &snap.user.country_code);
    let mut flags = 0u8;
    if snap.user.banned {
        flags |= 1 << 0;
    }
    if snap.ladder_4k.is_some() {
        flags |= 1 << 1;
    }
    if snap.ladder_7k.is_some() {
        flags |= 1 << 2;
    }
    raw.push(flags);

    for lad in [&snap.ladder_4k, &snap.ladder_7k].into_iter().flatten() {
        raw.extend_from_slice(&lad.rating.to_le_bytes());
        raw.extend_from_slice(&lad.rd.to_le_bytes());
        raw.extend_from_slice(&lad.sigma.to_le_bytes());
        put_uvarint(&mut raw, lad.wins.max(0) as u64);
        put_uvarint(&mut raw, lad.matches_played.max(0) as u64);
    }

    for hist in [&snap.history_4k, &snap.history_7k] {
        put_uvarint(&mut raw, hist.len() as u64);
        let mut prev_ts = 0i64;
        let mut prev_mp = 0i64;
        for pt in hist {
            let ts = parse_rfc3339_secs(&pt.timestamp).unwrap_or(0);
            put_svarint(&mut raw, ts - prev_ts);
            prev_ts = ts;
            raw.extend_from_slice(&(pt.rating as f32).to_le_bytes());
            raw.extend_from_slice(&(pt.rd as f32).to_le_bytes());
            put_svarint(&mut raw, pt.matches_played - prev_mp);
            prev_mp = pt.matches_played;
        }
    }

    let compressed = deflate_best(&raw)?;
    let mut out = Vec::with_capacity(2 + compressed.len());
    out.extend_from_slice(U2_MAGIC);
    out.extend_from_slice(&compressed);
    Ok(out)
}

pub fn decode_user_u2(data: &[u8]) -> Result<UserSnapshot> {
    if data.len() < 2 || &data[..2] != U2_MAGIC {
        bail!("invalid U2 user header");
    }
    let raw = inflate_bytes(&data[2..])?;
    let mut r = BinReader::new(&raw);

    let user_id = r.svarint()?;
    let username = r.str()?;
    let avatar_url = r.str()?;
    let country_code = r.str()?;
    let flags = r.u8()?;
    let banned = (flags & (1 << 0)) != 0;

    let read_lad = |r: &mut BinReader<'_>, keys: u8| -> Result<UserLadderRow> {
        let rating = r.f64()?;
        let rd = r.f64()?;
        let sigma = r.f64()?;
        let wins = r.uvarint()? as i64;
        let matches_played = r.uvarint()? as i64;
        Ok(UserLadderRow {
            user_id,
            username: username.clone(),
            avatar_url: avatar_url.clone(),
            country_code: country_code.clone(),
            keys,
            rating,
            rd,
            sigma,
            wins,
            matches_played,
            letter_rank: letter_rank(rating, matches_played, RANKED_USER_THRESHOLD).to_string(),
            global_rank: None,
        })
    };

    let ladder_4k = if (flags & (1 << 1)) != 0 {
        Some(read_lad(&mut r, 4)?)
    } else {
        None
    };
    let ladder_7k = if (flags & (1 << 2)) != 0 {
        Some(read_lad(&mut r, 7)?)
    } else {
        None
    };

    let read_hist = |r: &mut BinReader<'_>| -> Result<Vec<HistoryPoint>> {
        let n = r.uvarint()? as usize;
        let mut h = Vec::with_capacity(n);
        let mut prev_ts = 0i64;
        let mut prev_mp = 0i64;
        for _ in 0..n {
            let ts = prev_ts + r.svarint()?;
            prev_ts = ts;
            let rating = r.f32()? as f64;
            let rd = r.f32()? as f64;
            let mp = prev_mp + r.svarint()?;
            prev_mp = mp;
            h.push(HistoryPoint {
                timestamp: format_rfc3339(ts),
                rating,
                rd,
                matches_played: mp,
            });
        }
        Ok(h)
    };

    let history_4k = read_hist(&mut r)?;
    let history_7k = read_hist(&mut r)?;

    Ok(UserSnapshot {
        user: UserRow {
            user_id,
            username,
            avatar_url,
            country_code,
            banned,
        },
        ladder_4k,
        ladder_7k,
        history_4k,
        history_7k,
    })
}

pub fn decode_user_field(field: &FsFieldData) -> Result<UserSnapshot> {
    match field {
        FsFieldData::Bytes(b) if b.starts_with(U2_MAGIC) => decode_user_u2(b),
        FsFieldData::Bytes(b) => Ok(serde_json::from_slice(b)?),
        FsFieldData::Str(s) => Ok(serde_json::from_str(s)?),
    }
}

// ============================================================================
// Binary Format MS2: Match Shards (16 shards by user_id % 16)
// ============================================================================

pub fn encode_match_shard_ms2(rows: &[MatchRow]) -> Result<Vec<u8>> {
    let mut sorted: Vec<&MatchRow> = rows.iter().collect();
    sorted.sort_unstable_by_key(|m| m.match_id);

    let mut raw = Vec::with_capacity(sorted.len() * 28 + 16);
    put_uvarint(&mut raw, sorted.len() as u64);
    let mut prev_mid = 0i64;
    let mut prev_uid = 0i64;
    let mut prev_bid = 0i64;
    let mut prev_ts = 0i64;

    for m in sorted {
        put_svarint(&mut raw, m.match_id - prev_mid);
        prev_mid = m.match_id;
        put_svarint(&mut raw, m.user_id - prev_uid);
        prev_uid = m.user_id;
        put_svarint(&mut raw, m.beatmap_id - prev_bid);
        prev_bid = m.beatmap_id;
        let created = parse_rfc3339_secs(&m.created_at).unwrap_or(0);
        put_svarint(&mut raw, created - prev_ts);
        prev_ts = created;

        let mut flags = 0u8;
        if m.keys == 7 {
            flags |= 1 << 0;
        }
        if mode_to_id(&m.mode) == 1 {
            flags |= 1 << 1;
        }
        if m.score_id.is_some() {
            flags |= 1 << 3;
        }
        if m.accuracy.is_some() {
            flags |= 1 << 4;
        }
        if m.played_rate.is_some() {
            flags |= 1 << 5;
        }
        if m.rating_after.is_some() {
            flags |= 1 << 6;
        }
        if m.completed_at.is_some() {
            flags |= 1 << 7;
        }
        raw.push(flags);
        raw.push(result_to_id(&m.result));
        put_uvarint(&mut raw, (m.rate * 100.0).round().clamp(1.0, 500.0) as u64);
        put_uvarint(&mut raw, (m.target_acc * 100.0).round().clamp(0.0, 10_000.0) as u64);
        raw.extend_from_slice(&(m.rating_before as f32).to_le_bytes());

        if let Some(sid) = m.score_id {
            put_svarint(&mut raw, sid);
        }
        if let Some(acc) = m.accuracy {
            put_uvarint(&mut raw, (acc * 100.0).round().clamp(0.0, 10_000.0) as u64);
        }
        if let Some(pr) = m.played_rate {
            put_uvarint(&mut raw, (pr * 100.0).round().clamp(1.0, 500.0) as u64);
        }
        if let Some(ra) = m.rating_after {
            raw.extend_from_slice(&(ra as f32).to_le_bytes());
        }
        if let Some(ref ca) = m.completed_at {
            let done_ts = parse_rfc3339_secs(ca).unwrap_or(created);
            put_svarint(&mut raw, done_ts - created);
        }
    }

    let compressed = deflate_best(&raw)?;
    let mut out = Vec::with_capacity(3 + compressed.len());
    out.extend_from_slice(MS2_MAGIC);
    out.extend_from_slice(&compressed);
    Ok(out)
}

pub fn decode_match_shard_ms2(data: &[u8]) -> Result<Vec<MatchRow>> {
    if data.len() < 3 || &data[..3] != MS2_MAGIC {
        bail!("invalid MS2 match shard header");
    }
    let raw = inflate_bytes(&data[3..])?;
    let mut r = BinReader::new(&raw);

    let count = r.uvarint()? as usize;
    let mut out = Vec::with_capacity(count);
    let mut prev_mid = 0i64;
    let mut prev_uid = 0i64;
    let mut prev_bid = 0i64;
    let mut prev_ts = 0i64;

    for _ in 0..count {
        let match_id = prev_mid + r.svarint()?;
        prev_mid = match_id;
        let user_id = prev_uid + r.svarint()?;
        prev_uid = user_id;
        let beatmap_id = prev_bid + r.svarint()?;
        prev_bid = beatmap_id;
        let created = prev_ts + r.svarint()?;
        prev_ts = created;

        let flags = r.u8()?;
        let keys = if (flags & (1 << 0)) != 0 { 7 } else { 4 };
        let mode = id_to_mode(if (flags & (1 << 1)) != 0 { 1 } else { 0 }).to_string();
        let result = id_to_result(r.u8()?).to_string();
        let rate = (r.uvarint()? as f64) / 100.0;
        let target_acc = (r.uvarint()? as f64) / 100.0;
        let rating_before = r.f32()? as f64;

        if (flags & (1 << 2)) != 0 {
            let _legacy_skill_focus = r.u8()?;
        }
        let score_id = if (flags & (1 << 3)) != 0 {
            Some(r.svarint()?)
        } else {
            None
        };
        let accuracy = if (flags & (1 << 4)) != 0 {
            Some((r.uvarint()? as f64) / 100.0)
        } else {
            None
        };
        let played_rate = if (flags & (1 << 5)) != 0 {
            Some((r.uvarint()? as f64) / 100.0)
        } else {
            None
        };
        let rating_after = if (flags & (1 << 6)) != 0 {
            Some(r.f32()? as f64)
        } else {
            None
        };
        let completed_at = if (flags & (1 << 7)) != 0 {
            Some(format_rfc3339(created + r.svarint()?))
        } else {
            None
        };

        out.push(MatchRow {
            match_id,
            user_id,
            beatmap_id,
            rate,
            keys,
            mode,
            target_acc,
            result,
            score_id,
            accuracy,
            played_rate,
            rating_before,
            rating_after,
            created_at: format_rfc3339(created),
            completed_at,
        });
    }
    Ok(out)
}

// ============================================================================
// Typed lightweight Firestore REST response structs (no Value DOM trees!)
// ============================================================================

pub enum FsFieldData {
    Bytes(Vec<u8>),
    Str(String),
}

#[derive(Deserialize)]
struct FsVal {
    #[serde(rename = "bytesValue")]
    bytes_value: Option<String>,
    #[serde(rename = "stringValue")]
    string_value: Option<String>,
}

#[derive(Deserialize)]
struct FsFields {
    p: Option<FsVal>,
    payload: Option<FsVal>,
}

#[derive(Deserialize)]
struct FsDoc {
    name: Option<String>,
    fields: Option<FsFields>,
}

#[derive(Deserialize)]
struct ListDocsResp {
    #[serde(default)]
    documents: Vec<FsDoc>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

struct MetadataToken {
    access_token: String,
    expires_at_secs: i64,
}

#[derive(Deserialize)]
struct MetadataTokenResp {
    access_token: String,
    expires_in: i64,
}

pub struct FirestoreStore {
    http: HttpClient,
    project: String,
    database: String,
    token: Mutex<Option<MetadataToken>>,
}

impl FirestoreStore {
    pub fn from_env() -> Option<Self> {
        let project = std::env::var("FIRESTORE_PROJECT")
            .ok()
            .filter(|s| !s.is_empty())?;
        let database = std::env::var("FIRESTORE_DATABASE")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "osupvm-db".into());
        let http = HttpClient::new(Duration::from_secs(20), "osuPvM-Firestore/0.2");
        Some(Self {
            http,
            project,
            database,
            token: Mutex::new(None),
        })
    }

    fn base_url(&self) -> String {
        format!(
            "https://firestore.googleapis.com/v1/projects/{}/databases/{}/documents",
            self.project, self.database
        )
    }

    async fn access_token(&self) -> Result<String> {
        let mut guard = self.token.lock().await;
        if let Some(ref t) = *guard {
            if t.expires_at_secs > unix_now_secs() + 60 {
                return Ok(t.access_token.clone());
            }
        }
        let res = self
            .http
            .get(
                "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token",
                None,
                &[("Metadata-Flavor", "Google")],
            )
            .await?;
        if !res.is_success() {
            bail!("GCP metadata token failed: HTTP {}", res.status);
        }
        let body: MetadataTokenResp = res.json()?;
        let tok = body.access_token.clone();
        *guard = Some(MetadataToken {
            access_token: body.access_token,
            expires_at_secs: unix_now_secs() + body.expires_in,
        });
        Ok(tok)
    }

    async fn for_each_collection_doc<F>(
        &self,
        collection: &str,
        page_size: usize,
        mut on_doc: F,
    ) -> Result<()>
    where
        F: FnMut(String, FsFieldData) -> Result<()>,
    {
        let token = self.access_token().await?;
        let mut page_token: Option<String> = None;

        loop {
            let mut url = format!(
                "{}/{collection}?pageSize={page_size}&mask.fieldPaths=p&mask.fieldPaths=payload",
                self.base_url()
            );
            if let Some(ref pt) = page_token {
                url.push_str("&pageToken=");
                url.push_str(&url_encode(pt));
            }
            let res = self.http.get(&url, Some(&token), &[]).await?;
            if res.status.as_u16() == 404 {
                break;
            }
            if !res.is_success() {
                bail!("Firestore list {collection} failed: HTTP {}", res.status);
            }
            let parsed: ListDocsResp = res.json()?;
            for doc in parsed.documents {
                let doc_id = doc
                    .name
                    .as_deref()
                    .and_then(|n| n.rsplit('/').next())
                    .unwrap_or("")
                    .to_string();
                let Some(fields) = doc.fields else { continue };
                let data = if let Some(v) = fields.p {
                    if let Some(b64) = v.bytes_value {
                        BASE64.decode(&b64).ok().map(FsFieldData::Bytes)
                    } else {
                        v.string_value.map(FsFieldData::Str)
                    }
                } else if let Some(v) = fields.payload {
                    if let Some(b64) = v.bytes_value {
                        BASE64.decode(&b64).ok().map(FsFieldData::Bytes)
                    } else {
                        v.string_value.map(FsFieldData::Str)
                    }
                } else {
                    None
                };
                if let Some(fd) = data {
                    on_doc(doc_id, fd)?;
                }
            }
            page_token = parsed.next_page_token;
            if page_token.is_none() {
                break;
            }
        }
        Ok(())
    }

    async fn patch_bytes_doc(&self, collection: &str, doc_id: &str, raw_bytes: &[u8]) -> Result<()> {
        let token = self.access_token().await?;
        let url = format!("{}/{collection}/{doc_id}", self.base_url());
        let b64 = BASE64.encode(raw_bytes);
        let body = json!({
            "fields": {
                "p": { "bytesValue": b64 }
            }
        });
        let res = self.http.patch_json(&url, Some(&token), &body).await?;
        if !res.is_success() {
            bail!(
                "Firestore write {collection}/{doc_id} failed: HTTP {} {}",
                res.status,
                res.text()
            );
        }
        Ok(())
    }

    async fn delete_document(&self, collection: &str, doc_id: &str) -> Result<()> {
        let token = self.access_token().await?;
        let url = format!("{}/{collection}/{doc_id}", self.base_url());
        let _ = self.http.delete(&url, Some(&token)).await?;
        Ok(())
    }

    /// Hydrate local arena Db from Cloud Firestore on startup.
    /// Streams `map_shards` (pageSize=8), `users` (pageSize=64), and `match_shards` (pageSize=8)
    /// directly into the compact arena, auto-migrates legacy `maps/*` and `matches/*` docs,
    /// and returns any map shard indices still stored in pre-B3 format for one-time rewrite.
    pub async fn hydrate_db(
        &self,
        db: &mut Db,
        dev_mode: bool,
    ) -> Result<(usize, usize, usize, Vec<usize>)> {
        db.set_defer_save(true);
        let result = self.hydrate_db_inner(db, dev_mode).await;
        db.set_defer_save(false);
        if result.is_ok() {
            db.save_if_persistent()?;
        }
        result
    }

    async fn hydrate_db_inner(
        &self,
        db: &mut Db,
        dev_mode: bool,
    ) -> Result<(usize, usize, usize, Vec<usize>)> {
        // 1. Stream sharded maps (at most 64 Firestore reads)
        let mut maps_restored = 0usize;
        let mut legacy_map_shards = BTreeSet::new();
        self.for_each_collection_doc("map_shards", 8, |doc_id, field| {
            let is_b3 = matches!(&field, FsFieldData::Bytes(b) if b.starts_with(B3_MAGIC));
            if let Ok(mut rows) = decode_shard_field(&field) {
                if !dev_mode {
                    rows.retain(|r| r.seed_source != "demo-seed");
                }
                if !is_b3 {
                    if let Some(s) = doc_id
                        .strip_prefix("shard_")
                        .and_then(|n| n.parse::<usize>().ok())
                        .filter(|&n| n < NUM_MAP_SHARDS)
                    {
                        legacy_map_shards.insert(s);
                    } else {
                        for r in &rows {
                            legacy_map_shards.insert(map_shard_of(r.beatmap_id));
                        }
                    }
                }
                if !rows.is_empty() {
                    maps_restored += db.restore_map_rows(&rows)?;
                }
            }
            Ok(())
        })
        .await?;

        // 2. One-time auto-migration of legacy unsharded `maps/{beatmap_id}` documents
        let mut legacy_map_ids = Vec::new();
        let mut touched_map_shards = BTreeSet::new();
        let mut legacy_map_rows = Vec::new();
        self.for_each_collection_doc("maps", 100, |doc_id, field| {
            legacy_map_ids.push(doc_id);
            if let FsFieldData::Str(ref s) = field {
                if let Ok(rates) = serde_json::from_str::<Vec<MapRow>>(s) {
                    if !dev_mode && rates.first().is_some_and(|r| r.seed_source == "demo-seed") {
                        return Ok(());
                    }
                    if let Some(first) = rates.first() {
                        touched_map_shards.insert(map_shard_of(first.beatmap_id));
                    }
                    legacy_map_rows.extend(rates);
                }
            }
            Ok(())
        })
        .await?;
        if !legacy_map_ids.is_empty() {
            if !legacy_map_rows.is_empty() {
                maps_restored += db.restore_map_rows(&legacy_map_rows)?;
            }
            for shard in touched_map_shards {
                let rows = db.get_maps_in_shard(shard, NUM_MAP_SHARDS)?;
                if let Err(e) = self.save_map_shard(shard, &rows).await {
                    tracing::warn!("Legacy migration shard_{shard:02} write failed: {e}");
                } else {
                    legacy_map_shards.remove(&shard);
                }
            }
            for doc_id in legacy_map_ids {
                let _ = self.delete_document("maps", &doc_id).await;
            }
            tracing::info!("Migrated legacy maps/* into B3 binary map_shards");
        }

        // 3. Stream users
        let mut users_restored = 0usize;
        self.for_each_collection_doc("users", 64, |_, field| {
            if let Ok(snap) = decode_user_field(&field) {
                if db
                    .restore_user_snapshot(
                        &snap.user,
                        snap.ladder_4k.as_ref(),
                        snap.ladder_7k.as_ref(),
                        &snap.history_4k,
                        &snap.history_7k,
                    )
                    .is_ok()
                {
                    users_restored += 1;
                }
            }
            Ok(())
        })
        .await?;

        // 4. Stream sharded matches (at most 16 Firestore reads)
        let mut matches_restored = 0usize;
        self.for_each_collection_doc("match_shards", 8, |_, field| {
            if let FsFieldData::Bytes(ref b) = field {
                if let Ok(rows) = decode_match_shard_ms2(b) {
                    for m in rows {
                        if db.restore_match_snapshot(&m).is_ok() {
                            matches_restored += 1;
                        }
                    }
                }
            }
            Ok(())
        })
        .await?;

        // 5. One-time auto-migration of legacy unsharded `matches/{id}` documents
        let mut legacy_match_ids = Vec::new();
        let mut touched_match_shards = BTreeSet::new();
        self.for_each_collection_doc("matches", 100, |doc_id, field| {
            legacy_match_ids.push(doc_id);
            if let FsFieldData::Str(ref s) = field {
                if let Ok(snap) = serde_json::from_str::<MatchSnapshot>(s) {
                    touched_match_shards.insert(match_shard_of(snap.match_row.user_id));
                    if db.restore_match_snapshot(&snap.match_row).is_ok() {
                        matches_restored += 1;
                    }
                }
            }
            Ok(())
        })
        .await?;
        if !legacy_match_ids.is_empty() {
            for shard in touched_match_shards {
                let rows = db.get_matches_in_shard(shard, NUM_MATCH_SHARDS)?;
                if let Err(e) = self.save_match_shard(shard, &rows).await {
                    tracing::warn!("Legacy match shard_{shard:02} write failed: {e}");
                }
            }
            for doc_id in legacy_match_ids {
                let _ = self.delete_document("matches", &doc_id).await;
            }
            tracing::info!("Migrated legacy matches/* into MS2 binary match_shards");
        }

        Ok((
            users_restored,
            maps_restored,
            matches_restored,
            legacy_map_shards.into_iter().collect(),
        ))
    }

    pub async fn save_map_shard(&self, shard: usize, rows: &[MapRow]) -> Result<()> {
        let doc_id = format!("shard_{shard:02}");
        if rows.is_empty() {
            let _ = self.delete_document("map_shards", &doc_id).await;
            return Ok(());
        }
        let encoded = encode_shard_b3(rows)?;
        self.patch_bytes_doc("map_shards", &doc_id, &encoded).await
    }

    pub async fn save_map_shard_bytes(&self, shard: usize, encoded: &[u8]) -> Result<()> {
        let doc_id = format!("shard_{shard:02}");
        if encoded.is_empty() {
            let _ = self.delete_document("map_shards", &doc_id).await;
            return Ok(());
        }
        self.patch_bytes_doc("map_shards", &doc_id, encoded).await
    }

    pub async fn save_user_snapshot(&self, snap: &UserSnapshot) -> Result<()> {
        let encoded = encode_user_u2(snap)?;
        self.patch_bytes_doc("users", &snap.user.user_id.to_string(), &encoded)
            .await
    }

    pub async fn save_match_shard(&self, shard: usize, rows: &[MatchRow]) -> Result<()> {
        let doc_id = format!("shard_{shard:02}");
        if rows.is_empty() {
            let _ = self.delete_document("match_shards", &doc_id).await;
            return Ok(());
        }
        let encoded = encode_match_shard_ms2(rows)?;
        self.patch_bytes_doc("match_shards", &doc_id, &encoded)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;

    fn legacy_encode_gz_b64(rows: &[MapRow]) -> String {
        let json_bytes = serde_json::to_vec(rows).unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&json_bytes).unwrap();
        let gz = encoder.finish().unwrap();
        format!("{GZIP_SHARD_PREFIX}{}", BASE64.encode(gz))
    }

    fn legacy_encode_b2(rows: &[MapRow]) -> Vec<u8> {
        let mut raw = Vec::new();
        put_uvarint(&mut raw, 1);
        put_str(&mut raw, &rows[0].seed_source);
        put_uvarint(&mut raw, rows.len() as u64);
        let mut prev_bid = 0i64;
        let mut prev_bsid = 0i64;
        for rm in rows {
            put_svarint(&mut raw, rm.beatmap_id - prev_bid);
            prev_bid = rm.beatmap_id;
            put_svarint(&mut raw, rm.beatmapset_id - prev_bsid);
            prev_bsid = rm.beatmapset_id;
            let od_x10 = (rm.od * 10.0).round().clamp(0.0, 127.0) as u8;
            raw.push((if rm.keys == 7 { 0x80 } else { 0 }) | od_x10);
            put_uvarint(&mut raw, ((rm.bpm / rm.rate) * 10.0).round() as u64);
            put_uvarint(&mut raw, ((rm.length_sec * rm.rate) * 10.0).round() as u64);
            put_uvarint(&mut raw, (rm.ln_ratio * 1000.0).round() as u64);
            put_str(&mut raw, &rm.artist);
            put_str(&mut raw, &rm.title);
            put_str(&mut raw, &rm.version);
            put_str(&mut raw, &rm.creator);
            put_uvarint(&mut raw, 1);
            // Set int_rating (bit 3), int_rd (bit 4), and legacy is_loved (bit 6)
            raw.push((1 << 3) | (1 << 4) | (1 << 6));
            raw.push((rm.rate * 100.0).round() as u8);
            put_uvarint(&mut raw, (rm.stars * 100.0).round() as u64);
            raw.push(2); // legacy dominant_skill ("Jack")
            raw.push(0); // src_id
            put_svarint(&mut raw, rm.rating.round() as i64);
            put_uvarint(&mut raw, rm.rd.round() as u64);
        }
        let compressed = deflate_best(&raw).unwrap();
        let mut out = Vec::with_capacity(2 + compressed.len());
        out.extend_from_slice(B2_MAGIC);
        out.extend_from_slice(&compressed);
        out
    }

    #[test]
    fn b3_shard_roundtrip_legacy_b2_and_gz_fallback() {
        let mut db = Db::open_in_memory().unwrap();
        db.seed_demo_catalog().unwrap();
        let base_rows = db.export_all_maps().unwrap();
        let mut rows = Vec::with_capacity(600);
        let mut seq = 0i64;
        while rows.len() < 600 {
            for r in &base_rows {
                let mut cloned = r.clone();
                cloned.beatmap_id = 1_000_000 + seq * 37;
                cloned.beatmapset_id = 500_000 + (seq / 6) * 19;
                cloned.title = format!("Track {:04X} {}", seq, r.title);
                cloned.artist = format!("Artist{:03}", seq % 120);
                cloned.version = format!("{}K Diff {}", r.keys, seq % 40);
                cloned.rating = 1100.0 + ((seq * 73) % 1100) as f64;
                cloned.seed_rating = cloned.rating;
                rows.push(cloned);
                seq += 1;
                if rows.len() >= 600 {
                    break;
                }
            }
        }

        let legacy_gz_b64 = legacy_encode_gz_b64(&rows);
        let b3 = encode_shard_b3(&rows).unwrap();
        assert!(b3.starts_with(B3_MAGIC));

        // B3 raw bytes stored in Firestore bytesValue must be < 50% of legacy gz: base64 stringValue
        assert!(
            b3.len() * 2 <= legacy_gz_b64.len(),
            "expected B3 ({} B) <= 50% of legacy gz:b64 ({} B)",
            b3.len(),
            legacy_gz_b64.len()
        );

        let decoded_b3 = decode_shard_field(&FsFieldData::Bytes(b3)).unwrap();
        assert_eq!(decoded_b3.len(), rows.len());
        assert_eq!(decoded_b3[0].beatmap_id, rows[0].beatmap_id);
        assert_eq!(decoded_b3[0].title, rows[0].title);
        assert!((decoded_b3[599].rating - rows[599].rating).abs() < 1e-4);

        // Legacy B2 blobs (with dominant_skill byte + is_loved flag bit) still decode cleanly
        let legacy_b2 = legacy_encode_b2(&rows[..10]);
        let decoded_b2 = decode_shard_field(&FsFieldData::Bytes(legacy_b2)).unwrap();
        assert_eq!(decoded_b2.len(), 10);
        assert_eq!(decoded_b2[0].beatmap_id, rows[0].beatmap_id);
        assert_eq!(decoded_b2[9].title, rows[9].title);
        assert!((decoded_b2[9].rating - rows[9].rating).abs() < 1e-4);

        // Legacy gz: and raw JSON fallbacks still work
        let decoded_gz = decode_shard_payload(&legacy_gz_b64).unwrap();
        assert_eq!(decoded_gz.len(), rows.len());
        let raw_json = serde_json::to_string(&rows).unwrap();
        let decoded_json = decode_shard_payload(&raw_json).unwrap();
        assert_eq!(decoded_json.len(), rows.len());
    }

    #[test]
    fn u2_user_snapshot_roundtrip_and_size_reduction() {
        let mut hist = Vec::new();
        for i in 0..50 {
            hist.push(HistoryPoint {
                timestamp: format_rfc3339(1_766_000_000 + i * 3600),
                rating: 1400.0 + (i as f64) * 2.5,
                rd: 140.0 - (i as f64) * 0.5,
                matches_played: i + 1,
            });
        }
        let snap = UserSnapshot {
            user: UserRow {
                user_id: 123456,
                username: "TestUser".into(),
                avatar_url: "https://a.ppy.sh/123456".into(),
                country_code: "RO".into(),
                banned: false,
            },
            ladder_4k: Some(UserLadderRow {
                user_id: 123456,
                username: "TestUser".into(),
                avatar_url: "https://a.ppy.sh/123456".into(),
                country_code: "RO".into(),
                keys: 4,
                rating: 1525.0,
                rd: 115.0,
                sigma: 0.06,
                wins: 30,
                matches_played: 50,
                letter_rank: "S".into(),
                global_rank: Some(4),
            }),
            ladder_7k: None,
            history_4k: hist,
            history_7k: Vec::new(),
        };
        let legacy_json = serde_json::to_string(&snap).unwrap();
        let u2 = encode_user_u2(&snap).unwrap();
        assert!(u2.starts_with(U2_MAGIC));
        assert!(
            u2.len() * 2 <= legacy_json.len(),
            "expected U2 ({} B) <= 50% of legacy JSON ({} B)",
            u2.len(),
            legacy_json.len()
        );
        let decoded = decode_user_u2(&u2).unwrap();
        assert_eq!(decoded.user.user_id, 123456);
        assert_eq!(decoded.user.username, "TestUser");
        assert_eq!(decoded.ladder_4k.unwrap().rating, 1525.0);
        assert_eq!(decoded.history_4k.len(), 50);
    }

    #[test]
    fn ms2_match_shard_roundtrip_and_legacy_skill_focus_skip() {
        let mut rows = Vec::new();
        let mut legacy_total = 0usize;
        for i in 0..100i64 {
            let m = MatchRow {
                match_id: i + 1,
                user_id: 1000 + (i % 5),
                beatmap_id: 1_840_595 + i * 10,
                rate: 1.0,
                keys: 4,
                mode: "RANKED".into(),
                target_acc: 95.0,
                result: if i % 2 == 0 { "WIN".into() } else { "LOSS".into() },
                score_id: Some(900_000 + i),
                accuracy: Some(94.5 + (i % 5) as f64),
                played_rate: Some(1.0),
                rating_before: 1450.0,
                rating_after: Some(1462.5),
                created_at: format_rfc3339(1_766_000_000 + i * 600),
                completed_at: Some(format_rfc3339(1_766_000_200 + i * 600)),
            };
            legacy_total += serde_json::to_string(&MatchSnapshot {
                match_row: m.clone(),
            })
            .unwrap()
            .len();
            rows.push(m);
        }
        let ms2 = encode_match_shard_ms2(&rows).unwrap();
        assert!(ms2.starts_with(MS2_MAGIC));
        assert!(
            ms2.len() * 4 <= legacy_total,
            "expected MS2 ({} B) <= 25% of legacy match JSON ({} B)",
            ms2.len(),
            legacy_total
        );
        let decoded = decode_match_shard_ms2(&ms2).unwrap();
        assert_eq!(decoded.len(), 100);
        assert_eq!(decoded[0].match_id, 1);
        assert_eq!(decoded[99].match_id, 100);
        assert!((decoded[0].accuracy.unwrap() - 94.5).abs() < 1e-6);

        // Legacy MS2 record with bit 2 (skill_focus) set still decodes cleanly
        let mut raw = Vec::new();
        put_uvarint(&mut raw, 1);
        put_svarint(&mut raw, 77);
        put_svarint(&mut raw, 1000);
        put_svarint(&mut raw, 1_840_595);
        put_svarint(&mut raw, 1_766_000_000);
        raw.push((1 << 1) | (1 << 2) | (1 << 3) | (1 << 4)); // PRACTICE + legacy skill_focus + score_id + accuracy
        raw.push(1); // WIN
        put_uvarint(&mut raw, 100); // 1.0x
        put_uvarint(&mut raw, 9500); // 95.0%
        raw.extend_from_slice(&1450.0f32.to_le_bytes());
        raw.push(2); // legacy skill_focus byte ("Jack")
        put_svarint(&mut raw, 555_123); // score_id
        put_uvarint(&mut raw, 9642); // 96.42%
        let mut legacy_ms2 = Vec::from(MS2_MAGIC.as_slice());
        legacy_ms2.extend_from_slice(&deflate_best(&raw).unwrap());
        let legacy_decoded = decode_match_shard_ms2(&legacy_ms2).unwrap();
        assert_eq!(legacy_decoded.len(), 1);
        assert_eq!(legacy_decoded[0].match_id, 77);
        assert_eq!(legacy_decoded[0].mode, "PRACTICE");
        assert_eq!(legacy_decoded[0].score_id, Some(555_123));
        assert!((legacy_decoded[0].accuracy.unwrap() - 96.42).abs() < 1e-6);
    }

    #[test]
    fn legacy_firestore_snapshots_deserialize_without_ur_or_player_skills() {
        let legacy_match_snap = serde_json::json!({
            "match_row": {
                "match_id": 42,
                "user_id": 100,
                "beatmap_id": 1840595,
                "rate": 1.0,
                "keys": 4,
                "mode": "RANKED",
                "skill_focus": "Stream",
                "target_acc": 95.0,
                "result": "WIN",
                "score_id": 999,
                "accuracy": 96.42,
                "played_rate": 1.0,
                "rating_before": 1400.0,
                "rating_after": 1422.5,
                "created_at": "2026-12-19T00:00:00Z",
                "completed_at": "2026-12-19T00:03:00Z",
                "has_analysis": true
            },
            "analysis": { "unstable_rate": 82.4 }
        });
        let ms: MatchSnapshot = serde_json::from_value(legacy_match_snap).unwrap();
        assert_eq!(ms.match_row.match_id, 42);
        assert_eq!(ms.match_row.result, "WIN");

        let legacy_user_snap = serde_json::json!({
            "user": {
                "user_id": 100,
                "username": "Legacy",
                "avatar_url": "",
                "country_code": "RO",
                "banned": false
            },
            "ladder_4k": {
                "user_id": 100,
                "username": "Legacy",
                "avatar_url": "",
                "country_code": "RO",
                "keys": 4,
                "rating": 1422.5,
                "rd": 110.0,
                "sigma": 0.06,
                "wins": 7,
                "matches_played": 12,
                "letter_rank": "S",
                "global_rank": 1,
                "skills": { "stream": 12.0, "chordstream": -4.0, "jack": 0.0, "tech": 0.0, "ln": 0.0, "stamina": 0.0 }
            },
            "ladder_7k": null,
            "history_4k": [],
            "history_7k": []
        });
        let us: UserSnapshot = serde_json::from_value(legacy_user_snap).unwrap();
        assert_eq!(us.ladder_4k.unwrap().rating, 1422.5);
    }
}
