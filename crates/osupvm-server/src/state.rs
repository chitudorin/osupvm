use osupvm_core::db::{Db, MapRow, UserLadderRow};
use std::sync::{Arc, Mutex, RwLock};

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub public_url: String,
    pub db_path: String,
    pub charts_dir: String,
    pub web_dir: String,
    pub osu_client_id: String,
    pub osu_client_secret: String,
    pub osu_callback_url: String,
    pub session_secret: String,
    pub admin_token: String,
    pub glicko_tau: f64,
    pub dev_mode: bool,
}

impl AppConfig {
    pub fn from_env() -> Self {
        let port: u16 = std::env::var("PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8080);
        let public_url = std::env::var("PUBLIC_URL")
            .unwrap_or_else(|_| format!("http://localhost:{port}"));
        let osu_callback_url = std::env::var("OSU_CALLBACK_URL")
            .unwrap_or_else(|_| format!("{public_url}/api/auth/callback"));
        Self {
            host: std::env::var("HOST").unwrap_or_else(|_| "0.0.0.0".into()),
            port,
            public_url,
            db_path: std::env::var("DB_PATH").unwrap_or_else(|_| "./data/osupvm.db".into()),
            charts_dir: std::env::var("CHARTS_DIR").unwrap_or_else(|_| "./data/charts".into()),
            web_dir: std::env::var("WEB_DIR").unwrap_or_else(|_| "./web".into()),
            osu_client_id: std::env::var("OSU_CLIENT_ID").unwrap_or_default(),
            osu_client_secret: std::env::var("OSU_CLIENT_SECRET").unwrap_or_default(),
            osu_callback_url,
            session_secret: std::env::var("SESSION_SECRET")
                .unwrap_or_else(|_| "osupvm-dev-secret-change-in-production".into()),
            admin_token: std::env::var("ADMIN_TOKEN").unwrap_or_default(),
            glicko_tau: std::env::var("GLICKO_TAU")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.5),
            dev_mode: std::env::var("DEV_MODE")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
        }
    }

    pub fn oauth_configured(&self) -> bool {
        !self.osu_client_id.is_empty() && !self.osu_client_secret.is_empty()
    }
}

/// Lightweight in-memory leaderboard cache replacing Redis (< 5 MB RAM).
#[derive(Default)]
pub struct LeaderboardCache {
    pub users_4k: Vec<UserLadderRow>,
    pub users_7k: Vec<UserLadderRow>,
    pub maps_4k: Vec<MapRow>,
    pub maps_7k: Vec<MapRow>,
}

pub struct AppState {
    pub config: AppConfig,
    pub db: Mutex<Db>,
    pub cache: RwLock<LeaderboardCache>,
    pub osu: crate::osu_api::OsuApiClient,
    pub firestore: Option<Arc<crate::firestore::FirestoreStore>>,
}

impl AppState {
    pub fn refresh_leaderboards(self: &Arc<Self>) {
        let Ok(db) = self.db.lock() else { return };
        let users_4k = db.get_user_leaderboard(4, true, 100).unwrap_or_default();
        let users_7k = db.get_user_leaderboard(7, true, 100).unwrap_or_default();
        let maps_4k = db.get_map_leaderboard(4, None, None, 150).unwrap_or_default();
        let maps_7k = db.get_map_leaderboard(7, None, None, 150).unwrap_or_default();
        drop(db);

        if let Ok(mut c) = self.cache.write() {
            c.users_4k = users_4k;
            c.users_7k = users_7k;
            c.maps_4k = maps_4k;
            c.maps_7k = maps_7k;
        }
    }

    pub fn sync_user(self: &Arc<Self>, user_id: i64) {
        let Some(fs) = self.firestore.clone() else { return };
        let snap = {
            let Ok(db) = self.db.lock() else { return };
            let Some(user) = db.get_user(user_id).ok().flatten() else { return };
            crate::firestore::UserSnapshot {
                user,
                ladder_4k: db.get_user_ladder(user_id, 4).ok().flatten(),
                ladder_7k: db.get_user_ladder(user_id, 7).ok().flatten(),
                history_4k: db.get_user_history(user_id, 4).unwrap_or_default(),
                history_7k: db.get_user_history(user_id, 7).unwrap_or_default(),
            }
        };
        tokio::spawn(async move {
            if let Err(e) = fs.save_user_snapshot(&snap).await {
                tracing::warn!("Firestore sync_user({user_id}) failed: {e}");
            }
        });
    }

    pub fn sync_map(self: &Arc<Self>, beatmap_id: i64) {
        let Some(fs) = self.firestore.clone() else { return };
        let rates = {
            let Ok(db) = self.db.lock() else { return };
            db.get_map_rates(beatmap_id).unwrap_or_default()
        };
        if rates.is_empty() {
            return;
        }
        tokio::spawn(async move {
            if let Err(e) = fs.save_map_rates(beatmap_id, &rates).await {
                tracing::warn!("Firestore sync_map({beatmap_id}) failed: {e}");
            }
        });
    }

    pub fn sync_match(self: &Arc<Self>, match_id: i64) {
        let Some(fs) = self.firestore.clone() else { return };
        let pair = {
            let Ok(db) = self.db.lock() else { return };
            let Some(m) = db.get_match(match_id).ok().flatten() else { return };
            let a = db.get_replay_analysis(match_id).ok().flatten();
            (m, a)
        };
        tokio::spawn(async move {
            if let Err(e) = fs.save_match_snapshot(&pair.0, pair.1.as_ref()).await {
                tracing::warn!("Firestore sync_match({match_id}) failed: {e}");
            }
        });
    }
}
