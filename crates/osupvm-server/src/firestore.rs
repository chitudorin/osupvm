use anyhow::{bail, Result};
use chrono::{DateTime, Duration, Utc};
use osupvm_core::db::{Db, HistoryPoint, MapRow, MatchRow, UserLadderRow, UserRow};
use osupvm_core::replay::ReplayAnalysis;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;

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
    pub analysis: Option<ReplayAnalysis>,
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
            .timeout(std::time::Duration::from_secs(15))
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

    async fn list_collection_payloads(&self, collection: &str) -> Result<Vec<String>> {
        let token = self.access_token().await?;
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;

        loop {
            let mut url = format!("{}/{collection}?pageSize=300", self.base_url());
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
                    if let Some(p) = doc
                        .get("fields")
                        .and_then(|f| f.get("payload"))
                        .and_then(|v| v.get("stringValue"))
                        .and_then(|s| s.as_str())
                    {
                        out.push(p.to_string());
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
    pub async fn hydrate_db(&self, db: &mut Db, dev_mode: bool) -> Result<(usize, usize, usize)> {
        let map_payloads = self.list_collection_payloads("maps").await?;
        let mut map_rows = Vec::new();
        for p in &map_payloads {
            if let Ok(rates) = serde_json::from_str::<Vec<MapRow>>(p) {
                if !dev_mode && rates.first().is_some_and(|r| r.seed_source == "demo-seed") {
                    if let Some(first) = rates.first() {
                        let _ = self.delete_document("maps", &first.beatmap_id.to_string()).await;
                    }
                    continue;
                }
                map_rows.extend(rates);
            }
        }
        let maps_restored = if !map_rows.is_empty() {
            db.restore_map_rows(&map_rows)?
        } else {
            0
        };

        let user_payloads = self.list_collection_payloads("users").await?;
        let mut users_restored = 0usize;
        for p in &user_payloads {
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

        let match_payloads = self.list_collection_payloads("matches").await?;
        let mut matches_restored = 0usize;
        for p in &match_payloads {
            if let Ok(snap) = serde_json::from_str::<MatchSnapshot>(p) {
                if db
                    .restore_match_snapshot(&snap.match_row, snap.analysis.as_ref())
                    .is_ok()
                {
                    matches_restored += 1;
                }
            }
        }

        Ok((users_restored, maps_restored, matches_restored))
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

    pub async fn save_map_rates(&self, beatmap_id: i64, rates: &[MapRow]) -> Result<()> {
        let Some(first) = rates.first() else {
            return Ok(());
        };
        let payload = serde_json::to_string(rates)?;
        self.patch_document(
            "maps",
            &beatmap_id.to_string(),
            json!({
                "keys": { "integerValue": first.keys.to_string() },
                "title": { "stringValue": first.title },
                "artist": { "stringValue": first.artist },
                "dominant_skill": { "stringValue": first.dominant_skill },
                "payload": { "stringValue": payload }
            }),
        )
        .await
    }

    pub async fn save_match_snapshot(
        &self,
        m: &MatchRow,
        analysis: Option<&ReplayAnalysis>,
    ) -> Result<()> {
        let snap = MatchSnapshot {
            match_row: m.clone(),
            analysis: analysis.cloned(),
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
