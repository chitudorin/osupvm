use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Duration, Utc};
use osupvm_core::mods::LazerMod;
use serde::Deserialize;
use tokio::sync::Mutex;

#[derive(Debug, Clone, Deserialize)]
pub struct OsuTokenResponse {
    pub access_token: String,
    pub expires_in: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OsuUserMe {
    pub id: i64,
    pub username: String,
    #[serde(default)]
    pub avatar_url: String,
    #[serde(default)]
    pub country_code: String,
    pub statistics: Option<OsuUserStats>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OsuUserStats {
    #[serde(default)]
    pub pp: f64,
    #[serde(default)]
    pub variants: Vec<OsuVariantStat>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OsuVariantStat {
    pub variant: String, // "4k" | "7k"
    #[serde(default)]
    pub pp: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OsuLazerScore {
    pub id: i64,
    pub beatmap_id: i64,
    pub accuracy: f64, // 0.0..=1.0 in osu! API v2
    #[serde(default)]
    pub passed: bool,
    #[serde(default)]
    pub has_replay: bool,
    #[serde(default)]
    pub ended_at: String,
    #[serde(default)]
    pub mods: Vec<LazerMod>,
    #[serde(default)]
    pub legacy_score_id: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OsuBestScore {
    pub beatmap_id: i64,
    pub accuracy: f64, // 0.0..=1.0 in osu! API v2
    #[serde(default)]
    pub mods: Vec<LazerMod>,
}

struct CachedToken {
    token: String,
    expires_at: DateTime<Utc>,
}

pub struct OsuApiClient {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    callback_url: String,
    app_token: Mutex<Option<CachedToken>>,
}

impl OsuApiClient {
    pub fn new(client_id: String, client_secret: String, callback_url: String) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("osuPvM/0.1 (https://github.com/chitudorin/osupvm)")
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .expect("reqwest client");
        Self {
            http,
            client_id,
            client_secret,
            callback_url,
            app_token: Mutex::new(None),
        }
    }

    pub fn authorize_url(&self, state: &str) -> String {
        format!(
            "https://osu.ppy.sh/oauth/authorize?client_id={}&redirect_uri={}&response_type=code&scope=public+identify&state={}",
            urlencoding::encode(&self.client_id),
            urlencoding::encode(&self.callback_url),
            urlencoding::encode(state),
        )
    }

    pub async fn exchange_code(&self, code: &str) -> Result<OsuTokenResponse> {
        let res = self
            .http
            .post("https://osu.ppy.sh/oauth/token")
            .json(&serde_json::json!({
                "client_id": self.client_id,
                "client_secret": self.client_secret,
                "code": code,
                "grant_type": "authorization_code",
                "redirect_uri": self.callback_url,
            }))
            .send()
            .await?;
        if !res.status().is_success() {
            bail!("osu! OAuth token exchange failed: HTTP {}", res.status());
        }
        Ok(res.json().await?)
    }

    pub async fn get_me_mania(&self, user_access_token: &str) -> Result<OsuUserMe> {
        let res = self
            .http
            .get("https://osu.ppy.sh/api/v2/me/mania")
            .bearer_auth(user_access_token)
            .header("x-api-version", "20240529")
            .send()
            .await?;
        if !res.status().is_success() {
            bail!("osu! /me/mania failed: HTTP {}", res.status());
        }
        Ok(res.json().await?)
    }

    async fn get_app_token(&self) -> Result<String> {
        if self.client_id.is_empty() || self.client_secret.is_empty() {
            bail!("OSU_CLIENT_ID / OSU_CLIENT_SECRET not configured");
        }
        let mut guard = self.app_token.lock().await;
        if let Some(ref c) = *guard {
            if c.expires_at > Utc::now() + Duration::seconds(60) {
                return Ok(c.token.clone());
            }
        }
        let res = self
            .http
            .post("https://osu.ppy.sh/oauth/token")
            .json(&serde_json::json!({
                "client_id": self.client_id,
                "client_secret": self.client_secret,
                "grant_type": "client_credentials",
                "scope": "public",
            }))
            .send()
            .await?;
        if !res.status().is_success() {
            bail!("osu! client_credentials failed: HTTP {}", res.status());
        }
        let tok: OsuTokenResponse = res.json().await?;
        let expires_at = Utc::now() + Duration::seconds(tok.expires_in);
        *guard = Some(CachedToken {
            token: tok.access_token.clone(),
            expires_at,
        });
        Ok(tok.access_token)
    }

    /// Fetch recent osu!mania scores using API v2 modern lazer schema (`x-api-version: 20240529`).
    pub async fn get_recent_mania_scores(&self, user_id: i64) -> Result<Vec<OsuLazerScore>> {
        let token = self.get_app_token().await?;
        let url = format!(
            "https://osu.ppy.sh/api/v2/users/{user_id}/scores/recent?mode=mania&include_fails=0&limit=10"
        );
        let res = self
            .http
            .get(url)
            .bearer_auth(&token)
            .header("x-api-version", "20240529")
            .send()
            .await?;
        if !res.status().is_success() {
            bail!("osu! recent scores failed: HTTP {}", res.status());
        }
        Ok(res.json().await?)
    }

    /// Fetch a player's top mania scores (`scores/best`) for cold-start Elo seeding.
    pub async fn get_user_best_mania_scores(
        &self,
        user_id: i64,
        limit: usize,
    ) -> Result<Vec<OsuBestScore>> {
        let token = self.get_app_token().await?;
        let lim = limit.clamp(1, 100);
        let url = format!(
            "https://osu.ppy.sh/api/v2/users/{user_id}/scores/best?mode=mania&limit={lim}"
        );
        let res = self
            .http
            .get(url)
            .bearer_auth(&token)
            .header("x-api-version", "20240529")
            .send()
            .await?;
        if !res.status().is_success() {
            bail!("osu! best scores failed: HTTP {}", res.status());
        }
        Ok(res.json().await?)
    }

    /// Download an osu!lazer replay `.osr` payload (rate-limited on osu! side — call only from throttled worker!).
    pub async fn download_replay(&self, score_id: i64) -> Result<Vec<u8>> {
        let token = self.get_app_token().await?;
        let url = format!("https://osu.ppy.sh/api/v2/scores/{score_id}/download");
        let res = self
            .http
            .get(url)
            .bearer_auth(&token)
            .header("x-api-version", "20240529")
            .send()
            .await?;
        if !res.status().is_success() {
            return Err(anyhow!("replay download HTTP {}", res.status()));
        }
        Ok(res.bytes().await?.to_vec())
    }

    /// Fetch raw `.osu` chart text (never audio/video) from osu.ppy.sh for replay UR simulation.
    pub async fn fetch_osu_file(&self, beatmap_id: i64) -> Result<String> {
        let url = format!("https://osu.ppy.sh/osu/{beatmap_id}");
        let res = self.http.get(url).send().await?;
        if !res.status().is_success() {
            bail!("failed to fetch .osu for {beatmap_id}: HTTP {}", res.status());
        }
        Ok(res.text().await?)
    }
}
