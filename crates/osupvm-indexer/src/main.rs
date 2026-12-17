use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use osupvm_core::db::{Db, MapImportItem};
use osupvm_core::glicko2::{dan_to_rating, star_to_rating, SkillVector};
use osupvm_core::osu_parser::parse_and_analyze_osu;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Semaphore;

#[derive(Parser)]
#[command(name = "osupvm-indexer", about = "Offline/CI beatmap indexer for osuPvM (4K & 7K osu!lazer)")]
struct Cli {
    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Scan a local directory of .osu files, analyze at lazer rates, and write directly to SQLite or push to API.
    ScanDir {
        /// Folder containing .osu beatmap files (named `{beatmap_id}.osu` or any `.osu`)
        #[arg(long)]
        dir: PathBuf,
        /// Comma-separated playback rates to generate
        #[arg(long, default_value = "0.85,0.9,1.0,1.1,1.2,1.3,1.4")]
        rates: String,
        /// Write directly into this SQLite DB path
        #[arg(long)]
        db: Option<PathBuf>,
        /// Or POST batches to a live osuPvM server (e.g. https://osupvm.example.com/api/admin/maps/import)
        #[arg(long)]
        api_url: Option<String>,
        /// Bearer token for --api-url
        #[arg(long, env = "ADMIN_TOKEN", hide_env_values = true)]
        admin_token: Option<String>,
    },
    /// Fetch ranked/loved 4K & 7K mania beatmaps via osu! API v2, download .osu text, analyze, and import.
    FetchOsu {
        /// Number of osu! beatmapset search pages to fetch (50 sets per page)
        #[arg(long, default_value_t = 5)]
        pages: usize,
        /// osu! search sort order: ranked_desc, plays_desc, favourites_desc, rating_desc
        #[arg(long, default_value = "ranked_desc")]
        sort: String,
        /// Optional osu! search query (e.g. "keys=7" or "keys=4")
        #[arg(long, default_value = "")]
        query: String,
        /// Concurrent .osu chart fetches (keep modest to stay polite to osu.ppy.sh)
        #[arg(long, default_value_t = 6)]
        concurrency: usize,
        /// Optional maximum number of new beatmaps to fetch in this pass (0 = unlimited)
        #[arg(long, default_value_t = 0)]
        max_maps: usize,
        /// Comma-separated playback rates to generate
        #[arg(long, default_value = "0.85,0.9,1.0,1.1,1.2,1.3")]
        rates: String,
        /// Write directly into this SQLite DB path
        #[arg(long)]
        db: Option<PathBuf>,
        /// Or POST batches to a live osuPvM server
        #[arg(long)]
        api_url: Option<String>,
        /// Bearer token for --api-url
        #[arg(long, env = "ADMIN_TOKEN", hide_env_values = true)]
        admin_token: Option<String>,
        #[arg(long, env = "OSU_CLIENT_ID")]
        osu_client_id: String,
        #[arg(long, env = "OSU_CLIENT_SECRET", hide_env_values = true)]
        osu_client_secret: String,
    },
    /// Import pre-computed ManiaScope (ms-calc) or XDC1 JSON ratings into SQLite or live API.
    ImportExternal {
        /// Path to JSON array of external ratings (see README for schema)
        #[arg(long)]
        json: PathBuf,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        api_url: Option<String>,
        #[arg(long, env = "ADMIN_TOKEN", hide_env_values = true)]
        admin_token: Option<String>,
    },
}

#[derive(Deserialize)]
struct ExternalRatingEntry {
    beatmap_id: i64,
    beatmapset_id: i64,
    rate: f64,
    keys: u8,
    artist: String,
    title: String,
    version: String,
    creator: String,
    #[serde(default = "default_od")]
    od: f64,
    #[serde(default = "default_bpm")]
    bpm: f64,
    #[serde(default = "default_len")]
    length_sec: f64,
    #[serde(default)]
    ln_ratio: f64,
    stars: Option<f64>,
    dan: Option<f64>,
    #[serde(default)]
    dominant_skill: Option<String>,
    #[serde(default)]
    skills: Option<SkillVector>,
    #[serde(default = "default_source")]
    seed_source: String,
}

fn default_od() -> f64 { 8.0 }
fn default_bpm() -> f64 { 160.0 }
fn default_len() -> f64 { 150.0 }
fn default_source() -> String { "external".into() }

#[derive(Deserialize)]
struct TokenResp {
    access_token: String,
}

#[derive(Deserialize)]
struct SearchResp {
    beatmapsets: Vec<OsuSet>,
    cursor_string: Option<String>,
}

#[derive(Deserialize)]
struct OsuSet {
    id: i64,
    artist: String,
    title: String,
    creator: String,
    beatmaps: Vec<OsuBeatmap>,
}

#[derive(Deserialize)]
struct OsuBeatmap {
    id: i64,
    mode_int: i32,
    cs: f64,
    total_length: f64,
    version: String,
    #[serde(default)]
    difficulty_rating: f64,
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let cli = Cli::parse();

    match cli.cmd {
        Command::ScanDir {
            dir,
            rates,
            db,
            api_url,
            admin_token,
        } => {
            let rate_list = parse_rates(&rates)?;
            let mut items = Vec::new();
            for entry in std::fs::read_dir(&dir)? {
                let path = entry?.path();
                if path.extension().and_then(|e| e.to_str()) != Some("osu") {
                    continue;
                }
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("0");
                let beatmap_id: i64 = stem.parse().unwrap_or(0);
                let text = std::fs::read_to_string(&path)?;
                for &r in &rate_list {
                    if let Ok(a) = parse_and_analyze_osu(&text, r) {
                        if a.drain_sec >= 60.0 && a.drain_sec <= 360.0 {
                            items.push(MapImportItem {
                                beatmap_id,
                                beatmapset_id: beatmap_id,
                                rate: r,
                                keys: a.keys,
                                artist: a.artist,
                                title: a.title,
                                version: a.version,
                                creator: a.creator,
                                od: a.od,
                                bpm: a.bpm,
                                length_sec: a.drain_sec,
                                ln_ratio: a.ln_ratio,
                                stars: a.estimated_stars,
                                initial_rating: a.initial_rating,
                                dominant_skill: a.dominant_skill,
                                skills: a.skills,
                                seed_source: "osupvm-builtin".into(),
                            });
                        }
                    }
                }
            }
            tracing::info!("Analyzed {} map-rate entries from {}", items.len(), dir.display());
            deliver_items(&items, db, api_url, admin_token).await?;
        }

        Command::FetchOsu {
            pages,
            sort,
            query,
            concurrency,
            max_maps,
            rates,
            db,
            api_url,
            admin_token,
            osu_client_id,
            osu_client_secret,
        } => {
            let rate_list = Arc::new(parse_rates(&rates)?);
            let mut existing_ids = std::collections::HashSet::new();
            if let Some(ref db_path) = db {
                if let Ok(conn) = Db::open(db_path) {
                    if let Ok(ids) = conn.existing_beatmap_ids() {
                        existing_ids = ids;
                    }
                }
            }
            if !existing_ids.is_empty() {
                tracing::info!("Skipping {} beatmaps already present in DB", existing_ids.len());
            }

            let http = reqwest::Client::builder()
                .user_agent("osuPvM-Indexer/0.1")
                .timeout(std::time::Duration::from_secs(20))
                .build()?;
            let tok: TokenResp = http
                .post("https://osu.ppy.sh/oauth/token")
                .json(&serde_json::json!({
                    "client_id": osu_client_id,
                    "client_secret": osu_client_secret,
                    "grant_type": "client_credentials",
                    "scope": "public",
                }))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;

            // Collect candidate beatmaps across pages first (deduped + skip already indexed)
            let mut candidates: Vec<(i64, i64, String, String, String, String, f64)> = Vec::new();
            let mut seen_ids = existing_ids;
            let mut cursor: Option<String> = None;
            for page in 0..pages {
                let mut url = format!(
                    "https://osu.ppy.sh/api/v2/beatmapsets/search?m=3&s=ranked&sort={sort}"
                );
                if !query.trim().is_empty() {
                    url.push_str("&q=");
                    url.push_str(&query.trim().replace(' ', "%20"));
                }
                if let Some(ref c) = cursor {
                    url.push_str("&cursor_string=");
                    url.push_str(c);
                }
                let resp: SearchResp = http
                    .get(&url)
                    .bearer_auth(&tok.access_token)
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                tracing::info!("Page {}/{pages} ({sort}): {} beatmapsets", page + 1, resp.beatmapsets.len());

                for set in resp.beatmapsets {
                    for bm in set.beatmaps {
                        let k = bm.cs.round() as u8;
                        if bm.mode_int != 3 || (k != 4 && k != 7) {
                            continue;
                        }
                        if bm.total_length < 90.0 || bm.total_length > 330.0 {
                            continue;
                        }
                        if !seen_ids.insert(bm.id) {
                            continue;
                        }
                        candidates.push((
                            bm.id,
                            set.id,
                            set.artist.clone(),
                            set.title.clone(),
                            bm.version.clone(),
                            set.creator.clone(),
                            bm.difficulty_rating,
                        ));
                        if max_maps > 0 && candidates.len() >= max_maps {
                            break;
                        }
                    }
                    if max_maps > 0 && candidates.len() >= max_maps {
                        break;
                    }
                }
                if max_maps > 0 && candidates.len() >= max_maps {
                    break;
                }
                cursor = resp.cursor_string;
                if cursor.is_none() {
                    break;
                }
            }
            let total = candidates.len();
            tracing::info!("Found {total} new candidate 4K/7K beatmaps; analyzing with concurrency={concurrency}...");

            let sem = Arc::new(Semaphore::new(concurrency.clamp(1, 16)));
            let (tx, mut rx) = tokio::sync::mpsc::channel::<(Vec<MapImportItem>, u16)>(128);
            let http_spawn = http.clone();
            let rates_spawn = rate_list.clone();
            tokio::spawn(async move {
                for (bid, bsid, artist, title, version, creator, official_sr) in candidates {
                    let Ok(permit) = sem.clone().acquire_owned().await else {
                        break;
                    };
                    let http_c = http_spawn.clone();
                    let rates_c = rates_spawn.clone();
                    let tx_c = tx.clone();
                    tokio::spawn(async move {
                        let osu_url = format!("https://osu.ppy.sh/osu/{bid}");
                        let mut out = Vec::new();
                        let mut status_code = 0u16;
                        for attempt in 0..2 {
                            match http_c.get(&osu_url).send().await {
                                Ok(r) => {
                                    status_code = r.status().as_u16();
                                    if r.status().is_success() {
                                        if let Ok(text) = r.text().await {
                                            // Anchor 1.0x to osu! API's official difficulty_rating
                                            // and scale custom rates proportionally via physical strain ratio
                                            let base_est = parse_and_analyze_osu(&text, 1.0)
                                                .ok()
                                                .map(|b| b.estimated_stars)
                                                .unwrap_or(0.0);
                                            for &rate in rates_c.iter() {
                                                if let Ok(a) = parse_and_analyze_osu(&text, rate) {
                                                    let stars = if official_sr > 0.05 && base_est > 0.05 {
                                                        let scaled = if (rate - 1.0).abs() < 0.005 {
                                                            official_sr
                                                        } else {
                                                            official_sr * (a.estimated_stars / base_est)
                                                        };
                                                        ((scaled.clamp(0.2, 15.0)) * 100.0).round() / 100.0
                                                    } else {
                                                        a.estimated_stars
                                                    };
                                                    let initial_rating = star_to_rating(stars).round();
                                                    out.push(MapImportItem {
                                                        beatmap_id: bid,
                                                        beatmapset_id: bsid,
                                                        rate,
                                                        keys: a.keys,
                                                        artist: artist.clone(),
                                                        title: title.clone(),
                                                        version: version.clone(),
                                                        creator: creator.clone(),
                                                        od: a.od,
                                                        bpm: a.bpm,
                                                        length_sec: a.drain_sec,
                                                        ln_ratio: a.ln_ratio,
                                                        stars,
                                                        initial_rating,
                                                        dominant_skill: a.dominant_skill,
                                                        skills: a.skills,
                                                        seed_source: "osu-sr-anchored".into(),
                                                    });
                                                }
                                            }
                                        }
                                        break;
                                    } else if status_code == 429 && attempt == 0 {
                                        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                                        continue;
                                    } else {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                        drop(permit);
                        let _ = tx_c.send((out, status_code)).await;
                    });
                }
            });

            let mut db_conn = if let Some(ref path) = db {
                Some(Db::open(path)?)
            } else {
                None
            };
            let mut api_items = Vec::new();
            let mut pending_db = Vec::new();
            let mut done = 0usize;
            let mut ok_maps = 0usize;
            let mut rate_limited = 0usize;
            let mut total_rows = 0usize;
            while let Some((v, code)) = rx.recv().await {
                done += 1;
                if !v.is_empty() {
                    ok_maps += 1;
                    total_rows += v.len();
                    if api_url.is_some() {
                        api_items.extend(v.iter().cloned());
                    }
                    pending_db.extend(v);
                } else if code == 429 {
                    rate_limited += 1;
                }
                if pending_db.len() >= 600 || done == total {
                    if let Some(ref mut conn) = db_conn {
                        if !pending_db.is_empty() {
                            conn.upsert_maps(&pending_db)?;
                            pending_db.clear();
                        }
                    }
                }
                if done % 100 == 0 || done == total {
                    tracing::info!(
                        "Progress: {done}/{total} maps (ok={ok_maps}, 429={rate_limited}, rows={total_rows})"
                    );
                }
            }
            if api_url.is_some() && !api_items.is_empty() {
                deliver_items(&api_items, None, api_url, admin_token).await?;
            }
            tracing::info!("Pass complete: {ok_maps}/{total} beatmaps -> {total_rows} map-rate rows");
        }

        Command::ImportExternal {
            json,
            db,
            api_url,
            admin_token,
        } => {
            let raw = std::fs::read_to_string(&json)?;
            let entries: Vec<ExternalRatingEntry> = serde_json::from_str(&raw)?;
            let mut items = Vec::with_capacity(entries.len());
            for e in entries {
                if e.keys != 4 && e.keys != 7 {
                    continue;
                }
                let initial_rating = if let Some(dan) = e.dan {
                    dan_to_rating(dan).round()
                } else if let Some(stars) = e.stars {
                    star_to_rating(stars).round()
                } else {
                    continue;
                };
                let skills = e.skills.unwrap_or_default();
                let dominant = e
                    .dominant_skill
                    .unwrap_or_else(|| skills.dominant_label().to_string());
                items.push(MapImportItem {
                    beatmap_id: e.beatmap_id,
                    beatmapset_id: e.beatmapset_id,
                    rate: e.rate,
                    keys: e.keys,
                    artist: e.artist,
                    title: e.title,
                    version: e.version,
                    creator: e.creator,
                    od: e.od,
                    bpm: e.bpm,
                    length_sec: e.length_sec,
                    ln_ratio: e.ln_ratio,
                    stars: e.stars.unwrap_or(0.0),
                    initial_rating,
                    dominant_skill: dominant,
                    skills,
                    seed_source: e.seed_source,
                });
            }
            tracing::info!("Parsed {} external rating entries (ms-calc / XDC1)", items.len());
            deliver_items(&items, db, api_url, admin_token).await?;
        }
    }

    Ok(())
}

fn parse_rates(s: &str) -> Result<Vec<f64>> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let v: f64 = part.trim().parse()?;
        if !(0.5..=2.0).contains(&v) {
            bail!("rate out of range 0.5..=2.0: {v}");
        }
        out.push(v);
    }
    Ok(out)
}

async fn deliver_items(
    items: &[MapImportItem],
    db_path: Option<PathBuf>,
    api_url: Option<String>,
    admin_token: Option<String>,
) -> Result<()> {
    if let Some(path) = db_path {
        let mut db = Db::open(&path)?;
        let n = db.upsert_maps(items)?;
        tracing::info!("Upserted {n} rows into {}", path.display());
    }
    if let Some(url) = api_url {
        let token = admin_token.ok_or_else(|| anyhow::anyhow!("--admin-token required for --api-url"))?;
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(90))
            .build()?;
        // Group by Firestore shard (beatmap_id % 64) so each shard document is written once per bulk upload
        let mut by_shard: Vec<Vec<&MapImportItem>> = vec![Vec::new(); 64];
        for item in items {
            let shard = (item.beatmap_id.abs() % 64) as usize;
            by_shard[shard].push(item);
        }
        let mut batch: Vec<&MapImportItem> = Vec::with_capacity(500);
        let mut batches_sent = 0usize;
        for shard_items in by_shard {
            if shard_items.is_empty() {
                continue;
            }
            if !batch.is_empty() && batch.len() + shard_items.len() > 500 {
                http.post(&url)
                    .bearer_auth(&token)
                    .json(&batch)
                    .send()
                    .await?
                    .error_for_status()?;
                batches_sent += 1;
                batch.clear();
            }
            if shard_items.len() > 500 {
                for chunk in shard_items.chunks(500) {
                    http.post(&url)
                        .bearer_auth(&token)
                        .json(chunk)
                        .send()
                        .await?
                        .error_for_status()?;
                    batches_sent += 1;
                }
            } else {
                batch.extend(shard_items);
            }
        }
        if !batch.is_empty() {
            http.post(&url)
                .bearer_auth(&token)
                .json(&batch)
                .send()
                .await?
                .error_for_status()?;
            batches_sent += 1;
        }
        tracing::info!("Uploaded {} rows to {url} in {batches_sent} shard-aligned batches", items.len());
    }
    Ok(())
}
