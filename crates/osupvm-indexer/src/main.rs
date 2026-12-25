mod empirical;
mod proj7k;
mod seeder;
mod xdc1;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use empirical::{load_or_fetch_maniascope, EmpiricalStore, LiveBeatmapScore, LiveEmpiricalHint};
use osupvm_core::db::{Db, MapImportItem, MapRow};
use osupvm_core::glicko2::{dan_to_rating, star_to_rating, SkillVector};
use osupvm_core::mods::LazerMod;
use seeder::{ChartSeeder, CURRENT_SEED_PREFIX};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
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
        /// ManiaScope empirical population bundle: "auto", "off", or path to .msp/.json
        #[arg(long, default_value = "auto")]
        maniascope_public: String,
        /// Optional custom empirical Elo residual JSON file
        #[arg(long)]
        empirical_json: Option<PathBuf>,
        /// Disable XDC1/Proj7k secondary ensemble blending
        #[arg(long, default_value_t = false)]
        no_ensemble: bool,
        /// Directory to cache ManiaScope empirical header JSON
        #[arg(long, default_value = ".cache")]
        cache_dir: PathBuf,
    },
    /// Fetch ranked/loved 4K & 7K mania beatmaps via osu! API v2, download .osu text, analyze, and import.
    FetchOsu {
        /// Number of osu! beatmapset search pages to fetch (50 sets per page)
        #[arg(long, default_value_t = 5)]
        pages: usize,
        /// osu! beatmapset status filter: leaderboard (ranked+loved), ranked, loved
        #[arg(long, default_value = "leaderboard")]
        status: String,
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
        /// ManiaScope empirical population bundle: "auto", "off", or path to .msp/.json
        #[arg(long, default_value = "auto")]
        maniascope_public: String,
        /// Optional custom empirical Elo residual JSON file
        #[arg(long)]
        empirical_json: Option<PathBuf>,
        /// Disable XDC1/Proj7k secondary ensemble blending
        #[arg(long, default_value_t = false)]
        no_ensemble: bool,
        /// Calibrate unseen maps using live osu! API beatmap scores & pass-rates
        #[arg(long, default_value_t = true, num_args = 0..=1, default_missing_value = "true")]
        calibrate_scores: bool,
        /// Directory to cache ManiaScope empirical header JSON
        #[arg(long, default_value = ".cache")]
        cache_dir: PathBuf,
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
    /// Recalculate initial ratings (ms-calc + XDC1/Proj7k + empirical + rosu-pp stars) for maps in SQLite or live server.
    Recalculate {
        /// SQLite DB path to read/update directly
        #[arg(long)]
        db: Option<PathBuf>,
        /// Live osuPvM server base URL (e.g. https://osupvm.example.com) or /api/admin/maps/import URL
        #[arg(long)]
        api_url: Option<String>,
        /// Bearer token for --api-url
        #[arg(long, env = "ADMIN_TOKEN", hide_env_values = true)]
        admin_token: Option<String>,
        /// Optional local directory to cache downloaded .osu files
        #[arg(long)]
        charts_dir: Option<PathBuf>,
        /// Concurrent .osu chart fetches (keep modest to stay polite to osu.ppy.sh)
        #[arg(long, default_value_t = 6)]
        concurrency: usize,
        /// Optional maximum number of beatmaps to process in this pass (0 = unlimited)
        #[arg(long, default_value_t = 0)]
        max_maps: usize,
        /// Only recalculate beatmaps whose seed_source does not yet start with ms-calc-v2
        #[arg(long, default_value_t = false)]
        only_outdated: bool,
        /// ManiaScope empirical population bundle: "auto", "off", or path to .msp/.json
        #[arg(long, default_value = "auto")]
        maniascope_public: String,
        /// Optional custom empirical Elo residual JSON file
        #[arg(long)]
        empirical_json: Option<PathBuf>,
        /// Disable XDC1/Proj7k secondary ensemble blending
        #[arg(long, default_value_t = false)]
        no_ensemble: bool,
        /// Calibrate maps missing from ManiaScope public data using osu! API v2 scores
        #[arg(long, default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
        calibrate_scores: bool,
        #[arg(long, env = "OSU_CLIENT_ID")]
        osu_client_id: Option<String>,
        #[arg(long, env = "OSU_CLIENT_SECRET", hide_env_values = true)]
        osu_client_secret: Option<String>,
        /// Directory to cache ManiaScope empirical header JSON
        #[arg(long, default_value = ".cache")]
        cache_dir: PathBuf,
    },
    /// Sync osu! ranked/loved status for all beatmaps in SQLite or live server without re-downloading .osu files.
    SyncStatus {
        /// SQLite DB path to read/update directly
        #[arg(long)]
        db: Option<PathBuf>,
        /// Live osuPvM server base URL (e.g. https://osupvm.cloud.run) or /api/admin/maps/import URL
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
    initial_rd: Option<f64>,
    #[serde(default)]
    seed_rating: Option<f64>,
    #[serde(default)]
    dominant_skill: Option<String>,
    #[serde(default)]
    skills: Option<SkillVector>,
    #[serde(default = "default_source")]
    seed_source: String,
    #[serde(default)]
    is_loved: bool,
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
    #[serde(default)]
    status: String,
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
    status: String,
    #[serde(default)]
    difficulty_rating: f64,
    #[serde(default)]
    playcount: i64,
    #[serde(default)]
    passcount: i64,
}

#[derive(Deserialize)]
struct BatchBeatmapsResp {
    #[serde(default)]
    beatmaps: Vec<BatchBeatmapStats>,
}

#[derive(Deserialize)]
struct BatchBeatmapStats {
    id: i64,
    #[serde(default)]
    status: String,
    #[serde(default)]
    playcount: i64,
    #[serde(default)]
    passcount: i64,
}

#[derive(Deserialize)]
struct BeatmapScoresResp {
    #[serde(default)]
    scores: Vec<ApiBeatmapScore>,
}

#[derive(Deserialize)]
struct ApiBeatmapScore {
    accuracy: f64,
    #[serde(default)]
    mods: Vec<LazerMod>,
}

async fn init_seeder(
    maniascope_public: &str,
    empirical_json: Option<&PathBuf>,
    no_ensemble: bool,
    cache_dir: &PathBuf,
) -> (Arc<ChartSeeder>, Option<Arc<EmpiricalStore>>) {
    let mut store = match load_or_fetch_maniascope(maniascope_public, ms_calc::CALC_ID, cache_dir).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("ManiaScope empirical bundle unavailable ({e}); continuing without it");
            None
        }
    };

    if let Some(path) = empirical_json {
        let mut s = store.unwrap_or_default();
        match s.merge_empirical_json(path) {
            Ok(n) => tracing::info!("Loaded {n} custom empirical entries from {}", path.display()),
            Err(e) => tracing::warn!("Failed loading {}: {e}", path.display()),
        }
        store = Some(s);
    }

    let emp_arc = store.map(Arc::new);
    let seeder = Arc::new(ChartSeeder::new(emp_arc.clone(), !no_ensemble));
    (seeder, emp_arc)
}

async fn fetch_osu_app_token(http: &reqwest::Client, client_id: &str, client_secret: &str) -> Result<String> {
    let tok: TokenResp = http
        .post("https://osu.ppy.sh/oauth/token")
        .json(&serde_json::json!({
            "client_id": client_id,
            "client_secret": client_secret,
            "grant_type": "client_credentials",
            "scope": "public",
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(tok.access_token)
}

async fn fetch_beatmap_scores_hint(
    http: &reqwest::Client,
    token: &str,
    beatmap_id: i64,
    playcount: i64,
    passcount: i64,
) -> Option<LiveEmpiricalHint> {
    let url = format!("https://osu.ppy.sh/api/v2/beatmaps/{beatmap_id}/scores?mode=mania");
    for attempt in 0..3 {
        let res = match http
            .get(&url)
            .bearer_auth(token)
            .header("x-api-version", "20240529")
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => return None,
        };
        if res.status().as_u16() == 429 && attempt < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(1200 * (1u64 << attempt))).await;
            continue;
        }
        if !res.status().is_success() {
            return None;
        }
        if let Ok(parsed) = res.json::<BeatmapScoresResp>().await {
            let scores = parsed
                .scores
                .into_iter()
                .map(|s| LiveBeatmapScore {
                    accuracy: s.accuracy,
                    mods: s.mods,
                })
                .collect();
            return Some(LiveEmpiricalHint {
                playcount,
                passcount,
                scores,
            });
        }
        return None;
    }
    None
}

fn is_loved_status(status: &str) -> bool {
    let s = status.trim();
    !s.is_empty() && !s.eq_ignore_ascii_case("ranked") && !s.eq_ignore_ascii_case("approved")
}

async fn fetch_batch_playcounts(
    http: &reqwest::Client,
    token: &str,
    ids: &[i64],
) -> HashMap<i64, (i64, i64, Option<bool>)> {
    let mut out = HashMap::new();
    let total_chunks = (ids.len() + 49) / 50;
    for (chunk_idx, chunk) in ids.chunks(50).enumerate() {
        let mut url = String::from("https://osu.ppy.sh/api/v2/beatmaps?");
        for (i, bid) in chunk.iter().enumerate() {
            if i > 0 {
                url.push('&');
            }
            url.push_str(&format!("ids[]={bid}"));
        }
        for attempt in 0..4 {
            match http
                .get(&url)
                .bearer_auth(token)
                .header("x-api-version", "20240529")
                .send()
                .await
            {
                Ok(resp) => {
                    let code = resp.status().as_u16();
                    if resp.status().is_success() {
                        if let Ok(parsed) = resp.json::<BatchBeatmapsResp>().await {
                            for bm in parsed.beatmaps {
                                let is_loved = (!bm.status.trim().is_empty())
                                    .then(|| is_loved_status(&bm.status));
                                out.insert(bm.id, (bm.playcount, bm.passcount, is_loved));
                            }
                        }
                        break;
                    } else if (code == 429 || code >= 500) && attempt < 3 {
                        let backoff_ms = 1500u64 * (1u64 << attempt);
                        tracing::warn!(
                            "Batch beatmaps chunk {}/{total_chunks} got HTTP {code}; backing off {backoff_ms}ms...",
                            chunk_idx + 1
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                        continue;
                    } else {
                        tracing::warn!(
                            "Batch beatmaps chunk {}/{total_chunks} failed with HTTP {code}",
                            chunk_idx + 1
                        );
                        break;
                    }
                }
                Err(e) => {
                    if attempt < 3 {
                        let backoff_ms = 1500u64 * (1u64 << attempt);
                        tracing::warn!(
                            "Batch beatmaps chunk {}/{total_chunks} request error ({e}); backing off {backoff_ms}ms...",
                            chunk_idx + 1
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                        continue;
                    } else {
                        tracing::warn!(
                            "Batch beatmaps chunk {}/{total_chunks} failed: {e}",
                            chunk_idx + 1
                        );
                        break;
                    }
                }
            }
        }
        if ids.len() > 200 && ((chunk_idx + 1) % 20 == 0 || chunk_idx + 1 == total_chunks) {
            tracing::info!(
                "Batch metadata progress: {}/{total_chunks} chunks ({}/{} beatmaps resolved)",
                chunk_idx + 1,
                out.len(),
                ids.len()
            );
        }
        if chunk_idx + 1 < total_chunks {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        }
    }
    out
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
            maniascope_public,
            empirical_json,
            no_ensemble,
            cache_dir,
        } => {
            let rate_list = parse_rates(&rates)?;
            let (seeder, _) = init_seeder(
                &maniascope_public,
                empirical_json.as_ref(),
                no_ensemble,
                &cache_dir,
            )
            .await;

            let mut items = Vec::new();
            for entry in std::fs::read_dir(&dir)? {
                let path = entry?.path();
                if path.extension().and_then(|e| e.to_str()) != Some("osu") {
                    continue;
                }
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("0");
                let beatmap_id: i64 = stem.parse().unwrap_or(0);
                let text = std::fs::read_to_string(&path)?;
                if let Ok(seeded) = seeder.seed_beatmap_rates(beatmap_id, &text, &rate_list, None, None) {
                    for r in seeded {
                        if r.length_sec >= 60.0 && r.length_sec <= 360.0 {
                            items.push(r.into_import_item(beatmap_id, beatmap_id));
                        }
                    }
                }
            }
            tracing::info!("Analyzed {} map-rate entries from {}", items.len(), dir.display());
            deliver_items(&items, db, api_url, admin_token).await?;
        }

        Command::FetchOsu {
            pages,
            status,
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
            maniascope_public,
            empirical_json,
            no_ensemble,
            calibrate_scores,
            cache_dir,
        } => {
            let osu_status = normalize_osu_status(&status)?;
            let rate_list = Arc::new(parse_rates(&rates)?);
            let (seeder, empirical_store) = init_seeder(
                &maniascope_public,
                empirical_json.as_ref(),
                no_ensemble,
                &cache_dir,
            )
            .await;

            let http = reqwest::Client::builder()
                .user_agent("osuPvM-Indexer/0.2")
                .timeout(std::time::Duration::from_secs(20))
                .build()?;

            let mut existing_ids = std::collections::HashSet::new();
            if let Some(ref db_path) = db {
                if let Ok(conn) = Db::open(db_path) {
                    if let Ok(ids) = conn.existing_beatmap_ids() {
                        existing_ids.extend(ids);
                    }
                }
            }
            if let Some(ref url) = api_url {
                if let Some(ref token) = admin_token {
                    let export_url = format!("{}?ids_only=true", normalize_export_url(url));
                    match http
                        .get(&export_url)
                        .bearer_auth(token)
                        .timeout(std::time::Duration::from_secs(120))
                        .send()
                        .await
                    {
                        Ok(resp) if resp.status().is_success() => {
                            if let Ok(rows) = resp.json::<Vec<ExportIdEntry>>().await {
                                let before = existing_ids.len();
                                for r in rows {
                                    existing_ids.insert(r.beatmap_id());
                                }
                                tracing::info!(
                                    "Loaded {} existing beatmap IDs from live server ({})",
                                    existing_ids.len() - before,
                                    export_url
                                );
                            }
                        }
                        Ok(resp) => {
                            tracing::warn!(
                                "Could not fetch existing IDs from {export_url}: HTTP {}",
                                resp.status()
                            );
                        }
                        Err(e) => {
                            tracing::warn!("Could not fetch existing IDs from {export_url}: {e}");
                        }
                    }
                }
            }
            if !existing_ids.is_empty() {
                tracing::info!("Skipping {} beatmaps already present in catalog", existing_ids.len());
            }

            let access_token = fetch_osu_app_token(&http, &osu_client_id, &osu_client_secret).await?;

            // Collect candidate beatmaps across pages first (deduped + skip already indexed)
            let mut candidates: Vec<(i64, i64, String, String, String, String, f64, i64, i64, bool)> = Vec::new();
            let mut seen_ids = existing_ids;
            let mut cursor: Option<String> = None;
            for page in 0..pages {
                let mut url = format!(
                    "https://osu.ppy.sh/api/v2/beatmapsets/search?m=3&s={osu_status}&sort={sort}"
                );
                if !query.trim().is_empty() {
                    url.push_str("&q=");
                    url.push_str(&query.trim().replace(' ', "%20"));
                }
                if let Some(ref c) = cursor {
                    url.push_str("&cursor_string=");
                    url.push_str(c);
                }
                let mut resp_opt: Option<SearchResp> = None;
                for attempt in 0..4 {
                    let res = http.get(&url).bearer_auth(&access_token).send().await?;
                    let code = res.status().as_u16();
                    if res.status().is_success() {
                        resp_opt = Some(res.json().await?);
                        break;
                    } else if (code == 429 || code >= 500) && attempt < 3 {
                        let backoff_ms = 1500u64 * (1u64 << attempt);
                        tracing::warn!("Search page {} got HTTP {code}; backing off {backoff_ms}ms...", page + 1);
                        tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                        continue;
                    } else {
                        res.error_for_status()?;
                    }
                }
                let resp = resp_opt.ok_or_else(|| anyhow::anyhow!("search page {} failed after retries", page + 1))?;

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
                        let raw_status = if !bm.status.trim().is_empty() {
                            &bm.status
                        } else {
                            &set.status
                        };
                        let is_loved = is_loved_status(raw_status);
                        candidates.push((
                            bm.id,
                            set.id,
                            set.artist.clone(),
                            set.title.clone(),
                            bm.version.clone(),
                            set.creator.clone(),
                            bm.difficulty_rating,
                            bm.playcount,
                            bm.passcount,
                            is_loved,
                        ));
                        if max_maps > 0 && candidates.len() >= max_maps {
                            break;
                        }
                    }
                    if max_maps > 0 && candidates.len() >= max_maps {
                        break;
                    }
                }
                if pages <= 20 || (page + 1) % 10 == 0 || page + 1 == pages || (max_maps > 0 && candidates.len() >= max_maps) {
                    tracing::info!(
                        "Page {}/{pages} ({osu_status}/{sort}): {} new candidate 4K/7K beatmaps so far",
                        page + 1,
                        candidates.len()
                    );
                }
                if max_maps > 0 && candidates.len() >= max_maps {
                    break;
                }
                cursor = resp.cursor_string;
                if cursor.is_none() {
                    break;
                }
                if page + 1 < pages {
                    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                }
            }
            let total = candidates.len();
            if total == 0 {
                tracing::info!("No new candidate 4K/7K beatmaps found across searched pages.");
                return Ok(());
            }
            tracing::info!("Found {total} new candidate 4K/7K beatmaps; analyzing with concurrency={concurrency}...");

            let sem = Arc::new(Semaphore::new(concurrency.clamp(1, 16)));
            let (tx, mut rx) = tokio::sync::mpsc::channel::<(Vec<MapImportItem>, u16)>(128);
            let http_spawn = http.clone();
            let rates_spawn = rate_list.clone();
            let seeder_spawn = seeder.clone();
            let emp_spawn = empirical_store.clone();
            let token_spawn = Arc::new(access_token);
            tokio::spawn(async move {
                for (bid, bsid, artist, title, version, creator, official_sr, playcount, passcount, is_loved) in candidates {
                    let Ok(permit) = sem.clone().acquire_owned().await else {
                        break;
                    };
                    let http_c = http_spawn.clone();
                    let rates_c = rates_spawn.clone();
                    let seeder_c = seeder_spawn.clone();
                    let emp_c = emp_spawn.clone();
                    let tok_c = token_spawn.clone();
                    let tx_c = tx.clone();
                    tokio::spawn(async move {
                        let osu_url = format!("https://osu.ppy.sh/osu/{bid}");
                        let mut out = Vec::new();
                        let mut status_code = 0u16;
                        for attempt in 0..4 {
                            match http_c.get(&osu_url).send().await {
                                Ok(r) => {
                                    status_code = r.status().as_u16();
                                    if r.status().is_success() {
                                        if let Ok(text) = r.text().await {
                                            let in_msp = emp_c.as_ref().is_some_and(|e| {
                                                e.mb.contains_key(&bid)
                                                    || e.mbr.contains_key(&bid)
                                                    || e.direct_elo.contains_key(&bid)
                                            });
                                            let live_hint = if calibrate_scores && !in_msp {
                                                fetch_beatmap_scores_hint(
                                                    &http_c,
                                                    &tok_c,
                                                    bid,
                                                    playcount,
                                                    passcount,
                                                )
                                                .await
                                            } else {
                                                None
                                            };

                                            if let Ok(seeded) = seeder_c.seed_beatmap_rates(
                                                bid,
                                                &text,
                                                &rates_c,
                                                Some(official_sr),
                                                live_hint.as_ref(),
                                            ) {
                                                for mut sr in seeded {
                                                    if !artist.is_empty() {
                                                        sr.artist = artist.clone();
                                                    }
                                                    if !title.is_empty() {
                                                        sr.title = title.clone();
                                                    }
                                                    if !version.is_empty() {
                                                        sr.version = version.clone();
                                                    }
                                                    if !creator.is_empty() {
                                                        sr.creator = creator.clone();
                                                    }
                                                    let mut item = sr.into_import_item(bid, bsid);
                                                    item.is_loved = is_loved;
                                                    out.push(item);
                                                }
                                            }
                                        }
                                        break;
                                    } else if status_code == 429 && attempt < 3 {
                                        let backoff_ms = 1500u64 * (1u64 << attempt);
                                        tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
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
                    initial_rd: e.initial_rd,
                    seed_rating: e.seed_rating,
                    dominant_skill: dominant,
                    skills,
                    seed_source: e.seed_source,
                    is_loved: e.is_loved,
                });
            }
            tracing::info!("Parsed {} external rating entries", items.len());
            deliver_items(&items, db, api_url, admin_token).await?;
        }

        Command::Recalculate {
            db,
            api_url,
            admin_token,
            charts_dir,
            concurrency,
            max_maps,
            only_outdated,
            maniascope_public,
            empirical_json,
            no_ensemble,
            calibrate_scores,
            osu_client_id,
            osu_client_secret,
            cache_dir,
        } => {
            if db.is_none() && api_url.is_none() {
                bail!("provide at least one of --db or --api-url");
            }
            if let Some(ref dir) = charts_dir {
                std::fs::create_dir_all(dir)?;
            }

            let (seeder, empirical_store) = init_seeder(
                &maniascope_public,
                empirical_json.as_ref(),
                no_ensemble,
                &cache_dir,
            )
            .await;

            let http = reqwest::Client::builder()
                .user_agent("osuPvM-Indexer/0.2")
                .timeout(std::time::Duration::from_secs(30))
                .build()?;

            let import_url = api_url.as_ref().map(|u| normalize_import_url(u));
            let export_url = api_url.as_ref().map(|u| normalize_export_url(u));

            let existing_rows: Vec<MapRow> = if let Some(ref db_path) = db {
                let conn = Db::open(db_path)?;
                conn.export_all_maps()?
            } else {
                let url = export_url.as_ref().unwrap();
                let token = admin_token
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("--admin-token required for --api-url"))?;
                tracing::info!("Exporting existing maps from {url}...");
                http.get(url)
                    .bearer_auth(token)
                    .timeout(std::time::Duration::from_secs(120))
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?
            };

            let mut by_beatmap: BTreeMap<i64, Vec<MapRow>> = BTreeMap::new();
            for row in existing_rows {
                by_beatmap.entry(row.beatmap_id).or_default().push(row);
            }

            let mut work: Vec<(i64, Vec<MapRow>)> = by_beatmap
                .into_iter()
                .filter(|(_, rows)| {
                    !only_outdated
                        || rows
                            .iter()
                            .any(|r| !r.seed_source.starts_with(CURRENT_SEED_PREFIX))
                })
                .collect();
            if max_maps > 0 && work.len() > max_maps {
                work.truncate(max_maps);
            }
            let total = work.len();
            tracing::info!(
                "Recalculating ratings via {} for {total} beatmaps (concurrency={concurrency}, only_outdated={only_outdated})...",
                CURRENT_SEED_PREFIX
            );
            if total == 0 {
                return Ok(());
            }

            let osu_token: Option<Arc<String>> = if calibrate_scores {
                match (osu_client_id.as_deref(), osu_client_secret.as_deref()) {
                    (Some(cid), Some(csec)) if !cid.is_empty() && !csec.is_empty() => {
                        match fetch_osu_app_token(&http, cid, csec).await {
                            Ok(t) => Some(Arc::new(t)),
                            Err(e) => {
                                tracing::warn!("Could not obtain osu! token for score calibration: {e}");
                                None
                            }
                        }
                    }
                    _ => {
                        tracing::warn!("--calibrate-scores set without OSU_CLIENT_ID / OSU_CLIENT_SECRET; skipping live score calibration");
                        None
                    }
                }
            } else {
                None
            };

            let playcounts: Arc<HashMap<i64, (i64, i64, Option<bool>)>> = if let Some(ref tok) = osu_token {
                let unseen_ids: Vec<i64> = work
                    .iter()
                    .map(|(bid, _)| *bid)
                    .filter(|bid| {
                        !empirical_store.as_ref().is_some_and(|e| {
                            e.mb.contains_key(bid)
                                || e.mbr.contains_key(bid)
                                || e.direct_elo.contains_key(bid)
                        })
                    })
                    .collect();
                tracing::info!("Fetching playcounts for {} beatmaps missing from ManiaScope bundle...", unseen_ids.len());
                Arc::new(fetch_batch_playcounts(&http, tok, &unseen_ids).await)
            } else {
                Arc::new(HashMap::new())
            };

            let sem = Arc::new(Semaphore::new(concurrency.clamp(1, 16)));
            let (tx, mut rx) = tokio::sync::mpsc::channel::<(Vec<MapImportItem>, u16)>(128);
            let http_spawn = http.clone();
            let charts_spawn = charts_dir.map(Arc::new);
            let seeder_spawn = seeder.clone();
            let emp_spawn = empirical_store.clone();
            tokio::spawn(async move {
                for (bid, rows) in work.drain(..) {
                    let Ok(permit) = sem.clone().acquire_owned().await else {
                        break;
                    };
                    let http_c = http_spawn.clone();
                    let charts_c = charts_spawn.clone();
                    let seeder_c = seeder_spawn.clone();
                    let emp_c = emp_spawn.clone();
                    let tok_c = osu_token.clone();
                    let pc_c = playcounts.clone();
                    let tx_c = tx.clone();
                    tokio::spawn(async move {
                        let cache_path = charts_c.as_ref().map(|d| d.join(format!("{bid}.osu")));
                        let mut status_code = 0u16;
                        let mut fetched_from_net = false;
                        let osu_text: Option<String> = if let Some(ref p) = cache_path {
                            std::fs::read_to_string(p).ok().filter(|s| !s.trim().is_empty())
                        } else {
                            None
                        };

                        let osu_text = match osu_text {
                            Some(t) => Some(t),
                            None => {
                                fetched_from_net = true;
                                let osu_url = format!("https://osu.ppy.sh/osu/{bid}");
                                let mut got = None;
                                for attempt in 0..5 {
                                    match http_c.get(&osu_url).send().await {
                                        Ok(r) => {
                                            status_code = r.status().as_u16();
                                            if r.status().is_success() {
                                                if let Ok(t) = r.text().await {
                                                    if let Some(ref p) = cache_path {
                                                        let _ = std::fs::write(p, &t);
                                                    }
                                                    got = Some(t);
                                                }
                                                break;
                                            } else if (status_code == 429 || status_code >= 500) && attempt < 4 {
                                                let backoff_ms = 2000u64 * (1u64 << attempt);
                                                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                                                continue;
                                            } else {
                                                break;
                                            }
                                        }
                                        Err(_) if attempt < 2 => {
                                            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                                            continue;
                                        }
                                        Err(_) => break,
                                    }
                                }
                                got
                            }
                        };

                        let mut out = Vec::new();
                        if let Some(text) = osu_text {
                            let in_msp = emp_c.as_ref().is_some_and(|e| {
                                e.mb.contains_key(&bid)
                                    || e.mbr.contains_key(&bid)
                                    || e.direct_elo.contains_key(&bid)
                            });
                            let fetched_is_loved = pc_c.get(&bid).and_then(|v| v.2);
                            let live_hint = if !in_msp {
                                if let Some(ref tok) = tok_c {
                                    let (pc, passc, _) = pc_c.get(&bid).copied().unwrap_or((0, 0, None));
                                    fetch_beatmap_scores_hint(&http_c, tok, bid, pc, passc).await
                                } else {
                                    None
                                }
                            } else {
                                None
                            };

                            let rates: Vec<f64> = rows.iter().map(|r| r.rate).collect();
                            let existing_1x_sr = rows
                                .iter()
                                .find(|r| (r.rate - 1.0).abs() < 0.005)
                                .map(|r| r.stars);
                            let sample_meta = rows.first();
                            if let Ok(seeded) = seeder_c.seed_beatmap_rates(
                                bid,
                                &text,
                                &rates,
                                existing_1x_sr,
                                live_hint.as_ref(),
                            ) {
                                for sr in seeded {
                                    let bsid = sample_meta.map_or(bid, |m| m.beatmapset_id);
                                    let mut item = sr.into_import_item(bid, bsid);
                                    item.is_loved = fetched_is_loved
                                        .unwrap_or_else(|| sample_meta.map_or(false, |m| m.is_loved));
                                    if let Some(meta) = sample_meta {
                                        if item.artist.is_empty() {
                                            item.artist = meta.artist.clone();
                                        }
                                        if item.title.is_empty() {
                                            item.title = meta.title.clone();
                                        }
                                        if item.version.is_empty() {
                                            item.version = meta.version.clone();
                                        }
                                        if item.creator.is_empty() {
                                            item.creator = meta.creator.clone();
                                        }
                                    }
                                    out.push(item);
                                }
                            }
                        }

                        if fetched_from_net {
                            tokio::time::sleep(std::time::Duration::from_millis(45)).await;
                        }
                        drop(permit);
                        let _ = tx_c.send((out, status_code)).await;
                    });
                }
            });

            let mut updated_items = Vec::new();
            let mut done = 0usize;
            let mut ok_maps = 0usize;
            let mut rate_limited = 0usize;
            let mut failed = 0usize;
            while let Some((v, code)) = rx.recv().await {
                done += 1;
                if !v.is_empty() {
                    ok_maps += 1;
                    updated_items.extend(v);
                } else if code == 429 {
                    rate_limited += 1;
                } else {
                    failed += 1;
                }
                if done % 100 == 0 || done == total {
                    tracing::info!(
                        "Recalculate progress: {done}/{total} beatmaps (ok={ok_maps}, 429={rate_limited}, failed={failed}, rows={})",
                        updated_items.len()
                    );
                }
            }

            if !updated_items.is_empty() {
                deliver_items(&updated_items, db, import_url, admin_token).await?;
            }
            tracing::info!(
                "Recalculate complete: {ok_maps}/{total} beatmaps updated ({} map-rate rows, 429={rate_limited}, failed={failed})",
                updated_items.len()
            );
        }

        Command::SyncStatus {
            db,
            api_url,
            admin_token,
            osu_client_id,
            osu_client_secret,
        } => {
            if db.is_none() && api_url.is_none() {
                bail!("provide at least one of --db or --api-url");
            }
            let http = reqwest::Client::builder()
                .user_agent("osuPvM-Indexer/0.2")
                .timeout(std::time::Duration::from_secs(30))
                .build()?;

            let import_url = api_url.as_ref().map(|u| normalize_import_url(u));
            let export_url = api_url.as_ref().map(|u| normalize_export_url(u));

            let existing_rows: Vec<MapRow> = if let Some(ref db_path) = db {
                let conn = Db::open(db_path)?;
                conn.export_all_maps()?
            } else {
                let url = export_url.as_ref().unwrap();
                let token = admin_token
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("--admin-token required for --api-url"))?;
                tracing::info!("Exporting existing maps from {url}...");
                http.get(url)
                    .bearer_auth(token)
                    .timeout(std::time::Duration::from_secs(120))
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?
            };

            let mut unique_ids: Vec<i64> = existing_rows.iter().map(|r| r.beatmap_id).collect();
            unique_ids.sort_unstable();
            unique_ids.dedup();
            tracing::info!(
                "Syncing osu! ranked/loved status for {} unique beatmaps ({} map-rate rows)...",
                unique_ids.len(),
                existing_rows.len()
            );
            if unique_ids.is_empty() {
                return Ok(());
            }

            let token = fetch_osu_app_token(&http, &osu_client_id, &osu_client_secret).await?;
            let meta = fetch_batch_playcounts(&http, &token, &unique_ids).await;
            let resolved_count = meta.len();
            let loved_count = meta.values().filter(|v| v.2 == Some(true)).count();

            let mut changed_items: Vec<MapImportItem> = Vec::new();
            let mut changed_beatmaps = std::collections::HashSet::new();
            for row in &existing_rows {
                let Some(new_is_loved) = meta.get(&row.beatmap_id).and_then(|v| v.2) else {
                    continue;
                };
                if new_is_loved != row.is_loved {
                    changed_beatmaps.insert(row.beatmap_id);
                    changed_items.push(map_row_to_import_item(row, new_is_loved));
                }
            }

            tracing::info!(
                "Status scan complete: resolved {resolved_count}/{} beatmaps ({loved_count} loved); updating {} beatmaps ({} map-rate rows)",
                unique_ids.len(),
                changed_beatmaps.len(),
                changed_items.len()
            );
            if !changed_items.is_empty() {
                deliver_items(&changed_items, db, import_url, admin_token).await?;
            }
            tracing::info!("SyncStatus complete.");
        }
    }

    Ok(())
}

fn map_row_to_import_item(row: &MapRow, is_loved: bool) -> MapImportItem {
    MapImportItem {
        beatmap_id: row.beatmap_id,
        beatmapset_id: row.beatmapset_id,
        rate: row.rate,
        keys: row.keys,
        artist: row.artist.clone(),
        title: row.title.clone(),
        version: row.version.clone(),
        creator: row.creator.clone(),
        od: row.od,
        bpm: row.bpm,
        length_sec: row.length_sec,
        ln_ratio: row.ln_ratio,
        stars: row.stars,
        initial_rating: row.rating,
        initial_rd: Some(row.rd),
        seed_rating: Some(row.seed_rating),
        dominant_skill: row.dominant_skill.clone(),
        skills: row.skills,
        seed_source: row.seed_source.clone(),
        is_loved,
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ExportIdEntry {
    Id(i64),
    Row { beatmap_id: i64 },
}

impl ExportIdEntry {
    fn beatmap_id(&self) -> i64 {
        match *self {
            ExportIdEntry::Id(id) => id,
            ExportIdEntry::Row { beatmap_id } => beatmap_id,
        }
    }
}

fn normalize_osu_status(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "leaderboard" | "ranked+loved" | "both" => Ok("leaderboard"),
        "ranked" => Ok("ranked"),
        "loved" => Ok("loved"),
        other => bail!("unsupported --status '{other}'; expected one of: leaderboard, ranked, loved"),
    }
}

fn normalize_import_url(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    if trimmed.ends_with("/api/admin/maps/import") {
        trimmed.to_string()
    } else if let Some(base) = trimmed.strip_suffix("/api/admin/maps/export") {
        format!("{base}/api/admin/maps/import")
    } else {
        format!("{trimmed}/api/admin/maps/import")
    }
}

fn normalize_export_url(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    if trimmed.ends_with("/api/admin/maps/export") {
        trimmed.to_string()
    } else if let Some(base) = trimmed.strip_suffix("/api/admin/maps/import") {
        format!("{base}/api/admin/maps/export")
    } else {
        format!("{trimmed}/api/admin/maps/export")
    }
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

async fn post_import_batch(
    http: &reqwest::Client,
    url: &str,
    token: &str,
    payload: &[&MapImportItem],
) -> Result<()> {
    let mut last_err = None;
    for attempt in 0..3 {
        match http.post(url).bearer_auth(token).json(payload).send().await {
            Ok(res) if res.status().is_success() => return Ok(()),
            Ok(res) => {
                let status = res.status();
                let body = res.text().await.unwrap_or_default();
                let retryable = status.is_server_error() || status.as_u16() == 429;
                last_err = Some(anyhow::anyhow!("HTTP {status} from {url}: {body}"));
                if !retryable || attempt == 2 {
                    break;
                }
            }
            Err(e) => {
                last_err = Some(e.into());
                if attempt == 2 {
                    break;
                }
            }
        }
        let delay = 2000u64 * (1u64 << attempt);
        tracing::warn!("Import batch failed (attempt {}); retrying in {delay}ms...", attempt + 1);
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("import batch failed")))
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
    if let Some(raw_url) = api_url {
        let url = normalize_import_url(&raw_url);
        let token = admin_token.ok_or_else(|| anyhow::anyhow!("--admin-token required for --api-url"))?;
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .build()?;
        // Group by Firestore shard (beatmap_id % 64) so each shard document is written once per bulk upload
        let mut by_shard: Vec<Vec<&MapImportItem>> = vec![Vec::new(); 64];
        for item in items {
            let shard = (item.beatmap_id.unsigned_abs() % 64) as usize;
            by_shard[shard].push(item);
        }
        let mut batch: Vec<&MapImportItem> = Vec::with_capacity(500);
        let mut batches_sent = 0usize;
        for shard_items in by_shard {
            if shard_items.is_empty() {
                continue;
            }
            if !batch.is_empty() && batch.len() + shard_items.len() > 500 {
                post_import_batch(&http, &url, &token, &batch).await?;
                batches_sent += 1;
                batch.clear();
            }
            if shard_items.len() > 500 {
                for chunk in shard_items.chunks(500) {
                    post_import_batch(&http, &url, &token, chunk).await?;
                    batches_sent += 1;
                }
            } else {
                batch.extend(shard_items);
            }
        }
        if !batch.is_empty() {
            post_import_batch(&http, &url, &token, &batch).await?;
            batches_sent += 1;
        }
        tracing::info!("Uploaded {} rows to {url} in {batches_sent} shard-aligned batches", items.len());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_osu_status_values() {
        assert_eq!(normalize_osu_status("leaderboard").unwrap(), "leaderboard");
        assert_eq!(normalize_osu_status("RANKED").unwrap(), "ranked");
        assert_eq!(normalize_osu_status(" loved ").unwrap(), "loved");
        assert!(normalize_osu_status("graveyard").is_err());
    }

    #[test]
    fn classifies_loved_status() {
        assert!(!is_loved_status("ranked"));
        assert!(!is_loved_status("RANKED"));
        assert!(!is_loved_status("approved"));
        assert!(!is_loved_status(""));
        assert!(is_loved_status("loved"));
        assert!(is_loved_status(" Loved "));
    }

    #[test]
    fn normalizes_admin_api_urls() {
        assert_eq!(
            normalize_import_url("https://osupvm.example.com"),
            "https://osupvm.example.com/api/admin/maps/import"
        );
        assert_eq!(
            normalize_export_url("https://osupvm.example.com/api/admin/maps/import"),
            "https://osupvm.example.com/api/admin/maps/export"
        );
    }

    #[test]
    fn maps_row_to_import_item_preserving_fields() {
        let row = MapRow {
            beatmap_id: 12345,
            beatmapset_id: 678,
            rate: 1.1,
            keys: 4,
            artist: "Art".into(),
            title: "Song".into(),
            version: "4K Hard".into(),
            creator: "Mapper".into(),
            od: 8.5,
            bpm: 198.0,
            length_sec: 110.0,
            ln_ratio: 0.2,
            stars: 5.1,
            dominant_skill: "Stream".into(),
            skills: SkillVector {
                stream: 0.8,
                ..SkillVector::default()
            },
            seed_source: "ms-calc-v2".into(),
            rating: 1620.0,
            seed_rating: 1580.0,
            rd: 105.0,
            sigma: 0.06,
            wins: 3,
            matches_played: 5,
            letter_rank: "S+".into(),
            is_loved: false,
        };
        let item = map_row_to_import_item(&row, true);
        assert_eq!(item.beatmap_id, 12345);
        assert_eq!(item.beatmapset_id, 678);
        assert!((item.rate - 1.1).abs() < 1e-6);
        assert_eq!(item.keys, 4);
        assert_eq!(item.artist, "Art");
        assert_eq!(item.title, "Song");
        assert_eq!(item.version, "4K Hard");
        assert_eq!(item.creator, "Mapper");
        assert!((item.initial_rating - 1620.0).abs() < 1e-6);
        assert_eq!(item.initial_rd, Some(105.0));
        assert_eq!(item.seed_rating, Some(1580.0));
        assert_eq!(item.dominant_skill, "Stream");
        assert!((item.skills.stream - 0.8).abs() < 1e-6);
        assert_eq!(item.seed_source, "ms-calc-v2");
        assert!(item.is_loved);
    }
}
