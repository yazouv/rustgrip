//! Tests against real ClickHouse servers, skipped unless their variables are set:
//! - `RUSTGRIP_TEST_CLICKHOUSE=127.0.0.1:8123`: the HTTP port, with `RUSTGRIP_TEST_CLICKHOUSE_USER`
//!   (`default` when unset) and `RUSTGRIP_TEST_CLICKHOUSE_PASSWORD`;
//! - `RUSTGRIP_TEST_CLICKHOUSE_TLS=127.0.0.1:8443`: an HTTPS port, its CA in
//!   `RUSTGRIP_TEST_CLICKHOUSE_CA`, with a certificate for 127.0.0.1 and localhost; `client.crt` /
//!   `client.key` signed by that CA next to it are used for the client certificate test,
//!   `rogue.crt` / `rogue.key` (another CA) for the refusal. Same user variables.
//!
//! They only read: the server's version and its databases.

use super::tests::cfg;
use super::*;

fn password() -> Option<String> {
    std::env::var("RUSTGRIP_TEST_CLICKHOUSE_PASSWORD").ok()
}

async fn open(c: &ConnectionConfig) -> Result<ClickHouseSession> {
    ClickHouseSession::open(c, password().as_deref(), None).await
}

fn err(r: Result<ClickHouseSession>) -> String {
    r.err().expect("should fail").to_string()
}

#[tokio::test]
async fn connect_version_and_databases() {
    let Ok(addr) = std::env::var("RUSTGRIP_TEST_CLICKHOUSE") else { return };
    let mut c = cfg(&addr);
    let s = open(&c).await.unwrap();
    assert!(s.version.starts_with("ClickHouse 2"), "{}", s.version);
    let dbs = s.databases().await.unwrap();
    assert!(dbs.iter().any(|d| d == "system") && dbs.iter().any(|d| d == "default"), "{dbs:?}");
    assert!(dbs.windows(2).all(|w| w[0] <= w[1]), "sorted: {dbs:?}");
    s.close().await;

    // The default database is checked when connecting.
    c.database = Some("system".into());
    open(&c).await.unwrap();
    c.database = Some("rustgrip_no_such_db".into());
    let e = err(open(&c).await);
    assert!(e.starts_with("Code: 81.") && e.contains("rustgrip_no_such_db"), "{e}");
    assert!(!e.contains("(version "), "{e}");
    c.database = None;

    // Wrong credentials: the server's message.
    let e = err(ClickHouseSession::open(&c, Some("wrong password"), None).await);
    assert!(e.contains("Authentication failed") && !e.contains("\n"), "{e}");

    // TLS on, against the HTTP port.
    c.ssl_mode = SslMode::Require;
    let e = err(open(&c).await);
    assert!(e.contains("doesn't answer in TLS"), "{e}");
    c.ssl_mode = SslMode::Prefer;
    open(&c).await.expect("\"if available\" connects without TLS");

    // Nobody listening.
    let e = err(open(&cfg("127.0.0.1:1")).await);
    assert!(e.starts_with("Can't reach the ClickHouse server at 127.0.0.1:1"), "{e}");
}

#[tokio::test]
async fn tls_modes_and_client_certificates() {
    let (Ok(addr), Ok(ca)) =
        (std::env::var("RUSTGRIP_TEST_CLICKHOUSE_TLS"), std::env::var("RUSTGRIP_TEST_CLICKHOUSE_CA"))
    else {
        return;
    };
    let mut c = cfg(&addr);
    c.ssl_ca = Some(ca.clone());
    for mode in [SslMode::Require, SslMode::VerifyCa, SslMode::VerifyFull] {
        c.ssl_mode = mode;
        let s = open(&c).await.unwrap_or_else(|e| panic!("{mode:?}: {e}"));
        assert!(s.version.starts_with("ClickHouse "));
        assert!(!s.databases().await.unwrap().is_empty());
    }
    // The certificate names 127.0.0.1 and localhost.
    c.host = "localhost".into();
    open(&c).await.unwrap();

    // Without the CA, the public roots don't know the server's certificate.
    c.ssl_ca = None;
    let e = err(open(&c).await);
    assert!(e.to_lowercase().contains("certificate"), "{e}");
    c.ssl_ca = Some(ca.clone());

    // Plain HTTP to the HTTPS port.
    c.ssl_mode = SslMode::Disable;
    let e = err(open(&c).await);
    assert!(e.contains("turn TLS on"), "{e}");

    // A client certificate signed by the server's CA, then one it didn't sign.
    let dir = std::path::Path::new(&ca).parent().unwrap();
    let file = |name: &str| Some(dir.join(name).to_string_lossy().into_owned());
    c.ssl_mode = SslMode::VerifyCa;
    if dir.join("client.crt").exists() {
        c.ssl_cert = file("client.crt");
        c.ssl_key = file("client.key");
        open(&c).await.unwrap();
        c.ssl_key = None;
        assert_eq!(err(open(&c).await), "A client certificate needs its private key: choose the client key too");
    }
    if dir.join("rogue.crt").exists() {
        c.ssl_cert = file("rogue.crt");
        c.ssl_key = file("rogue.key");
        let e = err(open(&c).await);
        assert!(e.starts_with("The server rejected the client certificate"), "{e}");
    }
}

/// HTTPS through an SSH tunnel: the client goes to the tunnel's local port, the certificate is
/// still checked against the host of the settings. Skipped unless
/// `RUSTGRIP_TEST_CLICKHOUSE_TLS_SSH` names the HTTPS port as the SSH server reaches it
/// (`clickhouse:8443`), with the SSH server of the SQLite over SSH tests
/// (`RUSTGRIP_TEST_SQLITE_SSH`, `_USER`, `_PASSWORD`) and `RUSTGRIP_TEST_CLICKHOUSE_CA`.
#[tokio::test]
async fn tls_through_an_ssh_tunnel() {
    use crate::config::{Secrets, SshAuth, SshConfig};
    let (Ok(target), Ok(ssh), Ok(ca)) = (
        std::env::var("RUSTGRIP_TEST_CLICKHOUSE_TLS_SSH"),
        std::env::var("RUSTGRIP_TEST_SQLITE_SSH"),
        std::env::var("RUSTGRIP_TEST_CLICKHOUSE_CA"),
    ) else {
        return;
    };
    let (ssh_host, ssh_port) = ssh.rsplit_once(':').unwrap();
    let ssh = SshConfig {
        host: ssh_host.into(),
        port: ssh_port.parse().unwrap(),
        user: std::env::var("RUSTGRIP_TEST_SQLITE_SSH_USER").unwrap_or_else(|_| "rg".into()),
        auth: SshAuth::Password,
        jump: None,
    };
    let secrets = Secrets { ssh_secret: std::env::var("RUSTGRIP_TEST_SQLITE_SSH_PASSWORD").ok(), ..Default::default() };
    let (host, port) = target.rsplit_once(':').unwrap();
    let tunnel = || async {
        crate::tunnel::open(&ssh, &secrets, Default::default(), host, port.parse().unwrap()).await.unwrap().0
    };
    let with = |name: &str, mode: SslMode| {
        let mut c = cfg(&format!("{name}:{port}"));
        c.ssl_mode = mode;
        c.ssl_ca = Some(ca.clone());
        c
    };
    let pw = password();

    // The certificate names localhost: checked against it, not the tunnel's 127.0.0.1.
    let s = ClickHouseSession::open(&with("localhost", SslMode::VerifyFull), pw.as_deref(), Some(tunnel().await))
        .await
        .unwrap();
    assert!(!s.databases().await.unwrap().is_empty());
    let e = ClickHouseSession::open(
        &with("not-the-server.invalid", SslMode::VerifyFull),
        pw.as_deref(),
        Some(tunnel().await),
    )
    .await
    .err()
    .expect("a name the certificate doesn't have")
    .to_string();
    assert!(e.to_lowercase().contains("certificate"), "{e}");
    ClickHouseSession::open(&with("not-the-server.invalid", SslMode::VerifyCa), pw.as_deref(), Some(tunnel().await))
        .await
        .expect("verify CA doesn't check the name");
}
