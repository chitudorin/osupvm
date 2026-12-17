use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use osupvm_core::db::{Db, MapImportItem};
use osupvm_core::glicko2::{dan_to_rating, star_to_rating, SkillVector};
use osupvm_core::osu_parser::parse_and_analyze_osu;
use serde::Deserialize;
use std::path::PathBuf;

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
        #[arg(long, env = "ADMIN_TOKEN")]
        admin_token: Option<String>,
    },
    /// Fetch ranked/loved 4K & 7K mania beatmaps via osu! API v2, download .osu text, analyze, and import.
    FetchOsu {
        /// Number of osu! beatmapset search pages to fetch (50 sets per page)
        #[arg(long, default_value_t = 5)]
        pages: usize,
        /// Comma-separated playback rates to generate
        #[arg(long, default_value = "0.85,0.9,1.0,1.1,1.2,1.3")]
        rates: String,
        /// Write directly into this SQLite DB path
        #[arg(long)]
        db: Option<PathBuf>,
        /// Or POST batches to a live osuPvM server
        #[arg(long)]
        api_url: Option<String>,
        #[arg(long, env = "ADMIN_TOKEN")]
        admin_token: Option<String>,
        #[arg(long, env = "OSU_CLIENT_ID")]
        osu_client_id: String,
        #[arg(long, env = "OSU_CLIENT_SECRET")]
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
        #[arg(long, env = "ADMIN_TOKEN")]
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
    /// ManiaScope/osu star rating (used if `dan` is not set)
    stars: Option<f64>,
    /// Numeric Dan difficulty (e.g. XDC1 / Koishi / Mixed scale: 11.0 = Alpha)
    dan: Option<f64>,
    #[serde(default)]
    dominant_skill: Option<String>,
    #[serde(default)]
    skills: Option<SkillVector>,
    #[serde(default = "default_source")]
    seed_source: String,
}

fn default_od() -> f64 {
    8.0
}
fn default_bpm() -> f64 {
    160.0
}
fn default_len() -> f64 {
    150.0
}
fn default_source() -> String {
    "external".into()
}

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
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt::init();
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
            rates,
            db,
            api_url,
            admin_token,
            osu_client_id,
            osu_client_secret,
        } => {
            let rate_list = parse_rates(&rates)?;
            let http = reqwest::Client::builder()
                .user_agent("osuPvM-Indexer/0.1")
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

            let mut cursor: Option<String> = None;
            let mut items = Vec::new();
            for page in 0..pages {
                let mut url = "https://osu.ppy.sh/api/v2/beatmapsets/search?m=3&s=ranked&sort=ranked_desc".to_string();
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
                tracing::info!("Page {}: {} beatmapsets", page + 1, resp.beatmapsets.len());

                for set in resp.beatmapsets {
                    for bm in set.beatmaps {
                        let k = bm.cs.round() as u8;
                        if bm.mode_int != 3 || (k != 4 && k != 7) {
                            continue;
                        }
                        if bm.total_length < 90.0 || bm.total_length > 330.0 {
                            continue;
                        }
                        // Fetch .osu chart text (small ~20-50 KB, respectful pacing)
                        let osu_url = format!("https://osu.ppy.sh/osu/{}", bm.id);
                        let Ok(r) = http.get(&osu_url).send().await else { continue };
                        let Ok(text) = r.text().await else { continue };
                        for &rate in &rate_list {
                            if let Ok(a) = parse_and_analyze_osu(&text, rate) {
                                items.push(MapImportItem {
                                    beatmap_id: bm.id,
                                    beatmapset_id: set.id,
                                    rate,
                                    keys: a.keys,
                                    artist: set.artist.clone(),
                                    title: set.title.clone(),
                                    version: bm.version.clone(),
                                    creator: set.creator.clone(),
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
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    }
                }
                cursor = resp.cursor_string;
                if cursor.is_none() {
                    break;
                }
            }
            tracing::info!("Fetched & analyzed {} map-rate entries", items.len());
            deliver_items(&items, db, api_url, admin_token).await?;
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
        let http = reqwest::Client::new();
        for chunk in items.chunks(250) {
            http.post(&url)
                .bearer_auth(&token)
                .json(chunk)
                .send()
                .await?
                .error_for_status()?;
        }
        tracing::info!("Uploaded {} rows to {url}", items.len());
    }
    Ok(())
}
