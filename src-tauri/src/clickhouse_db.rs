//! ClickHouse sessions, over its HTTP interface (8123, or 8443 with TLS): each statement is one
//! request, so a session is an HTTP client and the settings it sends. HTTP rather than the native
//! protocol: one request per statement, cancellable on the server by its query_id, readable
//! formats (JSON), and a TLS client set up like for Redis and MongoDB (tls.rs).

use std::error::Error as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::{Client, StatusCode};

use crate::config::{ConnectionConfig, SslMode};
use crate::error::{Error, Result};
use crate::tls::{client_config_for, server_name, tls_failure};
use crate::tunnel::Tunnel;

#[cfg(test)]
#[path = "clickhouse_live_tests.rs"]
mod clickhouse_live_tests;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// For the short statements of browsing (version, databases).
const BROWSE_TIMEOUT: Duration = Duration::from_secs(30);

pub struct ClickHouseSession {
    client: Client,
    /// `http(s)://host:port/`: the tunnel's local port when there's one.
    url: String,
    user: String,
    password: String,
    database: Option<String>,
    pub version: String,
    // Kept alive for as long as the session; dropping it closes the tunnel.
    _tunnel: Option<Tunnel>,
}

/// TLS on: the modes that connect with it. ClickHouse's ports speak HTTP or HTTPS, not both, so
/// "if available" connects without it, as for Redis and MongoDB.
fn tls_on(cfg: &ConnectionConfig) -> bool {
    matches!(cfg.ssl_mode, SslMode::Require | SslMode::VerifyCa | SslMode::VerifyFull)
}

/// The server's host and port: the HTTPS port by default with TLS on.
pub fn target(cfg: &ConnectionConfig) -> (String, u16) {
    let host = cfg.host.trim();
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    let port = match cfg.port {
        0 if tls_on(cfg) => 8443,
        0 => 8123,
        p => p,
    };
    (host.to_owned(), port)
}

/// The host without the brackets of an IPv6 address (`[::1]` → `::1`).
fn bare(host: &str) -> &str {
    host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host)
}

/// A host name, not an IP address (IPv6 with or without its brackets).
fn is_name(host: &str) -> bool {
    bare(host).parse::<IpAddr>().is_err()
}

/// The URL to the tunnel's local port, and the name to resolve to the tunnel when it keeps the
/// host's: as the URL parser wrote it (lowercase, punycode), the name reqwest looks up.
fn tunnel_url(tls: bool, host: &str, local_port: u16) -> Result<(String, Option<String>)> {
    if !is_name(host) {
        return Ok((url(tls, "127.0.0.1", local_port), None));
    }
    let u = url(tls, host, local_port);
    let parsed = reqwest::Url::parse(&u).map_err(|e| Error::msg(format!("\"{host}\" isn't a valid host name: {e}")))?;
    let name = parsed.host_str().map(str::to_owned);
    Ok((parsed.to_string(), name))
}

fn url(tls: bool, host: &str, port: u16) -> String {
    let scheme = if tls { "https" } else { "http" };
    if host.contains(':') && !host.starts_with('[') {
        format!("{scheme}://[{host}]:{port}/")
    } else {
        format!("{scheme}://{host}:{port}/")
    }
}

impl ClickHouseSession {
    pub async fn open(cfg: &ConnectionConfig, password: Option<&str>, tunnel: Option<Tunnel>) -> Result<Self> {
        let (host, port) = target(cfg);
        let tls = tls_on(cfg);
        // The certificate is checked against the host of the settings, even through a tunnel.
        // Without TLS there's no certificate, so no name to check it against.
        let tls_config = match tls {
            true => client_config_for(cfg, Some(server_name(bare(&host))?))?,
            false => None,
        };
        let tls_config = match tls_config {
            Some(c) => (*c).clone(),
            None => plain_tls_config()?,
        };
        let mut builder =
            Client::builder().tls_backend_preconfigured(tls_config).connect_timeout(CONNECT_TIMEOUT).no_proxy();
        let url = match &tunnel {
            // A host name stays in the URL, resolved to the tunnel: it's sent as SNI and in the
            // Host header, which a proxy routing by name needs. An IP is never sent as SNI, so
            // the URL goes to the tunnel directly (FixedName still checks the certificate
            // against the host of the settings).
            Some(t) => {
                let (url, name) = tunnel_url(tls, &host, t.local_port)?;
                if let Some(name) = name {
                    builder = builder.resolve(&name, SocketAddr::from((Ipv4Addr::LOCALHOST, t.local_port)));
                }
                url
            }
            None => url(tls, &host, port),
        };
        let client = builder.build().map_err(|e| Error::msg(describe(e)))?;
        let user = cfg.user.trim();
        let mut session = ClickHouseSession {
            client,
            url,
            user: if user.is_empty() { "default".into() } else { user.into() },
            password: password.unwrap_or_default().to_owned(),
            database: cfg.database.as_deref().map(str::trim).filter(|d| !d.is_empty()).map(str::to_owned),
            version: String::new(),
            _tunnel: tunnel,
        };
        let reached = format!("{host}:{port}");
        let version = session.query_text("SELECT version()").await.map_err(|e| unreachable(e, &reached, tls))?;
        session.version = format!("ClickHouse {}", version.trim());
        Ok(session)
    }

    pub async fn close(&self) {}

    /// The server's databases, by name.
    pub async fn databases(&self) -> Result<Vec<String>> {
        let rows = self.query_json("SELECT name FROM system.databases ORDER BY name").await?;
        Ok(rows.into_iter().filter_map(|r| r.into_iter().next()?.as_str().map(str::to_owned)).collect())
    }

    /// Runs a statement; its result in the server's TabSeparated text.
    async fn query_text(&self, sql: &str) -> Result<String> {
        self.post(&format!("{sql}\nFORMAT TabSeparatedRaw")).await
    }

    /// Runs a SELECT; its rows as JSON values.
    async fn query_json(&self, sql: &str) -> Result<Vec<Vec<serde_json::Value>>> {
        let body = self.post(&format!("{sql}\nFORMAT JSONCompact")).await?;
        let mut v: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| Error::msg(format!("Unexpected answer from ClickHouse: {e}")))?;
        let rows = serde_json::from_value(v["data"].take())
            .map_err(|e| Error::msg(format!("Unexpected answer from ClickHouse: {e}")))?;
        Ok(rows)
    }

    async fn post(&self, sql: &str) -> Result<String> {
        let mut url = reqwest::Url::parse(&self.url).map_err(|e| Error::msg(format!("{}: {e}", self.url)))?;
        if let Some(db) = &self.database {
            url.query_pairs_mut().append_pair("database", db);
        }
        let res = self
            .client
            .post(url)
            .basic_auth(&self.user, Some(&self.password))
            .timeout(BROWSE_TIMEOUT)
            .body(sql.to_owned())
            .send()
            .await
            .map_err(|e| Error::msg(describe(e)))?;
        let status = res.status();
        let text = res.text().await.map_err(|e| Error::msg(describe(e)))?;
        if status == StatusCode::OK { Ok(text) } else { Err(Error::msg(server_error(status, &text))) }
    }
}

/// A rustls client for plain HTTP: reqwest wants one (no crypto provider is picked by default),
/// it's never used over http://.
fn plain_tls_config() -> Result<rustls::ClientConfig> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Ok(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::msg(e.to_string()))?
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth())
}

/// A request error with its causes ("error sending request" alone says little), without the URL:
/// through a tunnel it's the local port, and the error is said in terms of the settings anyway.
fn describe(e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut parts = vec![e.to_string()];
    let mut source = e.source();
    while let Some(s) = source {
        let text = s.to_string();
        if !parts.iter().any(|p| p.contains(&text)) {
            parts.push(text);
        }
        source = s.source();
    }
    parts.join(": ")
}

/// The server's error text: `Code: 516. DB::Exception: …: Authentication failed… (AUTHENTICATION_FAILED)
/// (version 24.8.4.13 (official build))`, without its version, or the HTTP status when it's empty.
/// Some errors add paragraphs of advice (where to reset a password): the first one is kept, with
/// the error's name.
fn server_error(status: StatusCode, body: &str) -> String {
    let text = body.trim();
    let text = match text.rfind(" (version ") {
        Some(i) if text.ends_with(')') => text[..i].trim_end(),
        _ => text,
    };
    if text.is_empty() {
        return format!("ClickHouse answered HTTP {status}");
    }
    let Some((first, _)) = text.split_once("\n\n") else { return text.to_owned() };
    let name = text
        .rsplit_once('(')
        .map(|(_, n)| n.trim_end_matches(')'))
        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'));
    match name {
        Some(n) => format!("{} ({n})", first.trim_end()),
        None => first.trim_end().to_owned(),
    }
}

/// The errors of the first request, said in terms of the settings.
fn unreachable(e: Error, at: &str, tls: bool) -> Error {
    let detail = e.to_string();
    let lower = detail.to_lowercase();
    if lower.starts_with("code: ") {
        return e;
    }
    if tls && (lower.contains("invalidcontenttype") || lower.contains("corrupt message")) {
        return Error::msg(format!(
            "{at} doesn't answer in TLS: turn TLS off, or use ClickHouse's HTTPS port (8443 by default)"
        ));
    }
    if !tls && (lower.contains("connection closed") || lower.contains("incomplete message")) {
        return Error::msg(format!(
            "{at} closed the connection: if it's ClickHouse's HTTPS port (8443 by default), turn TLS on"
        ));
    }
    if lower.contains("certificate") || lower.contains("handshake") || lower.contains("fatal alert") {
        return tls_failure(&detail);
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return Error::msg(format!("Timed out connecting to the ClickHouse server at {at}"));
    }
    Error::msg(format!("Can't reach the ClickHouse server at {at}: {detail}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DbKind;

    /// A ClickHouse connection to `addr` (`host:port`), for these tests and the live ones.
    pub(super) fn cfg(addr: &str) -> ConnectionConfig {
        let (host, port) = addr.rsplit_once(':').unwrap_or((addr, "0"));
        ConnectionConfig {
            id: String::new(),
            name: "clickhouse".into(),
            kind: DbKind::Clickhouse,
            host: host.into(),
            port: port.parse().unwrap(),
            user: std::env::var("RUSTGRIP_TEST_CLICKHOUSE_USER").unwrap_or_default(),
            database: None,
            file_path: None,
            ssh: None,
            color: None,
            docker_container: None,
            ssl_mode: SslMode::Disable,
            ssl_ca: None,
            ssl_cert: None,
            ssl_key: None,
            folder: None,
            uri: None,
            auth_source: None,
            sqlite_ssh: None,
        }
    }

    #[test]
    fn server_errors_lose_their_version() {
        let body = "Code: 516. DB::Exception: default: Authentication failed: password is incorrect, or there is \
                    no user with such name. (AUTHENTICATION_FAILED) (version 24.8.4.13 (official build))\n";
        assert_eq!(
            server_error(StatusCode::FORBIDDEN, body),
            "Code: 516. DB::Exception: default: Authentication failed: password is incorrect, or there is no user \
             with such name. (AUTHENTICATION_FAILED)"
        );
        assert_eq!(server_error(StatusCode::BAD_GATEWAY, " "), "ClickHouse answered HTTP 502 Bad Gateway");
        assert_eq!(server_error(StatusCode::BAD_REQUEST, "plain (text)"), "plain (text)");
        let body = "Code: 194. DB::Exception: default: Authentication failed: password is incorrect.\n\n\
                    If you use ClickHouse Cloud, the password can be reset at https://clickhouse.cloud/\n\n\
                    . (REQUIRED_PASSWORD) (version 25.8.33.6 (official build))\n";
        assert_eq!(
            server_error(StatusCode::UNAUTHORIZED, body),
            "Code: 194. DB::Exception: default: Authentication failed: password is incorrect. (REQUIRED_PASSWORD)"
        );
    }

    #[test]
    fn only_host_names_are_kept_through_a_tunnel() {
        assert!(is_name("db.example.com"));
        assert!(is_name("localhost"));
        assert!(!is_name("10.0.0.5"));
        assert!(!is_name("::1"));
        assert!(!is_name("[::1]"));
        assert_eq!(bare("[::1]"), "::1");
        assert_eq!(bare("db.example.com"), "db.example.com");
        // Resolved under the name the URL parser writes, the one reqwest looks up.
        assert_eq!(
            tunnel_url(true, "DB.Example.com", 5000).unwrap(),
            ("https://db.example.com:5000/".to_owned(), Some("db.example.com".to_owned()))
        );
        assert_eq!(
            tunnel_url(false, "bücher.example", 5000).unwrap(),
            ("http://xn--bcher-kva.example:5000/".to_owned(), Some("xn--bcher-kva.example".to_owned()))
        );
        assert_eq!(tunnel_url(false, "[::1]", 5000).unwrap(), ("http://127.0.0.1:5000/".to_owned(), None));
    }

    /// An IPv6 host in brackets connects, with and without TLS (no SNI is sent for an IP).
    #[tokio::test]
    async fn bracketed_ipv6_hosts_are_accepted() {
        for mode in [SslMode::Disable, SslMode::Require] {
            let mut c = cfg("");
            c.host = "[::1]".into();
            c.port = 1;
            c.ssl_mode = mode;
            let e = ClickHouseSession::open(&c, None, None).await.err().expect("nothing listens on port 1").to_string();
            assert!(!e.contains("isn't a valid host name"), "{mode:?}: {e}");
        }
    }

    #[test]
    fn urls_and_default_ports() {
        assert_eq!(url(false, "db.example.com", 8123), "http://db.example.com:8123/");
        assert_eq!(url(true, "::1", 8443), "https://[::1]:8443/");
        assert_eq!(url(true, "[::1]", 8443), "https://[::1]:8443/");
        let mut cfg = cfg("");
        cfg.host = String::new();
        assert_eq!(target(&cfg), ("127.0.0.1".to_owned(), 8123));
        cfg.ssl_mode = SslMode::Prefer;
        assert_eq!(target(&cfg).1, 8123, "\"if available\" connects without TLS");
        cfg.ssl_mode = SslMode::VerifyFull;
        assert_eq!(target(&cfg).1, 8443);
        cfg.port = 9443;
        assert_eq!(target(&cfg).1, 9443);
    }

    #[test]
    fn first_request_errors_name_the_setting_to_change() {
        let e = |s: &str| Error::msg(s.to_owned());
        let at = "db:8123";
        assert!(
            unreachable(e("Code: 81. DB::Exception: Database nope does not exist"), at, false)
                .to_string()
                .starts_with("Code: 81.")
        );
        assert!(
            unreachable(e("error sending request: received corrupt message of type InvalidContentType"), at, true)
                .to_string()
                .contains("turn TLS off")
        );
        assert!(
            unreachable(e("error sending request: connection closed before message completed"), at, false)
                .to_string()
                .contains("turn TLS on")
        );
        // An alert the server sends during the handshake, as rustls writes it; not the word alone.
        assert_eq!(
            unreachable(e("error sending request: received fatal alert: UnknownCA"), at, true).to_string(),
            "The server rejected the client certificate (UnknownCA)"
        );
        assert!(
            unreachable(e("error sending request: alerting service down"), at, false)
                .to_string()
                .starts_with("Can't reach")
        );
        assert_eq!(
            unreachable(e("error sending request: tcp connect error: refused"), at, false).to_string(),
            "Can't reach the ClickHouse server at db:8123: error sending request: tcp connect error: refused"
        );
    }
}
