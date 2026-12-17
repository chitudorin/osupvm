use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LazerMod {
    pub acronym: String,
    #[serde(default)]
    pub settings: Option<HashMap<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModValidation {
    pub valid: bool,
    pub rate: f64,
    pub is_lazer: bool,
    pub reason: Option<String>,
}

/// Mods allowed in ranked osuPvM (osu!lazer only):
/// - Rate mods: DT, NC, HT, DC (with custom `speed_change`)
/// - Visual/comfort parity: MR (Mirror), CS (Constant Speed / NSV equivalent)
/// - Strictly harder mods: HR, SD, PF, HD, FI, FL, CO (allowed since they only make play harder)
const WHITELISTED_MODS: &[&str] = &[
    "DT", "NC", "HT", "DC", "MR", "CS", "HR", "SD", "PF", "HD", "FI", "FL", "CO", "MU",
];

/// Extract the effective playback rate from an osu!lazer mod array.
pub fn extract_rate(mods: &[LazerMod]) -> f64 {
    for m in mods {
        let ac = m.acronym.to_uppercase();
        if matches!(ac.as_str(), "DT" | "NC" | "HT" | "DC") {
            if let Some(settings) = &m.settings {
                if let Some(sc) = settings.get("speed_change").and_then(|v| v.as_f64()) {
                    if sc.is_finite() && (0.5..=2.0).contains(&sc) {
                        return (sc * 100.0).round() / 100.0;
                    }
                }
            }
            return if ac == "DT" || ac == "NC" { 1.5 } else { 0.75 };
        }
    }
    1.0
}

/// Strictly validate an osu!lazer score's mods against the required match rate.
///
/// - Rejects `CL` (Classic / osu!stable) so the ladder stays strictly osu!lazer.
/// - Rejects `NF`, `EZ`, `HO` (Hold Off), `NR` (No Release), `DA` (Difficulty Adjust), `RD` (Random), etc.
/// - Allows rates >= `required_rate` (higher rates are allowed, lower rates are rejected).
pub fn validate_lazer_mods(mods: &[LazerMod], required_rate: f64) -> ModValidation {
    let has_classic = mods.iter().any(|m| m.acronym.eq_ignore_ascii_case("CL"));
    if has_classic {
        return ModValidation {
            valid: false,
            rate: extract_rate(mods),
            is_lazer: false,
            reason: Some("Classic (osu!stable) scores are not allowed — play on osu!lazer without Classic mod.".into()),
        };
    }

    for m in mods {
        let ac = m.acronym.to_uppercase();
        if !WHITELISTED_MODS.contains(&ac.as_str()) {
            return ModValidation {
                valid: false,
                rate: extract_rate(mods),
                is_lazer: true,
                reason: Some(format!("Mod '{ac}' is not allowed in osuPvM.")),
            };
        }
    }

    let rate = extract_rate(mods);
    if rate + 0.005 < required_rate {
        return ModValidation {
            valid: false,
            rate,
            is_lazer: true,
            reason: Some(format!(
                "Played rate {rate:.2}x is slower than required {required_rate:.2}x."
            )),
        };
    }

    ModValidation {
        valid: true,
        rate,
        is_lazer: true,
        reason: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_lazer_custom_rate() {
        let mut settings = HashMap::new();
        settings.insert("speed_change".into(), Value::from(1.2));
        let mods = vec![
            LazerMod {
                acronym: "DT".into(),
                settings: Some(settings),
            },
            LazerMod {
                acronym: "MR".into(),
                settings: None,
            },
        ];
        let v = validate_lazer_mods(&mods, 1.1);
        assert!(v.valid);
        assert!((v.rate - 1.2).abs() < 1e-6);
    }

    #[test]
    fn rejects_classic_and_disallowed_mods() {
        let cl = vec![LazerMod {
            acronym: "CL".into(),
            settings: None,
        }];
        assert!(!validate_lazer_mods(&cl, 1.0).valid);

        let nf = vec![LazerMod {
            acronym: "NF".into(),
            settings: None,
        }];
        assert!(!validate_lazer_mods(&nf, 1.0).valid);

        let nr = vec![LazerMod {
            acronym: "NR".into(),
            settings: None,
        }];
        assert!(!validate_lazer_mods(&nr, 1.0).valid);
    }
}
