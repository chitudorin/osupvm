use crate::auth::{
    attach_cookie, clear_session_cookie_header, current_user_id, extract_cookie, hex_encode,
    make_session_cookie_header, sign_user_cookie, OAUTH_STATE_COOKIE,
};
use crate::matchmaker::{matchmake, QueueParams, MATCH_TIMEOUT_SECS};
use crate::state::{AppState, CachedPayload};
use crate::submission::{settle_abandon, verify_and_submit};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, VARY};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use bytes::Bytes;
use osupvm_core::db::{MapImportItem, MapRow};
use osupvm_core::glicko2::{
    expected_win_prob, infer_player_rating_from_plays, pp_to_initial_rating_for_keys,
    target_acc_to_rating_offset, GlickoRating, RATING_FLOOR,
};
use osupvm_core::mods::extract_rate;
use osupvm_core::time::{parse_rfc3339_secs, unix_now_secs};
use ring::rand::{SecureRandom, SystemRandom};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub fn api_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/stats", get(get_stats))
        .route("/me", get(get_me))
        .route("/auth/osu", get(auth_osu_start))
        .route("/auth/callback", get(auth_osu_callback))
        .route("/auth/demo", post(auth_demo_login))
        .route("/auth/logout", post(auth_logout))
        .route("/match/ongoing", get(get_ongoing_match))
        .route("/match/queue", post(post_queue))
        .route("/match/practice", post(post_practice))
        .route("/match/submit", post(post_submit))
        .route("/match/resign", post(post_resign))
        .route("/users/:id", get(get_user_profile))
        .route("/leaderboard/users", get(get_user_leaderboard))
        .route("/leaderboard/maps", get(get_map_leaderboard))
        .route("/admin/maps/import", post(post_admin_import_maps))
        .route("/admin/maps/export", get(get_admin_export_maps))
}

fn json_resp<T: Serialize>(status: StatusCode, val: &T) -> Response {
    let body = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp
}

fn json_ok<T: Serialize>(val: &T) -> Response {
    json_resp(StatusCode::OK, val)
}

fn parse_json_body<T: DeserializeOwned>(body: &Bytes) -> Result<T, Response> {
    serde_json::from_slice(body).map_err(|e| {
        json_resp(
            StatusCode::BAD_REQUEST,
            &json!({ "error": format!("Invalid JSON body: {e}") }),
        )
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query(uri: &Uri) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(q) = uri.query() else { return map };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn serve_cached_json(headers: &HeaderMap, payload: &CachedPayload) -> Response {
    let accepts_gzip = headers
        .get(ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("gzip"));
    let mut resp = if accepts_gzip && !payload.gzip.is_empty() {
        let mut r = Response::new(Body::from(payload.gzip.clone()));
        r.headers_mut()
            .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        r
    } else {
        Response::new(Body::from(payload.json.clone()))
    };
    let h = resp.headers_mut();
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    h.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
    resp
}

fn calc_expected_win_prob(state: &Arc<AppState>, user_id: i64, keys: u8, map: &MapRow) -> f64 {
    let Ok(db) = state.db.read() else { return 50.0 };
    let Some(l) = db.get_user_ladder(user_id, keys).ok().flatten() else {
        return 50.0;
    };
    let p = expected_win_prob(
        GlickoRating {
            rating: l.rating,
            rd: l.rd,
            sigma: l.sigma,
        },
        GlickoRating {
            rating: map.rating,
            rd: map.rd,
            sigma: map.sigma,
        },
    );
    (p * 1000.0).round() / 10.0
}

async fn get_stats(State(state): State<Arc<AppState>>) -> Response {
    let db = state.db.read().unwrap();
    match db.get_global_stats() {
        Ok(stats) => json_ok(&json!({
            "stats": stats,
            "dev_mode": state.config.dev_mode,
            "oauth_configured": state.config.oauth_configured(),
        })),
        Err(e) => json_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": e.to_string() }),
        ),
    }
}

async fn get_me(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    let Some(uid) = current_user_id(&headers, &state) else {
        return json_ok(&json!({
            "logged_in": false,
            "dev_mode": state.config.dev_mode,
            "oauth_configured": state.config.oauth_configured(),
        }));
    };
    let db = state.db.read().unwrap();
    let user = db.get_user(uid).ok().flatten();
    let ladder_4k = db.get_user_ladder(uid, 4).ok().flatten();
    let ladder_7k = db.get_user_ladder(uid, 7).ok().flatten();
    json_ok(&json!({
        "logged_in": user.is_some(),
        "user": user,
        "ladder_4k": ladder_4k,
        "ladder_7k": ladder_7k,
        "dev_mode": state.config.dev_mode,
        "oauth_configured": state.config.oauth_configured(),
    }))
}

async fn auth_osu_start(State(state): State<Arc<AppState>>) -> Response {
    if !state.config.oauth_configured() {
        return json_resp(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "OSU_CLIENT_ID and OSU_CLIENT_SECRET are not configured. Set them in .env or use Demo Login in DEV_MODE."
            }),
        );
    }
    let mut raw = [0u8; 16];
    let _ = SystemRandom::new().fill(&mut raw);
    let csrf = hex_encode(&raw);
    let url = state.osu.authorize_url(&csrf);
    let mut headers = HeaderMap::new();
    let cookie = format!("{OAUTH_STATE_COOKIE}={csrf}; Path=/; HttpOnly; SameSite=Lax; Max-Age=600");
    attach_cookie(&mut headers, HeaderValue::from_str(&cookie).unwrap());
    (headers, Redirect::temporary(&url)).into_response()
}

async fn auth_osu_callback(
    headers: HeaderMap,
    uri: Uri,
    State(state): State<Arc<AppState>>,
) -> Response {
    let q = parse_query(&uri);
    let Some(code) = q.get("code").cloned() else {
        return Redirect::temporary("/?auth_error=missing_code").into_response();
    };
    let expected_state = extract_cookie(&headers, OAUTH_STATE_COOKIE);
    if expected_state.is_none() || expected_state.as_deref() != q.get("state").map(String::as_str)
    {
        return Redirect::temporary("/?auth_error=invalid_state").into_response();
    }

    let token = match state.osu.exchange_code(&code).await {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("OAuth exchange failed: {e}");
            return Redirect::temporary("/?auth_error=token_exchange").into_response();
        }
    };

    let me = match state.osu.get_me_mania(&token.access_token).await {
        Ok(u) => u,
        Err(e) => {
            tracing::error!("OAuth /me/mania failed: {e}");
            return Redirect::temporary("/?auth_error=profile_fetch").into_response();
        }
    };

    let overall_pp = me.statistics.as_ref().map(|s| s.pp).unwrap_or(0.0);
    let pp_4k = me
        .statistics
        .as_ref()
        .and_then(|s| s.variants.iter().find(|v| v.variant == "4k"))
        .map(|v| v.pp)
        .filter(|&p| p > 0.0)
        .unwrap_or(overall_pp);
    let pp_7k = me
        .statistics
        .as_ref()
        .and_then(|s| s.variants.iter().find(|v| v.variant == "7k"))
        .map(|v| v.pp)
        .filter(|&p| p > 0.0)
        .unwrap_or(overall_pp * 0.75);

    let pp_4k_rating = pp_to_initial_rating_for_keys(4, pp_4k);
    let pp_7k_rating = pp_to_initial_rating_for_keys(7, pp_7k);

    let is_new_user = {
        let db = state.db.read().unwrap();
        db.get_user(me.id).ok().flatten().is_none()
    };

    let (init_4k, rd_4k, init_7k, rd_7k) = if is_new_user {
        match tokio::time::timeout(
            std::time::Duration::from_secs(5),
            state.osu.get_user_best_mania_scores(me.id, 100),
        )
        .await
        {
            Ok(Ok(best_scores)) if !best_scores.is_empty() => {
                let ids: Vec<i64> = best_scores.iter().map(|s| s.beatmap_id).collect();
                let catalog_rows = {
                    let db = state.db.read().unwrap();
                    db.get_maps_by_beatmap_ids(&ids).unwrap_or_default()
                };
                let mut by_bid: HashMap<i64, Vec<MapRow>> = HashMap::new();
                for r in catalog_rows {
                    by_bid.entry(r.beatmap_id).or_default().push(r);
                }
                for rates in by_bid.values_mut() {
                    rates.sort_by(|a, b| a.rate.total_cmp(&b.rate));
                }

                let mut plays_4k: Vec<(f64, f64, f64)> = Vec::new();
                let mut plays_7k: Vec<(f64, f64, f64)> = Vec::new();

                for (idx, s) in best_scores.iter().enumerate() {
                    let has_disallowed_ease = s.mods.iter().any(|m| {
                        matches!(
                            m.acronym.to_ascii_uppercase().as_str(),
                            "EZ" | "NF" | "HO" | "NR" | "CL"
                        )
                    });
                    if has_disallowed_ease {
                        continue;
                    }
                    let rate = extract_rate(&s.mods);
                    if rate < 0.70 {
                        continue;
                    }
                    let Some(rates) = by_bid.get(&s.beatmap_id) else {
                        continue;
                    };
                    let Some((map_rating, rate_dist)) = interpolate_map_rating_at_rate(rates, rate)
                    else {
                        continue;
                    };
                    let keys = rates.first().map(|r| r.keys).unwrap_or(4);
                    let weight = (1.0 / (1.0 + rate_dist * 4.0)) * 0.95f64.powi(idx as i32);
                    let acc_pct = (s.accuracy * 100.0).clamp(50.0, 100.0);
                    if keys == 7 {
                        plays_7k.push((map_rating, acc_pct, weight));
                    } else {
                        plays_4k.push((map_rating, acc_pct, weight));
                    }
                }

                let (r4, rd4) = infer_player_rating_from_plays(&plays_4k, pp_4k_rating);
                let (r7, rd7) = infer_player_rating_from_plays(&plays_7k, pp_7k_rating);
                tracing::info!(
                    "Seeded new player {} ({}): 4K={r4:.0}±{rd4:.0} ({} matched), 7K={r7:.0}±{rd7:.0} ({} matched)",
                    me.username,
                    me.id,
                    plays_4k.len(),
                    plays_7k.len()
                );
                (r4, rd4, r7, rd7)
            }
            Ok(Err(e)) => {
                tracing::debug!("Top-100 play lookup skipped for {}: {e}", me.id);
                (pp_4k_rating, 165.0, pp_7k_rating, 165.0)
            }
            _ => (pp_4k_rating, 165.0, pp_7k_rating, 165.0),
        }
    } else {
        (pp_4k_rating, 165.0, pp_7k_rating, 165.0)
    };

    {
        let mut db = state.db.write().unwrap();
        if let Err(e) = db.upsert_user_with_rd(
            me.id,
            &me.username,
            &me.avatar_url,
            &me.country_code,
            init_4k,
            rd_4k,
            init_7k,
            rd_7k,
        ) {
            tracing::error!("upsert_user failed: {e}");
            return Redirect::temporary("/?auth_error=db_error").into_response();
        }
    }
    state.refresh_leaderboards();
    state.sync_user(me.id).await;

    let session = sign_user_cookie(me.id, &state.config.session_secret);
    let mut out_headers = HeaderMap::new();
    attach_cookie(
        &mut out_headers,
        make_session_cookie_header(&session, state.config.public_url.starts_with("https://")),
    );
    (out_headers, Redirect::temporary("/")).into_response()
}

#[derive(Deserialize)]
struct DemoLoginBody {
    username: Option<String>,
}

async fn auth_demo_login(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    if !state.config.dev_mode {
        return json_resp(
            StatusCode::FORBIDDEN,
            &json!({ "error": "DEV_MODE is disabled" }),
        );
    }
    let body: DemoLoginBody = match parse_json_body(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let username = body
        .username
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "LazerPlayer".into());
    let mut h: u64 = 1469598103934665603;
    for b in username.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(1099511628211);
    }
    let user_id = 900_000_000 + (h % 90_000_000) as i64;
    {
        let mut db = state.db.write().unwrap();
        if let Err(e) = db.upsert_user(user_id, &username, "", "RO", 1420.0, 1280.0) {
            return json_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "error": e.to_string() }),
            );
        }
    }
    state.refresh_leaderboards();
    state.sync_user(user_id).await;

    let session = sign_user_cookie(user_id, &state.config.session_secret);
    let mut resp = json_ok(&json!({ "ok": true, "user_id": user_id, "username": username }));
    attach_cookie(
        resp.headers_mut(),
        make_session_cookie_header(&session, state.config.public_url.starts_with("https://")),
    );
    resp
}

async fn auth_logout() -> Response {
    let mut resp = json_ok(&json!({ "ok": true }));
    attach_cookie(resp.headers_mut(), clear_session_cookie_header());
    resp
}

async fn get_ongoing_match(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    let Some(uid) = current_user_id(&headers, &state) else {
        return json_resp(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "Not logged in" }),
        );
    };
    let db = state.db.read().unwrap();
    let ongoing = db.get_ongoing_match(uid).ok().flatten();
    let Some(m) = ongoing else {
        return json_ok(&json!({ "match": Value::Null }));
    };
    let map = db.get_map(m.beatmap_id, m.rate).ok().flatten();
    let ladder = db.get_user_ladder(uid, m.keys).ok().flatten();
    let created = parse_rfc3339_secs(&m.created_at).unwrap_or_else(unix_now_secs);
    let elapsed = unix_now_secs() - created;
    let remaining_sec = (MATCH_TIMEOUT_SECS - elapsed).max(0);
    let exp_prob = match (&ladder, &map) {
        (Some(l), Some(mp)) => expected_win_prob(
            GlickoRating {
                rating: l.rating,
                rd: l.rd,
                sigma: l.sigma,
            },
            GlickoRating {
                rating: mp.rating,
                rd: mp.rd,
                sigma: mp.sigma,
            },
        ),
        _ => 0.5,
    };
    json_ok(&json!({
        "match": m,
        "map": map,
        "remaining_sec": remaining_sec,
        "expected_win_prob": (exp_prob * 1000.0).round() / 10.0,
    }))
}

#[derive(Deserialize)]
struct QueueReq {
    keys: u8,
}

async fn post_queue(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let Some(uid) = current_user_id(&headers, &state) else {
        return json_resp(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "Login with osu! first" }),
        );
    };
    let body: QueueReq = match parse_json_body(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if body.keys != 4 && body.keys != 7 {
        return json_resp(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "keys must be 4 or 7" }),
        );
    }
    match matchmake(
        &state,
        uid,
        QueueParams {
            keys: body.keys,
            mode: "RANKED".into(),
            skill_focus: None,
            target_acc: 95.0,
            rating_offset: 0.0,
            pp_mode: false,
        },
    )
    .await
    {
        Ok((m, map)) => {
            let exp_win = calc_expected_win_prob(&state, uid, body.keys, &map);
            let created = parse_rfc3339_secs(&m.created_at).unwrap_or_else(unix_now_secs);
            let rem = (MATCH_TIMEOUT_SECS - (unix_now_secs() - created)).max(0);
            json_ok(&json!({
                "match": m,
                "map": map,
                "remaining_sec": rem,
                "expected_win_prob": exp_win,
            }))
        }
        Err(e) => json_resp(StatusCode::BAD_REQUEST, &json!({ "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct PracticeReq {
    keys: u8,
    skill: Option<String>,
    target_acc: Option<f64>,
    #[serde(default)]
    pp_mode: bool,
}

async fn post_practice(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let Some(uid) = current_user_id(&headers, &state) else {
        return json_resp(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "Login with osu! first" }),
        );
    };
    let body: PracticeReq = match parse_json_body(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if body.keys != 4 && body.keys != 7 {
        return json_resp(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "keys must be 4 or 7" }),
        );
    }
    let target_acc = body.target_acc.unwrap_or(95.0).clamp(90.0, 99.5);
    let rating_offset = target_acc_to_rating_offset(target_acc);
    match matchmake(
        &state,
        uid,
        QueueParams {
            keys: body.keys,
            mode: "PRACTICE".into(),
            skill_focus: body.skill,
            target_acc,
            rating_offset,
            pp_mode: body.pp_mode,
        },
    )
    .await
    {
        Ok((m, map)) => {
            let exp_win = calc_expected_win_prob(&state, uid, body.keys, &map);
            let created = parse_rfc3339_secs(&m.created_at).unwrap_or_else(unix_now_secs);
            let rem = (MATCH_TIMEOUT_SECS - (unix_now_secs() - created)).max(0);
            json_ok(&json!({
                "match": m,
                "map": map,
                "remaining_sec": rem,
                "expected_win_prob": exp_win,
            }))
        }
        Err(e) => json_resp(StatusCode::BAD_REQUEST, &json!({ "error": e.to_string() })),
    }
}

#[derive(Deserialize, Default)]
struct SubmitReq {
    demo_accuracy: Option<f64>,
    demo_passed: Option<bool>,
}

async fn post_submit(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let Some(uid) = current_user_id(&headers, &state) else {
        return json_resp(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "Not logged in" }),
        );
    };
    let req: SubmitReq = if body.is_empty() {
        SubmitReq::default()
    } else {
        match parse_json_body(&body) {
            Ok(b) => b,
            Err(r) => return r,
        }
    };
    match verify_and_submit(&state, uid, req.demo_accuracy, req.demo_passed).await {
        Ok(res) => json_ok(&res),
        Err(e) => json_resp(
            StatusCode::BAD_GATEWAY,
            &json!({ "success": false, "message": e.to_string() }),
        ),
    }
}

async fn post_resign(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    let Some(uid) = current_user_id(&headers, &state) else {
        return json_resp(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "Not logged in" }),
        );
    };
    let ongoing = {
        let db = state.db.read().unwrap();
        db.get_ongoing_match(uid).ok().flatten()
    };
    let Some(m) = ongoing else {
        return json_ok(&json!({ "success": false, "message": "No active match" }));
    };
    match settle_abandon(&state, m.match_id, "RESIGN").await {
        Ok(res) => json_ok(&res),
        Err(e) => json_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": e.to_string() }),
        ),
    }
}

async fn get_user_profile(
    Path(user_id): Path<i64>,
    uri: Uri,
    State(state): State<Arc<AppState>>,
) -> Response {
    let q = parse_query(&uri);
    let keys = if q.get("keys").map(String::as_str) == Some("7") {
        7
    } else {
        4
    };
    let db = state.db.read().unwrap();
    let Some(user) = db.get_user(user_id).ok().flatten() else {
        return json_resp(StatusCode::NOT_FOUND, &json!({ "error": "User not found" }));
    };
    let ladder = db.get_user_ladder(user_id, keys).ok().flatten();
    let history = db.get_user_history(user_id, keys).unwrap_or_default();
    let matches: Vec<Value> = db
        .get_user_matches(user_id, 30)
        .unwrap_or_default()
        .into_iter()
        .map(|(m, mp)| json!({ "match": m, "map": mp }))
        .collect();
    json_ok(&json!({
        "user": user,
        "ladder": ladder,
        "history": history,
        "matches": matches,
    }))
}

async fn get_user_leaderboard(
    headers: HeaderMap,
    uri: Uri,
    State(state): State<Arc<AppState>>,
) -> Response {
    let q = parse_query(&uri);
    let keys = if q.get("keys").map(String::as_str) == Some("7") {
        7
    } else {
        4
    };
    let include_all = q
        .get("all")
        .map(|s| !s.eq_ignore_ascii_case("false") && s != "0")
        .unwrap_or(true);
    if let Ok(cache) = state.cache.read() {
        let payload = match (keys, include_all) {
            (7, true) => &cache.users_7k_all,
            (7, false) => &cache.users_7k_ranked,
            (_, true) => &cache.users_4k_all,
            (_, false) => &cache.users_4k_ranked,
        };
        return serve_cached_json(&headers, payload);
    }
    json_ok(&json!([]))
}

async fn get_map_leaderboard(
    headers: HeaderMap,
    uri: Uri,
    State(state): State<Arc<AppState>>,
) -> Response {
    let q = parse_query(&uri);
    let keys = if q.get("keys").map(String::as_str) == Some("7") {
        7
    } else {
        4
    };
    let skill = q.get("skill").map(String::as_str);
    let search = q.get("q").map(String::as_str);
    let no_filter = skill.unwrap_or("All").eq_ignore_ascii_case("All")
        && search.unwrap_or("").trim().is_empty();
    if no_filter {
        if let Ok(cache) = state.cache.read() {
            let payload = if keys == 7 {
                &cache.maps_7k
            } else {
                &cache.maps_4k
            };
            return serve_cached_json(&headers, payload);
        }
    }
    let db = state.db.read().unwrap();
    let maps = db.get_map_leaderboard(keys, skill, search, 150).unwrap_or_default();
    json_ok(&maps)
}

async fn post_admin_import_maps(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    if state.config.admin_token.is_empty() {
        return json_resp(
            StatusCode::FORBIDDEN,
            &json!({ "error": "ADMIN_TOKEN not configured" }),
        );
    }
    let auth = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if auth != format!("Bearer {}", state.config.admin_token) {
        return json_resp(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "Invalid admin token" }),
        );
    }
    let items: Vec<MapImportItem> = match parse_json_body(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let mut ids: Vec<i64> = items.iter().map(|i| i.beatmap_id).collect();
    ids.sort_unstable();
    ids.dedup();
    let res = {
        let mut db = state.db.write().unwrap();
        db.upsert_maps(&items)
    };
    match res {
        Ok(n) => {
            state.refresh_leaderboards();
            state.sync_maps_bulk(&ids).await;
            json_ok(&json!({ "imported": n }))
        }
        Err(e) => json_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": e.to_string() }),
        ),
    }
}

async fn get_admin_export_maps(
    headers: HeaderMap,
    uri: Uri,
    State(state): State<Arc<AppState>>,
) -> Response {
    if state.config.admin_token.is_empty() {
        return json_resp(
            StatusCode::FORBIDDEN,
            &json!({ "error": "ADMIN_TOKEN not configured" }),
        );
    }
    let auth = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if auth != format!("Bearer {}", state.config.admin_token) {
        return json_resp(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "Invalid admin token" }),
        );
    }
    let q = parse_query(&uri);
    let ids_only = q
        .get("ids_only")
        .map(|s| s.eq_ignore_ascii_case("true") || s == "1")
        .unwrap_or(false);
    let db = state.db.read().unwrap();
    if ids_only {
        match db.all_beatmap_ids() {
            Ok(ids) => json_ok(&ids),
            Err(e) => json_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "error": e.to_string() }),
            ),
        }
    } else {
        match db.export_all_maps() {
            Ok(rows) => json_ok(&rows),
            Err(e) => json_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "error": e.to_string() }),
            ),
        }
    }
}

fn interpolate_map_rating_at_rate(rates: &[MapRow], target_rate: f64) -> Option<(f64, f64)> {
    if rates.is_empty() || !target_rate.is_finite() {
        return None;
    }
    let nearest_dist = rates
        .iter()
        .map(|r| (r.rate - target_rate).abs())
        .fold(f64::INFINITY, f64::min);
    if nearest_dist > 0.255 {
        return None;
    }
    if rates.len() == 1 {
        let est = (rates[0].rating + (target_rate - rates[0].rate) * 600.0)
            .clamp(RATING_FLOOR, 2850.0);
        return Some((est, nearest_dist));
    }

    let slope_between = |a: &MapRow, b: &MapRow| -> f64 {
        let dr = (b.rate - a.rate).max(0.01);
        let raw_slope = if a.seed_rating > 0.0 && b.seed_rating > a.seed_rating {
            (b.seed_rating - a.seed_rating) / dr
        } else {
            (b.rating - a.rating) / dr
        };
        raw_slope.clamp(200.0, 1200.0)
    };

    let first = &rates[0];
    if target_rate <= first.rate {
        let slope = slope_between(first, &rates[1]);
        let est = (first.rating + (target_rate - first.rate) * slope).clamp(RATING_FLOOR, 2850.0);
        return Some((est, nearest_dist));
    }

    let last = &rates[rates.len() - 1];
    if target_rate >= last.rate {
        let slope = slope_between(&rates[rates.len() - 2], last);
        let est = (last.rating + (target_rate - last.rate) * slope).clamp(RATING_FLOOR, 2850.0);
        return Some((est, nearest_dist));
    }

    for w in rates.windows(2) {
        if target_rate >= w[0].rate && target_rate <= w[1].rate {
            let dr = (w[1].rate - w[0].rate).max(1e-6);
            let t = ((target_rate - w[0].rate) / dr).clamp(0.0, 1.0);
            let est = w[0].rating + (w[1].rating - w[0].rating) * t;
            return Some((est.clamp(RATING_FLOOR, 2850.0), nearest_dist));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use osupvm_core::db::Db;

    #[test]
    fn parse_query_decodes_plus_and_percent() {
        let uri: Uri = "/api/leaderboard/maps?keys=7&q=Song+Title%2042%21".parse().unwrap();
        let q = parse_query(&uri);
        assert_eq!(q.get("keys").map(String::as_str), Some("7"));
        assert_eq!(q.get("q").map(String::as_str), Some("Song Title 42!"));
    }

    #[test]
    fn interpolates_and_extrapolates_catalog_rates_for_top_plays() {
        let mut db = Db::open_in_memory().unwrap();
        db.seed_demo_catalog().unwrap();
        let mut rates = db.get_map_rates(1840595).unwrap();
        rates.sort_by(|a, b| a.rate.total_cmp(&b.rate));

        let (nm, d_nm) = interpolate_map_rating_at_rate(&rates, 1.0).unwrap();
        assert!(d_nm < 1e-6);
        let exact_nm = rates.iter().find(|r| (r.rate - 1.0).abs() < 0.01).unwrap();
        assert!((nm - exact_nm.rating).abs() < 1e-6);

        let (mid, d_mid) = interpolate_map_rating_at_rate(&rates, 1.05).unwrap();
        assert!((d_mid - 0.05).abs() < 1e-6);
        let r10 = rates.iter().find(|r| (r.rate - 1.0).abs() < 0.01).unwrap().rating;
        let r11 = rates.iter().find(|r| (r.rate - 1.1).abs() < 0.01).unwrap().rating;
        assert!(mid > r10 && mid < r11);

        let (dt, d_dt) = interpolate_map_rating_at_rate(&rates, 1.5).unwrap();
        assert!((d_dt - 0.2).abs() < 1e-6);
        let r13 = rates.iter().find(|r| (r.rate - 1.3).abs() < 0.01).unwrap().rating;
        assert!(dt > r13);

        assert!(interpolate_map_rating_at_rate(&rates, 1.8).is_none());
    }
}
