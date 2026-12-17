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
use crate::submission::settle_match;
use axum::Router;
use osupvm_core::db::Db;
use osupvm_core::osu_parser::parse_and_analyze_osu;
use osupvm_core::replay::{analyze_replay_events, parse_osr_events};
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
                    if let Err(e) = settle_match(&st, m.match_id, "TIMEOUT", None, None, None, false, false).await {
                        tracing::warn!("timeout cleanup failed for match {}: {e}", m.match_id);
                    }
                }
            }
        });
    }

    // Background task 2: Throttled osu!lazer replay downloader & UR analyzer (max ~8/min to respect osu! rate limits)
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut tick = interval(Duration::from_secs(8));
            loop {
                tick.tick().await;
                if !st.config.oauth_configured() {
                    continue;
                }
                let job = {
                    let db = st.db.lock().unwrap();
                    db.pop_next_replay_job().ok().flatten()
                };
                let Some((match_id, score_id, beatmap_id, rate, attempts)) = job else {
                    continue;
                };
                match process_replay_job(&st, match_id, score_id, beatmap_id, rate).await {
                    Ok(()) => tracing::info!("Analyzed lazer replay {score_id} for match {match_id}"),
                    Err(e) => {
                        tracing::warn!("Replay job {score_id} attempt {attempts} failed: {e}");
                        if let Ok(db) = st.db.lock() {
                            let _ = db.defer_replay_job(match_id, attempts);
                        }
                    }
                }
            }
        });
    }

    // Background task 3: Daily Glicko-2 RD decay (every 24h)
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

async fn process_replay_job(
    state: &Arc<AppState>,
    match_id: i64,
    score_id: i64,
    beatmap_id: i64,
    rate: f64,
) -> anyhow::Result<()> {
    // 1. Fetch .osu chart text (~20-50 KB) and parse + analyze replay
    let chart_path = PathBuf::from(&state.config.charts_dir).join(format!("{beatmap_id}.osu"));
    let osu_text = if chart_path.exists() {
        std::fs::read_to_string(&chart_path)?
    } else {
        state.osu.fetch_osu_file(beatmap_id).await?
    };

    // 2. Download .osr replay payload from osu! API v2
    let osr_bytes = state.osu.download_replay(score_id).await?;

    // 3. Parse chart + replay and run osu!lazer UR/column/LN/section analysis
    let chart = parse_and_analyze_osu(&osu_text, rate)?;
    let events = parse_osr_events(&osr_bytes, chart.keys, rate)?;
    let analysis = analyze_replay_events(&chart, &events, rate);

    {
        let db = state.db.lock().unwrap();
        db.save_replay_analysis(match_id, Some(score_id), &analysis)?;
    }
    state.sync_match(match_id).await;
    Ok(())
}
