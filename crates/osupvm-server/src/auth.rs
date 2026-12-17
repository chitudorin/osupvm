use crate::state::AppState;
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::sync::Arc;

type HmacSha256 = Hmac<Sha256>;
pub const SESSION_COOKIE: &str = "osupvm_session";
pub const OAUTH_STATE_COOKIE: &str = "osupvm_oauth_state";

pub fn sign_user_cookie(user_id: i64, secret: &str) -> String {
    let exp = chrono::Utc::now().timestamp() + 60 * 60 * 24 * 30;
    let payload = format!("{user_id}:{exp}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(payload.as_bytes());
    let sig = hex::encode(mac.finalize().into_bytes());
    URL_SAFE_NO_PAD.encode(format!("{payload}:{sig}"))
}

pub fn verify_user_cookie(token: &str, secret: &str) -> Option<i64> {
    let raw = URL_SAFE_NO_PAD.decode(token).ok()?;
    let decoded = String::from_utf8(raw).ok()?;
    let parts: Vec<&str> = decoded.split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let user_id: i64 = parts[0].parse().ok()?;
    let exp: i64 = parts[1].parse().ok()?;
    if exp < chrono::Utc::now().timestamp() {
        return None;
    }
    let payload = format!("{}:{}", parts[0], parts[1]);
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(payload.as_bytes());
    let expected = hex::encode(mac.finalize().into_bytes());
    if expected == parts[2] {
        Some(user_id)
    } else {
        None
    }
}

pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(COOKIE)?.to_str().ok()?;
    for pair in raw.split(';') {
        let trimmed = pair.trim();
        if let Some((k, v)) = trimmed.split_once('=') {
            if k == name {
                return Some(v.to_string());
            }
        }
    }
    None
}

pub fn current_user_id(headers: &HeaderMap, state: &Arc<AppState>) -> Option<i64> {
    let tok = extract_cookie(headers, SESSION_COOKIE)?;
    verify_user_cookie(&tok, &state.config.session_secret)
}

pub fn make_session_cookie_header(token: &str, is_https: bool) -> HeaderValue {
    let secure = if is_https { "; Secure" } else { "" };
    let val = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000{secure}"
    );
    HeaderValue::from_str(&val).expect("valid cookie header")
}

pub fn clear_session_cookie_header() -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"
    ))
    .expect("valid cookie header")
}

pub fn attach_cookie(headers: &mut HeaderMap, val: HeaderValue) {
    headers.append(SET_COOKIE, val);
}
