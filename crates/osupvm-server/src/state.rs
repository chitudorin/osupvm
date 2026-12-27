use bytes::Bytes;
use flate2::write::GzEncoder;
use flate2::Compression;
use osupvm_core::db::Db;
use serde::Serialize;
use std::io::Write;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub public_url: String,
    pub db_path: String,
    pub persist_local_db: bool,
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
            persist_local_db: std::env::var("PERSIST_LOCAL_DB")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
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

#[derive(Clone, Default)]
pub struct CachedPayload {
    pub json: Bytes,
    pub gzip: Bytes,
}

impl CachedPayload {
    fn from_value<T: Serialize>(v: &T) -> Self {
        let json_vec = serde_json::to_vec(v).unwrap_or_else(|_| b"[]".to_vec());
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        let _ = enc.write_all(&json_vec);
        let gz_vec = enc.finish().unwrap_or_default();
        Self {
            json: Bytes::from(json_vec),
            gzip: Bytes::from(gz_vec),
        }
    }
}

/// Pre-serialized & pre-gzipped in-memory leaderboard cache (< 25 KB RAM).
#[derive(Default)]
pub struct LeaderboardCache {
    pub users_4k_all: CachedPayload,
    pub users_4k_ranked: CachedPayload,
    pub users_7k_all: CachedPayload,
    pub users_7k_ranked: CachedPayload,
    pub maps_4k: CachedPayload,
    pub maps_7k: CachedPayload,
}

pub struct AppState {
    pub config: AppConfig,
    pub db: RwLock<Db>,
    pub cache: RwLock<LeaderboardCache>,
    pub osu: crate::osu_api::OsuApiClient,
    pub firestore: Option<Arc<crate::firestore::FirestoreStore>>,
}

impl AppState {
    pub fn refresh_leaderboards(self: &Arc<Self>) {
        self.refresh_leaderboards_for(None);
    }

    pub fn refresh_leaderboards_for(self: &Arc<Self>, keys: Option<u8>) {
        let do_4k = keys.is_none() || keys == Some(4);
        let do_7k = keys.is_none() || keys == Some(7);

        let (p4, p7) = {
            let Ok(db) = self.db.read() else { return };
            let p4 = if do_4k {
                Some((
                    db.get_user_leaderboard(4, true, 100).unwrap_or_default(),
                    db.get_user_leaderboard(4, false, 100).unwrap_or_default(),
                    db.get_map_leaderboard(4, None, 150).unwrap_or_default(),
                ))
            } else {
                None
            };
            let p7 = if do_7k {
                Some((
                    db.get_user_leaderboard(7, true, 100).unwrap_or_default(),
                    db.get_user_leaderboard(7, false, 100).unwrap_or_default(),
                    db.get_map_leaderboard(7, None, 150).unwrap_or_default(),
                ))
            } else {
                None
            };
            (p4, p7)
        };

        let c4 = p4.map(|(ua, ur, m)| {
            (
                CachedPayload::from_value(&ua),
                CachedPayload::from_value(&ur),
                CachedPayload::from_value(&m),
            )
        });
        let c7 = p7.map(|(ua, ur, m)| {
            (
                CachedPayload::from_value(&ua),
                CachedPayload::from_value(&ur),
                CachedPayload::from_value(&m),
            )
        });

        if let Ok(mut c) = self.cache.write() {
            if let Some((ua, ur, m)) = c4 {
                c.users_4k_all = ua;
                c.users_4k_ranked = ur;
                c.maps_4k = m;
            }
            if let Some((ua, ur, m)) = c7 {
                c.users_7k_all = ua;
                c.users_7k_ranked = ur;
                c.maps_7k = m;
            }
        }
    }

    pub async fn sync_user(self: &Arc<Self>, user_id: i64) {
        let Some(fs) = self.firestore.clone() else {
            return;
        };
        let snap = {
            let Ok(db) = self.db.read() else { return };
            let Some(user) = db.get_user(user_id).ok().flatten() else {
                return;
            };
            crate::firestore::UserSnapshot {
                user,
                ladder_4k: db.get_user_ladder(user_id, 4).ok().flatten(),
                ladder_7k: db.get_user_ladder(user_id, 7).ok().flatten(),
                history_4k: db.get_user_history(user_id, 4).unwrap_or_default(),
                history_7k: db.get_user_history(user_id, 7).unwrap_or_default(),
            }
        };
        if let Err(e) = fs.save_user_snapshot(&snap).await {
            tracing::warn!("Firestore sync_user({user_id}) failed: {e}");
        }
    }

    pub async fn sync_map(self: &Arc<Self>, beatmap_id: i64) {
        self.sync_maps_bulk(&[beatmap_id]).await;
    }

    pub async fn sync_maps_bulk(self: &Arc<Self>, beatmap_ids: &[i64]) {
        let mut shards: Vec<usize> = beatmap_ids
            .iter()
            .map(|&bid| crate::firestore::map_shard_of(bid))
            .collect();
        shards.sort_unstable();
        shards.dedup();
        self.sync_map_shards(&shards).await;
    }

    pub async fn sync_map_shards(self: &Arc<Self>, shards: &[usize]) {
        let Some(fs) = self.firestore.clone() else {
            return;
        };
        if shards.is_empty() {
            return;
        }

        // Encode & upload in waves of 4 shards so peak transient RAM stays tiny
        for wave in shards.chunks(4) {
            let mut encoded_wave: Vec<(usize, Vec<u8>)> = Vec::with_capacity(wave.len());
            {
                let Ok(db) = self.db.read() else { return };
                for &s in wave {
                    let rows = db
                        .get_maps_in_shard(s, crate::firestore::NUM_MAP_SHARDS)
                        .unwrap_or_default();
                    let bytes = if rows.is_empty() {
                        Vec::new()
                    } else {
                        match crate::firestore::encode_shard_b3(&rows) {
                            Ok(b) => b,
                            Err(e) => {
                                tracing::warn!("B3 encode shard_{s:02} failed: {e}");
                                continue;
                            }
                        }
                    };
                    encoded_wave.push((s, bytes));
                }
            }

            let mut handles = Vec::with_capacity(encoded_wave.len());
            for (shard, bytes) in encoded_wave {
                let fs_c = fs.clone();
                handles.push(tokio::spawn(async move {
                    if let Err(e) = fs_c.save_map_shard_bytes(shard, &bytes).await {
                        tracing::warn!("Firestore sync shard_{shard:02} failed: {e}");
                    }
                }));
            }
            for h in handles {
                let _ = h.await;
            }
        }
    }

    pub async fn sync_match(self: &Arc<Self>, match_id: i64) {
        let Some(fs) = self.firestore.clone() else {
            return;
        };
        let (shard, rows) = {
            let Ok(db) = self.db.read() else { return };
            let Some(m) = db.get_match(match_id).ok().flatten() else {
                return;
            };
            let shard = crate::firestore::match_shard_of(m.user_id);
            let rows = db
                .get_matches_in_shard(shard, crate::firestore::NUM_MATCH_SHARDS)
                .unwrap_or_default();
            (shard, rows)
        };
        if let Err(e) = fs.save_match_shard(shard, &rows).await {
            tracing::warn!("Firestore sync match shard_{shard:02} failed: {e}");
        }
    }
}
