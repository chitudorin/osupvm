mod auth;
mod firestore;
mod matchmaker;
mod osu_api;
mod routes;
mod state;
mod submission;

use crate::firestore::FirestoreStore;
use crate::matchmaker::MATCH_TIMEOUT_SECS;
use crate::osu_api::OsuApiClient;
use crate::state::{AppConfig, AppState, LeaderboardCache};
use crate::submission::settle_abandon;
use axum::Router;
use osupvm_core::db::Db;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use tokio::time::{interval, Duration};
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "osupvm_server=info,tower_http=warn".into()),
        )
        .init();

    let config = AppConfig::from_env();
    std::fs::create_dir_all(&config.charts_dir)?;

    let mut db = Db::open(&config.db_path)?;
    let firestore = FirestoreStore::from_env().map(Arc::new);
    if let Some(ref fs) = firestore {
        match fs.hydrate_db(&mut db, config.dev_mode).await {
            Ok((u, m, mt)) => tracing::info!("Hydrated from Cloud Firestore: {u} users, {m} map-rates, {mt} matches"),
            Err(e) => tracing::warn!("Firestore startup hydration warning: {e}"),
        }
    }

    let mut seeded_ids = Vec::new();
    if config.dev_mode && db.map_count()? == 0 {
        let n = db.seed_demo_catalog()?;
        seeded_ids = db.all_beatmap_ids().unwrap_or_default();
        tracing::info!("DEV_MODE: seeded {n} starter 4K/7K map-rate entries");
    }

    let osu = OsuApiClient::new(
        config.osu_client_id.clone(),
        config.osu_client_secret.clone(),
        config.osu_callback_url.clone(),
    );

    let state = Arc::new(AppState {
        config: config.clone(),
        db: Mutex::new(db),
        cache: RwLock::new(LeaderboardCache::default()),
        osu,
        firestore,
    });
    if !seeded_ids.is_empty() {
        state.sync_maps_bulk(&seeded_ids).await;
    }
    state.refresh_leaderboards();

    // Background task 1: Match timeout reaper (every 30s)
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut tick = interval(Duration::from_secs(30));
            loop {
                tick.tick().await;
                let expired = {
                    let db = st.db.lock().unwrap();
                    db.get_expired_ongoing_matches(MATCH_TIMEOUT_SECS)
                        .unwrap_or_default()
                };
                for m in expired {
                    if let Err(e) = settle_abandon(&st, m.match_id, "TIMEOUT").await {
                        tracing::warn!("timeout cleanup failed for match {}: {e}", m.match_id);
                    }
                }
            }
        });
    }

    // Background task 2: Daily Glicko-2 RD decay (every 24h)
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut tick = interval(Duration::from_secs(60 * 60 * 24));
            tick.tick().await; // skip immediate first tick
            loop {
                tick.tick().await;
                if let Ok(db) = st.db.lock() {
                    match db.decay_all_user_rds(st.config.glicko_tau) {
                        Ok(n) => tracing::info!("Decayed RD for {n} player ladders"),
                        Err(e) => tracing::warn!("RD decay failed: {e}"),
                    }
                }
            }
        });
    }

    let web_index = PathBuf::from(&config.web_dir).join("index.html");
    let static_service = ServeDir::new(&config.web_dir).not_found_service(ServeFile::new(web_index));

    let app = Router::new()
        .nest("/api", routes::api_router())
        .fallback_service(static_service)
        .layer(CompressionLayer::new())
        .layer(CorsLayer::permissive())
        .with_state(state);

    let addr = format!("{}:{}", config.host, config.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(
        "osuPvM server listening on http://{addr} (dev_mode={}, oauth={})",
        config.dev_mode,
        config.oauth_configured()
    );
    axum::serve(listener, app).await?;
    Ok(())
}
