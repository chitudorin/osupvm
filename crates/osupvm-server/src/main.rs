mod auth;
mod firestore;
mod http_client;
mod logger;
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
use axum::body::Body;
use axum::http::header::{
    ACCEPT_ENCODING, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE, ETAG,
    IF_NONE_MATCH, VARY,
};
use axum::http::{HeaderValue, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use flate2::read::GzDecoder;
use osupvm_core::db::Db;
use std::io::Read;
use std::sync::{Arc, RwLock};
use tokio::time::{interval, Duration};

mod assets {
    include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));
}

fn load_dotenv() {
    let Ok(content) = std::fs::read_to_string(".env") else {
        return;
    };
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            if key.is_empty() || std::env::var_os(key).is_some() {
                continue;
            }
            let val = v.trim();
            let val = if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
                || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
            {
                &val[1..val.len() - 1]
            } else {
                val
            };
            std::env::set_var(key, val);
        }
    }
}

fn serve_embedded_asset(
    req: &Request<Body>,
    content_type: &'static str,
    etag: &'static str,
    gz_bytes: &'static [u8],
) -> Response {
    if let Some(inm) = req.headers().get(IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm == etag {
            let mut resp = StatusCode::NOT_MODIFIED.into_response();
            resp.headers_mut().insert(ETAG, HeaderValue::from_static(etag));
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("public, max-age=3600"));
            return resp;
        }
    }

    let accepts_gzip = req
        .headers()
        .get(ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("gzip"));

    let mut resp = if accepts_gzip {
        let mut r = Response::new(Body::from(gz_bytes));
        r.headers_mut()
            .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        r
    } else {
        let mut dec = GzDecoder::new(gz_bytes);
        let mut raw = Vec::with_capacity(gz_bytes.len() * 3);
        let _ = dec.read_to_end(&mut raw);
        Response::new(Body::from(raw))
    };

    let h = resp.headers_mut();
    h.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(CACHE_CONTROL, HeaderValue::from_static("public, max-age=3600"));
    h.insert(ETAG, HeaderValue::from_static(etag));
    h.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
    resp
}

async fn static_fallback(req: Request<Body>) -> Response {
    let path = req.uri().path();
    match path {
        "/css/style.css" => serve_embedded_asset(
            &req,
            "text/css; charset=utf-8",
            "\"css-v4\"",
            assets::STYLE_CSS_GZ,
        ),
        "/js/api.js" => serve_embedded_asset(
            &req,
            "application/javascript; charset=utf-8",
            "\"api-v5\"",
            assets::API_JS_GZ,
        ),
        "/js/app.js" => serve_embedded_asset(
            &req,
            "application/javascript; charset=utf-8",
            "\"app-v5\"",
            assets::APP_JS_GZ,
        ),
        "/js/charts.js" => serve_embedded_asset(
            &req,
            "application/javascript; charset=utf-8",
            "\"charts-v3\"",
            assets::CHARTS_JS_GZ,
        ),
        _ => serve_embedded_asset(
            &req,
            "text/html; charset=utf-8",
            "\"html-v4\"",
            assets::INDEX_HTML_GZ,
        ),
    }
}

async fn cors_middleware(req: Request<Body>, next: axum::middleware::Next) -> Response {
    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        let h = resp.headers_mut();
        h.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
        h.insert(
            ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET,POST,OPTIONS"),
        );
        h.insert(
            ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type,Authorization"),
        );
        return resp;
    }
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    resp
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    load_dotenv();
    logger::init();

    let config = AppConfig::from_env();
    let firestore = FirestoreStore::from_env().map(Arc::new);

    // On Cloud Run / Firestore mode, avoid writing ephemeral DB files to in-memory tmpfs.
    let use_local_file = firestore.is_none() || config.persist_local_db;
    let mut db = if use_local_file {
        Db::open(&config.db_path)?
    } else {
        Db::open_in_memory()?
    };

    let mut legacy_map_shards = Vec::new();
    if let Some(ref fs) = firestore {
        match fs.hydrate_db(&mut db, config.dev_mode).await {
            Ok((u, m, mt, legacy)) => {
                legacy_map_shards = legacy;
                tracing::info!("Hydrated from Cloud Firestore: {u} users, {m} map-rates, {mt} matches")
            }
            Err(e) => tracing::warn!("Firestore startup hydration warning: {e}"),
        }
    }

    let mut seeded_ids = Vec::new();
    if config.dev_mode && db.map_count()? == 0 {
        let n = db.seed_demo_catalog()?;
        seeded_ids = db.all_beatmap_ids().unwrap_or_default();
        tracing::info!("DEV_MODE: seeded {n} starter 4K/7K map-rate entries");
    }

    if use_local_file {
        db.set_defer_save(true);
    }

    let osu = OsuApiClient::new(
        config.osu_client_id.clone(),
        config.osu_client_secret.clone(),
        config.osu_callback_url.clone(),
    );

    let state = Arc::new(AppState {
        config: config.clone(),
        db: RwLock::new(db),
        cache: RwLock::new(LeaderboardCache::default()),
        osu,
        firestore,
    });
    if !legacy_map_shards.is_empty() {
        tracing::info!(
            "Migrating {} legacy map_shards to B3 format...",
            legacy_map_shards.len()
        );
        state.sync_map_shards(&legacy_map_shards).await;
    }
    if !seeded_ids.is_empty() {
        state.sync_maps_bulk(&seeded_ids).await;
    }
    state.refresh_leaderboards();

    // Background task 0: Coalesced disk persistence flusher (every 500ms when dirty)
    if use_local_file {
        let st = state.clone();
        tokio::spawn(async move {
            let mut tick = interval(Duration::from_millis(500));
            tick.tick().await;
            loop {
                tick.tick().await;
                let dirty = st.db.read().map(|db| db.is_dirty()).unwrap_or(false);
                if dirty {
                    if let Ok(mut db) = st.db.write() {
                        if let Err(e) = db.flush() {
                            tracing::warn!("DB flush failed: {e}");
                        }
                    }
                }
            }
        });
    }

    // Background task 1: Match timeout reaper (every 30s)
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut tick = interval(Duration::from_secs(30));
            loop {
                tick.tick().await;
                let expired = {
                    let Ok(db) = st.db.read() else { continue };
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
            tick.tick().await;
            loop {
                tick.tick().await;
                if let Ok(mut db) = st.db.write() {
                    match db.decay_all_user_rds(st.config.glicko_tau) {
                        Ok(n) => tracing::info!("Decayed RD for {n} player ladders"),
                        Err(e) => tracing::warn!("RD decay failed: {e}"),
                    }
                }
            }
        });
    }

    let app = Router::new()
        .nest("/api", routes::api_router())
        .fallback(static_fallback)
        .layer(axum::middleware::from_fn(cors_middleware))
        .with_state(state.clone());

    let addr = format!("{}:{}", config.host, config.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(
        "osuPvM server listening on http://{addr} (dev_mode={}, oauth={}, mem_only={})",
        config.dev_mode,
        config.oauth_configured(),
        !use_local_file
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    if use_local_file {
        if let Ok(mut db) = state.db.write() {
            if let Err(e) = db.flush() {
                tracing::warn!("Final DB flush failed: {e}");
            }
        }
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
