use crate::state::AppState;
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use osupvm_core::time::unix_now_secs;
use ring::hmac;
use std::sync::Arc;

pub const SESSION_COOKIE: &str = "osupvm_session";
pub const OAUTH_STATE_COOKIE: &str = "osupvm_oauth_state";

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(b.len() / 2);
    for pair in b.chunks_exact(2) {
        out.push((val(pair[0])? << 4) | val(pair[1])?);
    }
    Some(out)
}

pub fn sign_user_cookie(user_id: i64, secret: &str) -> String {
    let exp = unix_now_secs() + 60 * 60 * 24 * 30;
    let payload = format!("{user_id}:{exp}");
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, payload.as_bytes());
    let sig = hex_encode(tag.as_ref());
    URL_SAFE_NO_PAD.encode(format!("{payload}:{sig}"))
}

pub fn verify_user_cookie(token: &str, secret: &str) -> Option<i64> {
    let raw = URL_SAFE_NO_PAD.decode(token).ok()?;
    let decoded = String::from_utf8(raw).ok()?;
    let mut parts = decoded.split(':');
    let uid_s = parts.next()?;
    let exp_s = parts.next()?;
    let sig_hex = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let user_id: i64 = uid_s.parse().ok()?;
    let exp: i64 = exp_s.parse().ok()?;
    if exp < unix_now_secs() {
        return None;
    }
    let sig = hex_decode(sig_hex)?;
    let payload = format!("{uid_s}:{exp_s}");
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    hmac::verify(&key, payload.as_bytes(), &sig).ok()?;
    Some(user_id)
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
