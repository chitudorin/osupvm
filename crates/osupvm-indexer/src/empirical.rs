use anyhow::{bail, Context, Result};
use osupvm_core::glicko2::ms_overall_to_rating;
use osupvm_core::mods::{extract_rate, LazerMod};
use reqwest::header::RANGE;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

const MSP_MAGIC: &[u8; 8] = b"MSPUB001";
const MANIASCOPE_RELEASE_TAG: &str = "v1.23.0";
const MAX_MSP_HEADER_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EmpiricalEntry {
    pub offset_elo: f64,
    #[serde(default = "default_n")]
    pub n: f64,
}

fn default_n() -> f64 {
    20.0
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EmpiricalStore {
    pub calc_id: String,
    pub slopes: HashMap<i64, f64>,
    pub mb: HashMap<i64, (f64, f64)>,
    pub mbr: HashMap<i64, Vec<(f64, f64, f64)>>,
    #[serde(default)]
    pub direct_elo: HashMap<i64, EmpiricalEntry>,
}

#[derive(Debug, Clone)]
pub struct LiveBeatmapScore {
    pub accuracy: f64, // 0.0..=1.0
    pub mods: Vec<LazerMod>,
}

#[derive(Debug, Clone)]
pub struct LiveEmpiricalHint {
    pub playcount: i64,
    pub passcount: i64,
    pub scores: Vec<LiveBeatmapScore>,
}

#[derive(Deserialize, Default)]
struct MspPopulation {
    #[serde(default)]
    slope: Vec<(i64, f64)>,
    #[serde(default)]
    mb: Vec<(i64, f64, f64)>,
    #[serde(default)]
    mbr: Vec<(i64, f64, f64, f64)>,
}

#[derive(Deserialize)]
struct MspMetaHeader {
    #[serde(default)]
    calc: String,
    #[serde(default)]
    pop: MspPopulation,
    #[serde(default)]
    pop_lazer: Option<MspPopulation>,
}

pub fn parse_msp_header_bytes(header_json: &[u8]) -> Result<EmpiricalStore> {
    let meta: MspMetaHeader =
        serde_json::from_slice(header_json).context("failed to parse MSPUB001 JSON header")?;
    let mut store = EmpiricalStore {
        calc_id: meta.calc,
        ..EmpiricalStore::default()
    };

    let apply_pop = |store: &mut EmpiricalStore, pop: &MspPopulation| {
        for &(k, s) in &pop.slope {
            if s.is_finite() && s > 0.0 {
                store.slopes.insert(k, s);
            }
        }
        for &(bid, val, n) in &pop.mb {
            if val.is_finite() && n.is_finite() && n > 0.0 {
                store.mb.insert(bid, (val, n));
            }
        }
        for &(bid, rate, val, n) in &pop.mbr {
            if rate.is_finite() && rate > 0.0 && val.is_finite() && n.is_finite() && n > 0.0 {
                store.mbr.entry(bid).or_default().push((rate.ln(), val, n));
            }
        }
    };

    apply_pop(&mut store, &meta.pop);
    if let Some(ref pop_lazer) = meta.pop_lazer {
        // Prefer lazer-specific empirical fits when present, without dropping base map entries
        let mut lazer_mbr: HashMap<i64, Vec<(f64, f64, f64)>> = HashMap::new();
        for &(bid, rate, val, n) in &pop_lazer.mbr {
            if rate.is_finite() && rate > 0.0 && val.is_finite() && n.is_finite() && n > 0.0 {
                lazer_mbr.entry(bid).or_default().push((rate.ln(), val, n));
            }
        }
        for (bid, entries) in lazer_mbr {
            store.mbr.insert(bid, entries);
        }
        for &(bid, val, n) in &pop_lazer.mb {
            if val.is_finite() && n.is_finite() && n > 0.0 {
                store.mb.insert(bid, (val, n));
            }
        }
        for &(k, s) in &pop_lazer.slope {
            if s.is_finite() && s > 0.0 {
                store.slopes.insert(k, s);
            }
        }
    }

    for entries in store.mbr.values_mut() {
        entries.sort_by(|a, b| a.0.total_cmp(&b.0));
    }

    Ok(store)
}

pub fn load_from_msp_file(path: &Path) -> Result<EmpiricalStore> {
    let mut f = std::fs::File::open(path)
        .with_context(|| format!("failed to open ManiaScope bundle {}", path.display()))?;
    let mut prefix = [0u8; 16];
    f.read_exact(&mut prefix)?;
    if &prefix[..8] != MSP_MAGIC {
        bail!("{} does not have MSPUB001 magic header", path.display());
    }
    let header_len = u64::from_le_bytes(prefix[8..16].try_into().unwrap()) as usize;
    if header_len == 0 || header_len > MAX_MSP_HEADER_BYTES {
        bail!("invalid MSPUB001 header size {header_len}");
    }
    let mut header_buf = vec![0u8; header_len];
    f.read_exact(&mut header_buf)?;
    parse_msp_header_bytes(&header_buf)
}

pub async fn load_or_fetch_maniascope(
    mode: &str,
    calc_id: &str,
    cache_dir: &Path,
) -> Result<Option<EmpiricalStore>> {
    let trimmed = mode.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("none") {
        return Ok(None);
    }

    if !trimmed.eq_ignore_ascii_case("auto") {
        let p = Path::new(trimmed);
        if p.extension().and_then(|e| e.to_str()) == Some("json") {
            let bytes = std::fs::read(p)?;
            let store: EmpiricalStore = serde_json::from_slice(&bytes)?;
            return Ok(Some(store));
        }
        return load_from_msp_file(p).map(Some);
    }

    let cache_path = cache_dir.join(format!("maniascope-empirical-{calc_id}.json"));
    if cache_path.is_file() {
        if let Ok(bytes) = std::fs::read(&cache_path) {
            if let Ok(store) = serde_json::from_slice::<EmpiricalStore>(&bytes) {
                tracing::info!(
                    "Loaded cached ManiaScope empirical offsets ({} mb, {} mbr) from {}",
                    store.mb.len(),
                    store.mbr.len(),
                    cache_path.display()
                );
                return Ok(Some(store));
            }
        }
    }

    let url = std::env::var("MANIASCOPE_PUBLIC_URL").unwrap_or_else(|_| {
        format!(
            "https://github.com/robby250/maniascope/releases/download/{MANIASCOPE_RELEASE_TAG}/public-{calc_id}.msp"
        )
    });

    let http = reqwest::Client::builder()
        .user_agent("osuPvM-Indexer/0.2")
        .timeout(std::time::Duration::from_secs(60))
        .build()?;

    let store = fetch_msp_header_via_range(&http, &url).await?;
    if let Err(e) = std::fs::create_dir_all(cache_dir) {
        tracing::warn!("Could not create empirical cache dir {}: {e}", cache_dir.display());
    } else if let Ok(json_bytes) = serde_json::to_vec(&store) {
        let _ = std::fs::write(&cache_path, json_bytes);
    }

    tracing::info!(
        "Fetched ManiaScope empirical header via HTTP Range ({} mb, {} mbr, {} slopes)",
        store.mb.len(),
        store.mbr.len(),
        store.slopes.len()
    );
    Ok(Some(store))
}

async fn fetch_msp_header_via_range(http: &reqwest::Client, url: &str) -> Result<EmpiricalStore> {
    let mut head_res = http
        .get(url)
        .header(RANGE, "bytes=0-15")
        .send()
        .await?
        .error_for_status()?;

    let mut prefix = Vec::with_capacity(16);
    while prefix.len() < 16 {
        match head_res.chunk().await? {
            Some(chunk) => prefix.extend_from_slice(&chunk),
            None => break,
        }
    }
    drop(head_res);

    if prefix.len() < 16 || &prefix[..8] != MSP_MAGIC {
        bail!("remote ManiaScope bundle at {url} missing MSPUB001 prefix");
    }
    let header_len = u64::from_le_bytes(prefix[8..16].try_into().unwrap()) as usize;
    if header_len == 0 || header_len > MAX_MSP_HEADER_BYTES {
        bail!("remote ManiaScope header length out of bounds: {header_len}");
    }

    let range_hdr = format!("bytes=16-{}", 15 + header_len);
    let mut hdr_res = http
        .get(url)
        .header(RANGE, range_hdr)
        .send()
        .await?
        .error_for_status()?;

    if hdr_res.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        if let Some(len) = hdr_res.content_length() {
            if len > (MAX_MSP_HEADER_BYTES as u64) {
                bail!("remote host ignored Range header (content-length {len}); aborting huge download");
            }
        }
    }

    let mut buf = Vec::with_capacity(header_len);
    while buf.len() < header_len {
        match hdr_res.chunk().await? {
            Some(chunk) => {
                let need = header_len - buf.len();
                let take = need.min(chunk.len());
                buf.extend_from_slice(&chunk[..take]);
            }
            None => break,
        }
    }
    drop(hdr_res);

    if buf.len() < header_len {
        bail!("truncated ManiaScope header: got {} / {} bytes", buf.len(), header_len);
    }

    parse_msp_header_bytes(&buf)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CustomEmpiricalJson {
    Map(HashMap<String, EmpiricalEntry>),
    List(Vec<CustomEmpiricalItem>),
}

#[derive(Deserialize)]
struct CustomEmpiricalItem {
    beatmap_id: i64,
    offset_elo: f64,
    #[serde(default = "default_n")]
    n: f64,
}

impl EmpiricalStore {
    pub fn merge_empirical_json(&mut self, path: &Path) -> Result<usize> {
        let raw = std::fs::read(path)
            .with_context(|| format!("failed to read empirical JSON {}", path.display()))?;
        let parsed: CustomEmpiricalJson = serde_json::from_slice(&raw)?;
        let mut count = 0usize;
        match parsed {
            CustomEmpiricalJson::Map(m) => {
                for (k, entry) in m {
                    if let Ok(bid) = k.parse::<i64>() {
                        if entry.offset_elo.is_finite() && entry.n.is_finite() && entry.n > 0.0 {
                            self.direct_elo.insert(bid, entry);
                            count += 1;
                        }
                    }
                }
            }
            CustomEmpiricalJson::List(items) => {
                for item in items {
                    if item.offset_elo.is_finite() && item.n.is_finite() && item.n > 0.0 {
                        self.direct_elo.insert(
                            item.beatmap_id,
                            EmpiricalEntry {
                                offset_elo: item.offset_elo,
                                n: item.n,
                            },
                        );
                        count += 1;
                    }
                }
            }
        }
        Ok(count)
    }

    /// Lookup empirical Elo adjustment `(offset_elo, n_eff, source_tag)` for `(beatmap_id, keys, rate)`.
    pub fn lookup_offset_elo(
        &self,
        beatmap_id: i64,
        keys: u8,
        rate: f64,
        pre_ms_overall: f64,
    ) -> Option<(f64, f64, &'static str)> {
        if let Some(entry) = self.direct_elo.get(&beatmap_id) {
            let weight = entry.n / (entry.n + 12.0);
            let adj = (entry.offset_elo * weight).clamp(-160.0, 160.0);
            return Some((adj, entry.n, "emp-json"));
        }

        if !pre_ms_overall.is_finite() || pre_ms_overall <= 0.05 || !rate.is_finite() || rate <= 0.0 {
            return None;
        }

        let (mb_val, n_eff, rate_decay) = if let Some(anchors) = self.mbr.get(&beatmap_id) {
            if anchors.is_empty() {
                return None;
            }
            let lr = rate.ln();
            let nearest_lr = anchors
                .iter()
                .map(|a| (a.0 - lr).abs())
                .fold(f64::INFINITY, f64::min);
            if nearest_lr > 0.45 {
                return None;
            }
            let (v, n) = interp_mbr(lr, anchors);
            let decay = if nearest_lr <= 0.02 {
                1.0
            } else {
                (-nearest_lr / 0.35).exp()
            };
            (v, n, decay)
        } else if let Some(&(v, n)) = self.mb.get(&beatmap_id) {
            let dist = (rate - 1.0).abs();
            let decay = (-(dist) / 0.40).exp();
            (v, n, decay)
        } else {
            return None;
        };

        let slope = self
            .slopes
            .get(&(keys as i64))
            .or_else(|| self.slopes.get(&0))
            .copied()
            .unwrap_or(2.2)
            .clamp(0.8, 5.0);

        // Positive mb in ManiaScope = more accuracy lost = harder than chart model predicted.
        let delta_ln_overall = (mb_val / slope).clamp(-0.6, 0.6);
        let pre_elo = ms_overall_to_rating(keys, pre_ms_overall);
        let adj_elo = ms_overall_to_rating(keys, pre_ms_overall * delta_ln_overall.exp());
        let raw_delta = adj_elo - pre_elo;
        let shrink = (n_eff / (n_eff + 12.0)) * rate_decay;
        let offset = (raw_delta * shrink).clamp(-160.0, 160.0);
        Some((offset, n_eff, "emp-msp"))
    }
}

fn interp_mbr(lr: f64, anchors: &[(f64, f64, f64)]) -> (f64, f64) {
    if anchors.len() == 1 || lr <= anchors[0].0 {
        return (anchors[0].1, anchors[0].2);
    }
    let last = anchors.len() - 1;
    if lr >= anchors[last].0 {
        return (anchors[last].1, anchors[last].2);
    }
    let pos = anchors.partition_point(|a| a.0 <= lr);
    let a = anchors[pos - 1];
    let b = anchors[pos];
    let span = (b.0 - a.0).max(1e-9);
    let t = ((lr - a.0) / span).clamp(0.0, 1.0);
    (a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t)
}

/// Non-censored live osu! API v2 calibration for future/unseen beatmaps.
/// Returns `Some((offset_elo, n_eff, high_variance))` when a meaningful signal exists.
pub fn compute_live_score_adjustment(
    hint: &LiveEmpiricalHint,
    pre_elo: f64,
    rate: f64,
) -> Option<(f64, f64, bool)> {
    let mut accs: Vec<f64> = hint
        .scores
        .iter()
        .filter(|s| {
            let disallowed = s.mods.iter().any(|m| {
                matches!(
                    m.acronym.to_ascii_uppercase().as_str(),
                    "EZ" | "NF" | "HO" | "NR" | "CL"
                )
            });
            if disallowed {
                return false;
            }
            let r = extract_rate(&s.mods);
            (0.97..=1.03).contains(&r) && s.accuracy.is_finite()
        })
        .map(|s| (s.accuracy * 100.0).clamp(0.0, 100.0))
        .collect();

    accs.sort_by(|a, b| b.total_cmp(a));
    let n = accs.len();
    let mut offset = 0.0;
    let mut high_variance = false;

    let tail_acc = if n >= 20 {
        let start = (n * 2 / 3).min(29).min(n - 1);
        let tail = &accs[start..n.min(50)];
        let mid = tail.len() / 2;
        Some(tail[mid])
    } else {
        None
    };

    if let Some(t_acc) = tail_acc {
        let expected_tail =
            (99.4 - ((pre_elo - 1200.0).max(0.0) / 1200.0) * 4.5).clamp(93.0, 99.4);
        if t_acc < 98.2 && t_acc < expected_tail - 0.6 {
            let weight = n as f64 / (n as f64 + 25.0);
            offset += ((expected_tail - t_acc - 0.6) * 28.0 * weight).clamp(0.0, 110.0);
        }
    }

    if hint.playcount >= 500 {
        let pass_rate = (hint.passcount as f64 / hint.playcount as f64).clamp(0.0, 1.0);
        if pass_rate < 0.08 && pre_elo < 1900.0 {
            offset += ((0.08 - pass_rate) * 650.0).clamp(0.0, 50.0);
            high_variance = true;
        } else if hint.playcount >= 2000 && pass_rate > 0.35 && pre_elo > 1800.0 {
            if let Some(t_acc) = tail_acc {
                if n >= 40 && t_acc >= 99.6 {
                    offset -= 35.0;
                }
            }
        }
    }

    let rate_scale = (-(rate - 1.0).abs() / 0.45).exp();
    let final_offset = (offset * rate_scale).clamp(-60.0, 120.0);
    if final_offset.abs() < 1.0 && !high_variance {
        None
    } else {
        Some((final_offset, (n as f64).max(10.0), high_variance))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_msp_header_and_computes_shrunk_offset() {
        let header = serde_json::json!({
            "calc": "722a47eeb209",
            "pop": {
                "slope": [[4, 2.5], [7, 2.3]],
                "mb": [[1001, 0.25, 24.0]],
                "mbr": [[2002, 1.0, -0.18, 36.0], [2002, 1.5, 0.12, 18.0]]
            },
            "pop_lazer": {
                "slope": [[4, 2.4]],
                "mb": [[1001, 0.35, 30.0]],
                "mbr": []
            }
        });
        let store = parse_msp_header_bytes(header.to_string().as_bytes()).unwrap();
        assert_eq!(store.calc_id, "722a47eeb209");
        // pop_lazer overrides 1001
        let (off1, n1, tag1) = store.lookup_offset_elo(1001, 4, 1.0, 10.0).unwrap();
        assert_eq!(tag1, "emp-msp");
        assert_eq!(n1, 30.0);
        assert!(off1 > 20.0 && off1 <= 160.0);

        // 2002 at 1.25x interpolates between -0.18 (1.0x) and +0.12 (1.5x)
        let (off2_lo, _, _) = store.lookup_offset_elo(2002, 4, 1.0, 10.0).unwrap();
        let (off2_hi, _, _) = store.lookup_offset_elo(2002, 4, 1.5, 10.0).unwrap();
        assert!(off2_lo < 0.0 && off2_hi > 0.0);
    }

    #[test]
    fn live_score_calibration_respects_ss_censoring_and_detects_hard_tails() {
        // SS-saturated easy/mid map should NOT be pushed down
        let easy_scores: Vec<LiveBeatmapScore> = (0..50)
            .map(|_| LiveBeatmapScore {
                accuracy: 0.999,
                mods: vec![],
            })
            .collect();
        let easy_hint = LiveEmpiricalHint {
            playcount: 5000,
            passcount: 3000,
            scores: easy_scores,
        };
        assert!(compute_live_score_adjustment(&easy_hint, 1300.0, 1.0).is_none());

        // Gimmick/underrated map where rank #30-50 struggles at ~95.2% on a "1350 Elo" chart -> positive nudge
        let hard_scores: Vec<LiveBeatmapScore> = (0..45)
            .map(|i| LiveBeatmapScore {
                accuracy: 0.985 - (i as f64) * 0.001,
                mods: vec![],
            })
            .collect();
        let hard_hint = LiveEmpiricalHint {
            playcount: 2000,
            passcount: 100, // 5% passrate
            scores: hard_scores,
        };
        let (adj, _n, high_var) =
            compute_live_score_adjustment(&hard_hint, 1350.0, 1.0).expect("hard map nudge");
        assert!(high_var);
        assert!(adj > 30.0 && adj <= 120.0);
    }
}
