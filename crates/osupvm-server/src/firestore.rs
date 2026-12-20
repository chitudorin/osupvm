use anyhow::{bail, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use osupvm_core::db::{Db, HistoryPoint, MapRow, MatchRow, UserLadderRow, UserRow};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use tokio::sync::Mutex;

/// 64 deterministic shards (`beatmap_id % 64`) pack up to ~100,000+ beatmaps when gzip-compressed
/// into at most 64 Firestore reads per Cloud Run cold start (well under the 1 MiB/doc and 50k read-units/day limits).
pub const NUM_MAP_SHARDS: usize = 64;
const GZIP_SHARD_PREFIX: &str = "gz:";

pub fn map_shard_of(beatmap_id: i64) -> usize {
    (beatmap_id.unsigned_abs() % (NUM_MAP_SHARDS as u64)) as usize
}

pub fn encode_shard_payload(rows: &[MapRow]) -> Result<String> {
    let json_bytes = serde_json::to_vec(rows)?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&json_bytes)?;
    let gz = encoder.finish()?;
    Ok(format!("{GZIP_SHARD_PREFIX}{}", BASE64.encode(gz)))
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

struct MetadataToken {
    access_token: String,
    expires_at: DateTime<Utc>,
}

#[derive(Deserialize)]
struct MetadataTokenResp {
    access_token: String,
    expires_in: i64,
}

pub struct FirestoreStore {
    http: reqwest::Client,
    project: String,
    database: String,
    token: Mutex<Option<MetadataToken>>,
}

impl FirestoreStore {
    pub fn from_env() -> Option<Self> {
        let project = std::env::var("FIRESTORE_PROJECT").ok().filter(|s| !s.is_empty())?;
        let database = std::env::var("FIRESTORE_DATABASE")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "osupvm-db".into());
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .ok()?;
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
            if t.expires_at > Utc::now() + Duration::seconds(60) {
                return Ok(t.access_token.clone());
            }
        }
        let res = self
            .http
            .get("http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token")
            .header("Metadata-Flavor", "Google")
            .send()
            .await?;
        if !res.status().is_success() {
            bail!("GCP metadata token failed: HTTP {}", res.status());
        }
        let body: MetadataTokenResp = res.json().await?;
        let tok = body.access_token.clone();
        *guard = Some(MetadataToken {
            access_token: body.access_token,
            expires_at: Utc::now() + Duration::seconds(body.expires_in),
        });
        Ok(tok)
    }

    async fn for_each_collection_payload<F>(
        &self,
        collection: &str,
        page_size: usize,
        mut on_doc: F,
    ) -> Result<()>
    where
        F: FnMut(String, String) -> Result<()>,
    {
        let token = self.access_token().await?;
        let mut page_token: Option<String> = None;

        loop {
            let mut url = format!("{}/{collection}?pageSize={page_size}", self.base_url());
            if let Some(ref pt) = page_token {
                url.push_str("&pageToken=");
                url.push_str(&urlencoding::encode(pt));
            }
            let res = self.http.get(&url).bearer_auth(&token).send().await?;
            if res.status().as_u16() == 404 {
                break;
            }
            if !res.status().is_success() {
                bail!("Firestore list {collection} failed: HTTP {}", res.status());
            }
            let val: Value = res.json().await?;
            if let Some(docs) = val.get("documents").and_then(|d| d.as_array()) {
                for doc in docs {
                    let doc_id = doc
                        .get("name")
                        .and_then(|n| n.as_str())
                        .and_then(|n| n.rsplit('/').next())
                        .unwrap_or("")
                        .to_string();
                    if let Some(p) = doc
                        .get("fields")
                        .and_then(|f| f.get("payload"))
                        .and_then(|v| v.get("stringValue"))
                        .and_then(|s| s.as_str())
                    {
                        on_doc(doc_id, p.to_string())?;
                    }
                }
            }
            page_token = val
                .get("nextPageToken")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            if page_token.is_none() {
                break;
            }
        }

        Ok(())
    }

    async fn list_collection_payloads(&self, collection: &str) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        self.for_each_collection_payload(collection, 300, |doc_id, payload| {
            out.push((doc_id, payload));
            Ok(())
        })
        .await?;
        Ok(out)
    }

    async fn patch_document(&self, collection: &str, doc_id: &str, fields: Value) -> Result<()> {
        let token = self.access_token().await?;
        let url = format!("{}/{collection}/{doc_id}", self.base_url());
        let res = self
            .http
            .patch(&url)
            .bearer_auth(&token)
            .json(&json!({ "fields": fields }))
            .send()
            .await?;
        if !res.status().is_success() {
            let status = res.status();
            let txt = res.text().await.unwrap_or_default();
            bail!("Firestore write {collection}/{doc_id} failed: HTTP {status} {txt}");
        }
        Ok(())
    }

    async fn delete_document(&self, collection: &str, doc_id: &str) -> Result<()> {
        let token = self.access_token().await?;
        let url = format!("{}/{collection}/{doc_id}", self.base_url());
        let _ = self.http.delete(&url).bearer_auth(&token).send().await?;
        Ok(())
    }

    /// Hydrate local SQLite cache from Cloud Firestore on server startup.
    /// Streams sharded `map_shards` (<= 64 docs) page-by-page into SQLite so peak startup RAM
    /// stays minimal even with 20k+ maps, and migrates any legacy `maps/*` docs.
    pub async fn hydrate_db(&self, db: &mut Db, dev_mode: bool) -> Result<(usize, usize, usize)> {
        // 1. Stream sharded maps (at most 64 Firestore reads, decoded & inserted one shard at a time)
        let mut maps_restored = 0usize;
        self.for_each_collection_payload("map_shards", 16, |_, payload| {
            if let Ok(mut rows) = decode_shard_payload(&payload) {
                if !dev_mode {
                    rows.retain(|r| r.seed_source != "demo-seed");
                }
                if !rows.is_empty() {
                    maps_restored += db.restore_map_rows(&rows)?;
                }
            }
            Ok(())
        })
        .await?;

        // 2. One-time auto-migration of any legacy unsharded `maps/{beatmap_id}` documents
        let legacy_maps = self.list_collection_payloads("maps").await?;
        if !legacy_maps.is_empty() {
            let mut legacy_rows = Vec::new();
            let mut touched_shards = BTreeSet::new();
            let mut legacy_ids = Vec::with_capacity(legacy_maps.len());
            for (doc_id, p) in &legacy_maps {
                legacy_ids.push(doc_id.clone());
                if let Ok(rates) = serde_json::from_str::<Vec<MapRow>>(p) {
                    if !dev_mode && rates.first().is_some_and(|r| r.seed_source == "demo-seed") {
                        continue;
                    }
                    if let Some(first) = rates.first() {
                        touched_shards.insert(map_shard_of(first.beatmap_id));
                    }
                    legacy_rows.extend(rates);
                }
            }
            if !legacy_rows.is_empty() {
                maps_restored += db.restore_map_rows(&legacy_rows)?;
            }
            for shard in touched_shards {
                let rows = db.get_maps_in_shard(shard, NUM_MAP_SHARDS)?;
                if let Err(e) = self.save_map_shard(shard, &rows).await {
                    tracing::warn!("Legacy migration shard_{shard:02} write failed: {e}");
                }
            }
            for doc_id in legacy_ids {
                let _ = self.delete_document("maps", &doc_id).await;
            }
            tracing::info!("Migrated legacy maps/* documents into 64-shard map_shards collection");
        }

        // 3. Load users
        let user_payloads = self.list_collection_payloads("users").await?;
        let mut users_restored = 0usize;
        for (_, p) in &user_payloads {
            if let Ok(snap) = serde_json::from_str::<UserSnapshot>(p) {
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
        }

        // 4. Load matches
        let match_payloads = self.list_collection_payloads("matches").await?;
        let mut matches_restored = 0usize;
        for (_, p) in &match_payloads {
            if let Ok(snap) = serde_json::from_str::<MatchSnapshot>(p) {
                if db.restore_match_snapshot(&snap.match_row).is_ok() {
                    matches_restored += 1;
                }
            }
        }

        Ok((users_restored, maps_restored, matches_restored))
    }

    pub async fn save_map_shard(&self, shard: usize, rows: &[MapRow]) -> Result<()> {
        let doc_id = format!("shard_{shard:02}");
        if rows.is_empty() {
            let _ = self.delete_document("map_shards", &doc_id).await;
            return Ok(());
        }
        let payload = encode_shard_payload(rows)?;
        let mut beatmap_ids = BTreeSet::new();
        for r in rows {
            beatmap_ids.insert(r.beatmap_id);
        }
        self.patch_document(
            "map_shards",
            &doc_id,
            json!({
                "shard": { "integerValue": shard.to_string() },
                "beatmap_count": { "integerValue": beatmap_ids.len().to_string() },
                "rate_entries": { "integerValue": rows.len().to_string() },
                "payload": { "stringValue": payload }
            }),
        )
        .await
    }

    pub async fn save_user_snapshot(&self, snap: &UserSnapshot) -> Result<()> {
        let payload = serde_json::to_string(snap)?;
        let r4 = snap.ladder_4k.as_ref().map(|l| l.rating).unwrap_or(1500.0);
        let r7 = snap.ladder_7k.as_ref().map(|l| l.rating).unwrap_or(1500.0);
        self.patch_document(
            "users",
            &snap.user.user_id.to_string(),
            json!({
                "username": { "stringValue": snap.user.username },
                "rating_4k": { "doubleValue": r4 },
                "rating_7k": { "doubleValue": r7 },
                "payload": { "stringValue": payload }
            }),
        )
        .await
    }

    pub async fn save_match_snapshot(&self, m: &MatchRow) -> Result<()> {
        let snap = MatchSnapshot {
            match_row: m.clone(),
        };
        let payload = serde_json::to_string(&snap)?;
        self.patch_document(
            "matches",
            &m.match_id.to_string(),
            json!({
                "user_id": { "integerValue": m.user_id.to_string() },
                "beatmap_id": { "integerValue": m.beatmap_id.to_string() },
                "keys": { "integerValue": m.keys.to_string() },
                "result": { "stringValue": m.result },
                "created_at": { "stringValue": m.created_at },
                "payload": { "stringValue": payload }
            }),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzip_shard_roundtrip_and_legacy_fallback() {
        let mut db = Db::open_in_memory().unwrap();
        db.seed_demo_catalog().unwrap();
        let base_rows = db.export_all_maps().unwrap();
        let mut rows = Vec::with_capacity(220);
        while rows.len() < 220 {
            for r in &base_rows {
                let mut cloned = r.clone();
                cloned.beatmap_id += rows.len() as i64 * 100;
                rows.push(cloned);
                if rows.len() >= 220 {
                    break;
                }
            }
        }

        let raw_json = serde_json::to_string(&rows).unwrap();
        let encoded = encode_shard_payload(&rows).unwrap();
        assert!(encoded.starts_with(GZIP_SHARD_PREFIX));
        assert!(
            encoded.len() * 4 <= raw_json.len(),
            "expected >=4x compression, got {} vs {} bytes",
            encoded.len(),
            raw_json.len()
        );

        let decoded_gz = decode_shard_payload(&encoded).unwrap();
        assert_eq!(decoded_gz.len(), rows.len());
        assert_eq!(decoded_gz[0].beatmap_id, rows[0].beatmap_id);
        assert_eq!(decoded_gz[219].title, rows[219].title);

        let decoded_legacy = decode_shard_payload(&raw_json).unwrap();
        assert_eq!(decoded_legacy.len(), rows.len());
        assert_eq!(decoded_legacy[10].rating, rows[10].rating);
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
                "skill_focus": null,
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
