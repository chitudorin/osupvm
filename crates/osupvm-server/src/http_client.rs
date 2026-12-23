use anyhow::Result;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HOST, USER_AGENT};
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper::{Method, Request, StatusCode, Uri};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

/// Percent-encode a string for URL query parameters (RFC 3986 unreserved preserved).
pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Minimal adapter between `tokio::io::{AsyncRead, AsyncWrite}` and `hyper::rt::{Read, Write}`.
struct TokioIo<T>(T);

impl<T: AsyncRead + Unpin> Read for TokioIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        let mut tbuf = ReadBuf::uninit(unsafe { buf.as_mut() });
        match Pin::new(&mut self.0).poll_read(cx, &mut tbuf) {
            Poll::Ready(Ok(())) => {
                let n = tbuf.filled().len();
                unsafe { buf.advance(n) };
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

impl<T: AsyncWrite + Unpin> Write for TokioIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

enum MaybeTlsStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for MaybeTlsStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            MaybeTlsStream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            MaybeTlsStream::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for MaybeTlsStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            MaybeTlsStream::Plain(s) => Pin::new(s).poll_write(cx, buf),
            MaybeTlsStream::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            MaybeTlsStream::Plain(s) => Pin::new(s).poll_flush(cx),
            MaybeTlsStream::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            MaybeTlsStream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            MaybeTlsStream::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

fn load_system_root_store() -> (RootCertStore, usize) {
    let mut store = RootCertStore::empty();
    let env_path = std::env::var("SSL_CERT_FILE").ok();
    let candidates = [
        env_path.as_deref(),
        Some("/etc/ssl/certs/ca-certificates.crt"),
        Some("/etc/ssl/certs/ca-bundle.crt"),
        Some("/etc/pki/tls/certs/ca-bundle.crt"),
        Some("/etc/ssl/cert.pem"),
    ];
    let Some(pem) = candidates
        .into_iter()
        .flatten()
        .find_map(|p| std::fs::read_to_string(p).ok())
    else {
        return (store, 0);
    };

    let mut count = 0usize;
    let mut rest = pem.as_str();
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    while let Some(s) = rest.find(BEGIN) {
        let after = &rest[s + BEGIN.len()..];
        let Some(e) = after.find(END) else { break };
        let b64: String = after[..e]
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        if let Ok(der) = BASE64.decode(&b64) {
            if store.add(CertificateDer::from(der)).is_ok() {
                count += 1;
            }
        }
        rest = &after[e + END.len()..];
    }
    (store, count)
}

pub struct HttpResponse {
    pub status: StatusCode,
    pub body: Bytes,
}

impl HttpResponse {
    pub fn is_success(&self) -> bool {
        self.status.is_success()
    }
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        Ok(serde_json::from_slice(&self.body)?)
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[derive(Clone)]
pub struct HttpClient {
    tls: TlsConnector,
    timeout: Duration,
    user_agent: &'static str,
}

impl HttpClient {
    pub fn new(timeout: Duration, user_agent: &'static str) -> Self {
        let (root_store, loaded) = load_system_root_store();
        if loaded == 0 {
            tracing::warn!("No system CA certificates found; HTTPS requests may fail");
        }
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("rustls versions")
            .with_root_certificates(root_store)
            .with_no_client_auth();
        Self {
            tls: TlsConnector::from(Arc::new(cfg)),
            timeout,
            user_agent,
        }
    }

    pub async fn request(
        &self,
        method: Method,
        url: &str,
        bearer: Option<&str>,
        headers: &[(&str, &str)],
        body: Option<Bytes>,
    ) -> Result<HttpResponse> {
        let uri: Uri = url.parse()?;
        let scheme = uri.scheme_str().unwrap_or("http");
        let is_https = scheme.eq_ignore_ascii_case("https");
        let host = uri
            .host()
            .ok_or_else(|| anyhow::anyhow!("invalid URL host: {url}"))?
            .to_string();
        let port = uri.port_u16().unwrap_or(if is_https { 443 } else { 80 });
        let host_hdr = match uri.port_u16() {
            Some(p) => format!("{host}:{p}"),
            None => host.clone(),
        };
        let path_q = uri
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or("/");

        let mut builder = Request::builder()
            .method(method)
            .uri(path_q)
            .header(HOST, host_hdr)
            .header(USER_AGENT, self.user_agent)
            .header("connection", "close");
        if let Some(tok) = bearer {
            builder = builder.header(AUTHORIZATION, format!("Bearer {tok}"));
        }
        for &(k, v) in headers {
            builder = builder.header(k, v);
        }
        let payload = if let Some(b) = body {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Full::new(b)
        } else {
            Full::new(Bytes::new())
        };
        let req = builder.body(payload)?;

        let tls = self.tls.clone();
        let fut = async move {
            let tcp = TcpStream::connect((host.as_str(), port)).await?;
            let _ = tcp.set_nodelay(true);
            let stream = if is_https {
                let server_name = ServerName::try_from(host)
                    .map_err(|e| anyhow::anyhow!("invalid TLS server name: {e}"))?;
                let tls_stream = tls.connect(server_name, tcp).await?;
                MaybeTlsStream::Tls(Box::new(tls_stream))
            } else {
                MaybeTlsStream::Plain(tcp)
            };
            let (mut sender, conn) = http1::handshake(TokioIo(stream)).await?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let resp = sender.send_request(req).await?;
            let status = resp.status();
            let body: Incoming = resp.into_body();
            let bytes = body.collect().await?.to_bytes();
            Ok::<HttpResponse, anyhow::Error>(HttpResponse {
                status,
                body: bytes,
            })
        };

        tokio::time::timeout(self.timeout, fut).await?
    }

    pub async fn get(
        &self,
        url: &str,
        bearer: Option<&str>,
        headers: &[(&str, &str)],
    ) -> Result<HttpResponse> {
        self.request(Method::GET, url, bearer, headers, None).await
    }

    pub async fn post_json<T: Serialize>(
        &self,
        url: &str,
        bearer: Option<&str>,
        body: &T,
    ) -> Result<HttpResponse> {
        let bytes = Bytes::from(serde_json::to_vec(body)?);
        self.request(Method::POST, url, bearer, &[], Some(bytes))
            .await
    }

    pub async fn patch_json<T: Serialize>(
        &self,
        url: &str,
        bearer: Option<&str>,
        body: &T,
    ) -> Result<HttpResponse> {
        let bytes = Bytes::from(serde_json::to_vec(body)?);
        self.request(Method::PATCH, url, bearer, &[], Some(bytes))
            .await
    }

    pub async fn delete(&self, url: &str, bearer: Option<&str>) -> Result<HttpResponse> {
        self.request(Method::DELETE, url, bearer, &[], None).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn url_encode_escapes_reserved() {
        assert_eq!(url_encode("abc-123_4.5~"), "abc-123_4.5~");
        assert_eq!(url_encode("a b+c/d=e"), "a%20b%2Bc%2Fd%3De");
    }

    #[test]
    fn loads_system_ca_certs() {
        let (_store, count) = load_system_root_store();
        assert!(count > 0, "expected >0 system CA certs loaded on Linux host");
    }

    #[tokio::test]
    async fn local_http_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await.unwrap();
            let body = r#"{"ok":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let client = HttpClient::new(Duration::from_secs(5), "test-agent");
        let res = client
            .get(
                &format!("http://{addr}/ping"),
                Some("tok123"),
                &[("x-api-version", "20240529")],
            )
            .await
            .unwrap();
        assert!(res.is_success());
        let v: serde_json::Value = res.json().unwrap();
        assert_eq!(v["ok"], true);
        srv.await.unwrap();
    }
}
