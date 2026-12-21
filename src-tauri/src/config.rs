//! Saved connections, persisted as JSON in the app config dir.
//! Secrets never touch that file: they live in the OS keychain.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

const KEYRING_SERVICE: &str = "rustgrip";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DbKind {
    Sqlite,
    Mysql,
    Mariadb,
    Postgres,
    /// Not SQL: its sessions, browsing and console are in redis_db.rs. `database` holds the
    /// database index, `user` the optional ACL user.
    Redis,
    /// Not SQL either: mongo_db.rs. `database` is the default database, `uri` an optional
    /// mongodb:// or mongodb+srv:// URI used instead of host and port.
    Mongo,
    /// SQL, over ClickHouse's HTTP interface: clickhouse_db.rs. `database` is the default database;
    /// the port is the HTTP one (8123), or the HTTPS one (8443) with TLS on.
    Clickhouse,
}

impl DbKind {
    pub fn default_port(self) -> u16 {
        match self {
            DbKind::Sqlite => 0,
            DbKind::Mysql | DbKind::Mariadb => 3306,
            DbKind::Postgres => 5432,
            DbKind::Redis => 6379,
            DbKind::Mongo => 27017,
            DbKind::Clickhouse => 8123,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
/// `Agent`: the keys held by the user's SSH agent (OpenSSH agent or Pageant, `SSH_AUTH_SOCK`).
pub enum SshAuth {
    Password,
    Key { path: String },
    Agent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    /// Optional jump host (ProxyJump): the SSH server is reached through it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump: Option<JumpHost>,
}

/// A bastion the SSH server is reached through. Its secret lives in the keychain too.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JumpHost {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionConfig {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub kind: DbKind,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub database: Option<String>,
    /// SQLite only.
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub ssh: Option<SshConfig>,
    #[serde(default)]
    pub color: Option<String>,
    /// Set when the connection was created from a detected Docker container.
    #[serde(default)]
    pub docker_container: Option<String>,
    /// TLS to the server (MySQL / MariaDB / Postgres).
    #[serde(default)]
    pub ssl_mode: SslMode,
    /// CA certificate (PEM) to check the server against, instead of the system roots.
    #[serde(default)]
    pub ssl_ca: Option<String>,
    /// Client certificate (PEM) for mutual TLS. A path: the file is read when connecting.
    #[serde(default)]
    pub ssl_cert: Option<String>,
    /// Private key (PEM, unencrypted) of the client certificate.
    #[serde(default)]
    pub ssl_key: Option<String>,
    /// Folder (project) the connection is filed under in the tree; `None` = top level.
    #[serde(default)]
    pub folder: Option<String>,
    /// MongoDB: a mongodb:// or mongodb+srv:// URI, used instead of host and port. Never holds a
    /// password (`take_uri_credentials` moves it to the keychain).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    /// MongoDB: the database the user is defined in (authSource), "admin" by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_source: Option<String>,
    /// SQLite only: the file (`file_path`) is on the SSH server (`ssh`), used through its sqlite3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sqlite_ssh: Option<SqliteSsh>,
}

impl ConnectionConfig {
    /// A SQLite database on a server, reached over SSH.
    pub fn is_remote_sqlite(&self) -> bool {
        self.kind == DbKind::Sqlite && self.sqlite_ssh.is_some()
    }
}

/// How to use a SQLite file on an SSH server.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqliteSsh {
    /// The sqlite3 command-line tool on the server; `None`: `sqlite3`, found in the PATH.
    #[serde(default)]
    pub binary: Option<String>,
    /// Create the database file if it doesn't exist. Cleared once the file was created, so a
    /// file moved or deleted later is reported instead of silently replaced by an empty one.
    #[serde(default)]
    pub create: bool,
}

/// A MongoDB URI's user and password, out of it: the password goes with the secrets (to the
/// keychain), the user to the user field unless one is set. The stored URI has neither.
pub fn take_uri_credentials(cfg: &mut ConnectionConfig, secrets: &mut Secrets) {
    if cfg.kind != DbKind::Mongo {
        return;
    }
    let Some(uri) = cfg.uri.as_deref() else { return };
    let (clean, user, password) = crate::mongo_db::take_credentials(uri);
    cfg.uri = Some(clean).filter(|u| !u.is_empty());
    if let Some(u) = user
        && cfg.user.trim().is_empty()
    {
        cfg.user = u;
    }
    if let Some(p) = password {
        secrets.password = Some(p);
    }
}

/// A file a connection reads when connecting.
#[derive(Debug, PartialEq, Eq)]
pub struct ClientFile<'a> {
    pub path: &'a str,
    /// An SSH private key (of the server or of the jump host).
    pub ssh_key: bool,
}

/// The files `cfg` reads: TLS CA, client certificate and key, SSH keys. Trimmed, empty ones left out.
pub fn client_files(cfg: &ConnectionConfig) -> Vec<ClientFile<'_>> {
    let tls = [&cfg.ssl_ca, &cfg.ssl_cert, &cfg.ssl_key]
        .into_iter()
        .flatten()
        .map(|p| ClientFile { path: p.trim(), ssh_key: false });
    let ssh = cfg.ssh.iter().flat_map(|s| std::iter::once(&s.auth).chain(s.jump.as_ref().map(|j| &j.auth)));
    let keys = ssh.filter_map(|a| match a {
        SshAuth::Key { path } => Some(ClientFile { path: path.trim(), ssh_key: true }),
        _ => None,
    });
    tls.chain(keys).filter(|f| !f.path.is_empty()).collect()
}

/// How hard to insist on TLS. `Prefer` (the default, as in libpq and the MySQL client)
/// encrypts when the server offers it but accepts any certificate: it doesn't stop a
/// man in the middle. `VerifyCa` checks the certificate chain, `VerifyFull` the host name too.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SslMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

/// Secrets supplied alongside a config. `None` means "keep what is stored".
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Secrets {
    pub password: Option<String>,
    /// SSH password, or passphrase of the SSH key.
    pub ssh_secret: Option<String>,
    /// Same, for the jump host.
    #[serde(default)]
    pub jump_secret: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct StoreFile {
    connections: Vec<ConnectionConfig>,
    /// "host:port" -> SHA256 fingerprint, trust-on-first-use.
    #[serde(default)]
    known_hosts: HashMap<String, String>,
    /// Connection folders, in display order. Kept here so empty folders survive.
    #[serde(default)]
    folders: Vec<String>,
}

pub struct Store {
    path: PathBuf,
    data: StoreFile,
}

impl Store {
    pub fn load(dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("connections.json");
        let data = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => StoreFile::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self { path, data })
    }

    fn flush(&self) -> Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.data)?)?;
        std::fs::rename(tmp, &self.path)?;
        Ok(())
    }

    pub fn list(&self) -> Vec<ConnectionConfig> {
        self.data.connections.clone()
    }

    pub fn get(&self, id: &str) -> Option<ConnectionConfig> {
        self.data.connections.iter().find(|c| c.id == id).cloned()
    }

    /// Whether a saved connection already uses `path` as one of its files (see `client_files`):
    /// the user chose it back then, so editing or duplicating the connection may keep it.
    pub fn has_client_file(&self, path: &str) -> bool {
        self.data.connections.iter().any(|c| client_files(c).iter().any(|f| f.path == path))
    }

    pub fn upsert(&mut self, mut cfg: ConnectionConfig, secrets: &Secrets) -> Result<ConnectionConfig> {
        if cfg.id.is_empty() {
            cfg.id = uuid::Uuid::new_v4().to_string();
        }
        cfg.folder = clean_folder(cfg.folder.as_deref());
        if let Some(f) = &cfg.folder
            && !self.data.folders.contains(f)
        {
            self.data.folders.push(f.clone());
        }
        save_secrets(&cfg.id, secrets)?;
        match self.data.connections.iter_mut().find(|c| c.id == cfg.id) {
            Some(existing) => *existing = cfg.clone(),
            None => self.data.connections.push(cfg.clone()),
        }
        self.flush()?;
        Ok(cfg)
    }

    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.data.connections.retain(|c| c.id != id);
        for slot in SECRET_SLOTS {
            if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, &format!("{id}:{slot}")) {
                let _ = entry.delete_credential();
            }
        }
        self.flush()
    }

    pub fn folders(&self) -> Vec<String> {
        self.data.folders.clone()
    }

    pub fn add_folder(&mut self, name: &str) -> Result<String> {
        let name = clean_folder(Some(name)).ok_or_else(|| Error::msg("Folder name can't be empty"))?;
        if !self.data.folders.contains(&name) {
            self.data.folders.push(name.clone());
            self.flush()?;
        }
        Ok(name)
    }

    /// Renames a folder and moves its connections along. Renaming onto an existing
    /// folder merges the two.
    pub fn rename_folder(&mut self, from: &str, to: &str) -> Result<String> {
        let to = clean_folder(Some(to)).ok_or_else(|| Error::msg("Folder name can't be empty"))?;
        if to == from {
            return Ok(to);
        }
        let exists = self.data.folders.contains(&to);
        for f in &mut self.data.folders {
            if f == from {
                *f = to.clone();
            }
        }
        if exists {
            let mut seen = std::collections::HashSet::new();
            self.data.folders.retain(|f| seen.insert(f.clone()));
        }
        for c in &mut self.data.connections {
            if c.folder.as_deref() == Some(from) {
                c.folder = Some(to.clone());
            }
        }
        self.flush()?;
        Ok(to)
    }

    /// Deletes a folder; its connections go back to the top level (they aren't deleted).
    pub fn delete_folder(&mut self, name: &str) -> Result<()> {
        self.data.folders.retain(|f| f != name);
        for c in &mut self.data.connections {
            if c.folder.as_deref() == Some(name) {
                c.folder = None;
            }
        }
        self.flush()
    }

    pub fn move_connection(&mut self, id: &str, folder: Option<&str>) -> Result<ConnectionConfig> {
        let folder = clean_folder(folder);
        if let Some(f) = &folder
            && !self.data.folders.contains(f)
        {
            self.data.folders.push(f.clone());
        }
        let c =
            self.data.connections.iter_mut().find(|c| c.id == id).ok_or_else(|| Error::msg("Unknown connection"))?;
        c.folder = folder;
        let out = c.clone();
        self.flush()?;
        Ok(out)
    }

    pub fn known_host(&self, host_port: &str) -> Option<String> {
        self.data.known_hosts.get(host_port).cloned()
    }

    /// The SQLite file of `id` was created on its server: don't create it again (see `SqliteSsh::create`).
    pub fn sqlite_created(&mut self, id: &str) -> Result<()> {
        if let Some(s) = self.data.connections.iter_mut().find(|c| c.id == id).and_then(|c| c.sqlite_ssh.as_mut()) {
            s.create = false;
        }
        self.flush()
    }

    pub fn trust_host(&mut self, host_port: String, fingerprint: String) -> Result<()> {
        self.data.known_hosts.insert(host_port, fingerprint);
        self.flush()
    }
}

fn clean_folder(name: Option<&str>) -> Option<String> {
    name.map(|n| n.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|n| !n.is_empty())
}

/// Keychain entries of a connection, named "<id>:<slot>".
const SECRET_SLOTS: [&str; 3] = ["db", "ssh", "jump"];

fn save_secrets(id: &str, secrets: &Secrets) -> Result<()> {
    for (slot, value) in [("db", &secrets.password), ("ssh", &secrets.ssh_secret), ("jump", &secrets.jump_secret)] {
        let Some(value) = value else { continue };
        let entry = keyring::Entry::new(KEYRING_SERVICE, &format!("{id}:{slot}"))?;
        if value.is_empty() {
            let _ = entry.delete_credential();
        } else {
            entry.set_password(value)?;
        }
    }
    Ok(())
}

/// Fills missing secrets from the keychain.
pub fn resolve_secrets(id: &str, given: Secrets) -> Secrets {
    let read =
        |slot: &str| keyring::Entry::new(KEYRING_SERVICE, &format!("{id}:{slot}")).and_then(|e| e.get_password()).ok();
    Secrets {
        password: given.password.or_else(|| read("db")),
        ssh_secret: given.ssh_secret.or_else(|| read("ssh")),
        jump_secret: given.jump_secret.or_else(|| read("jump")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(name: &str) -> ConnectionConfig {
        ConnectionConfig {
            id: String::new(),
            name: name.into(),
            kind: DbKind::Postgres,
            host: "localhost".into(),
            port: 5432,
            user: "me".into(),
            database: Some("app".into()),
            file_path: None,
            ssh: None,
            color: None,
            docker_container: None,
            ssl_mode: Default::default(),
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
    fn store_persists_connections_and_known_hosts() {
        let dir = std::env::temp_dir().join(format!("rustgrip-store-{}", uuid::Uuid::new_v4()));
        let mut store = Store::load(dir.clone()).unwrap();
        assert!(store.list().is_empty(), "a missing file is an empty store");

        // No secrets given: the keychain isn't touched.
        let saved = store.upsert(cfg("dev"), &Secrets::default()).unwrap();
        assert!(!saved.id.is_empty(), "new connections get an id");
        let mut renamed = saved.clone();
        renamed.name = "dev db".into();
        store.upsert(renamed, &Secrets::default()).unwrap();
        store.upsert(cfg("prod"), &Secrets::default()).unwrap();
        store.trust_host("bastion:22".into(), "SHA256:abc".into()).unwrap();

        let store = Store::load(dir.clone()).unwrap();
        let names: Vec<_> = store.list().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["dev db", "prod"], "updated in place, order kept");
        assert_eq!(store.get(&saved.id).unwrap().database.as_deref(), Some("app"));
        assert_eq!(store.known_host("bastion:22").as_deref(), Some("SHA256:abc"));
        assert_eq!(store.known_host("other:22"), None);
        assert!(!dir.join("connections.json.tmp").exists(), "written atomically");

        let raw = std::fs::read_to_string(dir.join("connections.json")).unwrap();
        assert!(!raw.to_lowercase().contains("password"), "no secrets in the file");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn connection_folders() {
        let dir = std::env::temp_dir().join(format!("rustgrip-folders-{}", uuid::Uuid::new_v4()));
        let mut store = Store::load(dir.clone()).unwrap();
        let none = Secrets::default();

        // Saving a connection into a folder creates the folder; names are tidied.
        let mut api = cfg("api (app user)");
        api.folder = Some("  Shop   project ".into());
        let api = store.upsert(api, &none).unwrap();
        assert_eq!(api.folder.as_deref(), Some("Shop project"));
        let admin = store.upsert(cfg("admin (root)"), &none).unwrap();
        store.move_connection(&admin.id, Some("Shop project")).unwrap();
        assert_eq!(store.add_folder("Empty one").unwrap(), "Empty one");
        assert!(store.add_folder("   ").is_err());
        assert_eq!(store.folders(), ["Shop project", "Empty one"]);

        // Rename moves the connections along; renaming onto another folder merges them.
        store.rename_folder("Shop project", "Shop").unwrap();
        assert!(store.list().iter().all(|c| c.folder.as_deref() == Some("Shop")));
        store.rename_folder("Empty one", "Shop").unwrap();
        assert_eq!(store.folders(), ["Shop"]);

        // Deleting a folder keeps its connections, at the top level. Empty folders persist.
        store.add_folder("Later").unwrap();
        store.delete_folder("Shop").unwrap();
        let store = Store::load(dir.clone()).unwrap();
        assert_eq!(store.folders(), ["Later"]);
        assert_eq!(store.list().len(), 2);
        assert!(store.list().iter().all(|c| c.folder.is_none()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn config_json_defaults() {
        let c: ConnectionConfig =
            serde_json::from_str(r#"{"name":"local","kind":"sqlite","filePath":"/tmp/a.db"}"#).unwrap();
        assert_eq!(c.id, "");
        assert_eq!(c.port, 0);
        assert!(c.ssh.is_none());
        let ssh: SshConfig =
            serde_json::from_str(r#"{"host":"h","port":22,"user":"u","auth":{"type":"key","path":"~/.ssh/id"}}"#)
                .unwrap();
        assert!(matches!(ssh.auth, SshAuth::Key { ref path } if path == "~/.ssh/id"));
        assert_eq!(DbKind::Mariadb.default_port(), 3306);
        assert_eq!(DbKind::Postgres.default_port(), 5432);
        assert_eq!(DbKind::Redis.default_port(), 6379);
        let redis: ConnectionConfig =
            serde_json::from_str(r#"{"name":"cache","kind":"redis","host":"h","database":"3"}"#).unwrap();
        assert_eq!((redis.kind, redis.database.as_deref()), (DbKind::Redis, Some("3")));
        assert_eq!(DbKind::Mongo.default_port(), 27017);
        let mut mongo: ConnectionConfig = serde_json::from_str(
            r#"{"name":"docs","kind":"mongo","uri":"mongodb://ada:s%3Acret@h1,h2/shop","authSource":"admin"}"#,
        )
        .unwrap();
        let mut secrets = Secrets::default();
        take_uri_credentials(&mut mongo, &mut secrets);
        assert_eq!(mongo.uri.as_deref(), Some("mongodb://h1,h2/shop"));
        assert_eq!((mongo.user.as_str(), secrets.password.as_deref()), ("ada", Some("s:cret")));
        assert_eq!(mongo.auth_source.as_deref(), Some("admin"));
        assert!(!serde_json::to_string(&mongo).unwrap().contains("cret"));
    }

    #[test]
    fn files_from_before_agent_and_jump_hosts_still_load() {
        let raw = r#"{"connections":[{"id":"a","name":"prod","kind":"postgres","host":"db","port":5432,"user":"app",
            "ssh":{"host":"bastion","port":22,"user":"me","auth":{"type":"password"}}}],
            "known_hosts":{"bastion:22":"SHA256:abc"}}"#;
        let file: StoreFile = serde_json::from_str(raw).unwrap();
        let ssh = file.connections[0].ssh.as_ref().unwrap();
        assert!(matches!(ssh.auth, SshAuth::Password));
        assert!(ssh.jump.is_none());
        assert_eq!(file.known_hosts["bastion:22"], "SHA256:abc");
        assert!(!serde_json::to_string(ssh).unwrap().contains("jump"), "no jump host, no field written");
        let secrets: Secrets = serde_json::from_str(r#"{"password":"x","sshSecret":"y"}"#).unwrap();
        assert!(secrets.jump_secret.is_none(), "the frontend may leave jumpSecret out");
    }

    #[test]
    fn agent_auth_and_jump_host_round_trip() {
        let ssh = SshConfig {
            host: "10.0.0.5".into(),
            port: 2222,
            user: "deploy".into(),
            auth: SshAuth::Agent,
            jump: Some(JumpHost {
                host: "bastion.example.com".into(),
                port: 22,
                user: "me".into(),
                auth: SshAuth::Key { path: "~/.ssh/id_ed25519".into() },
            }),
        };
        let json = serde_json::to_value(&ssh).unwrap();
        assert_eq!(json["auth"], serde_json::json!({"type": "agent"}));
        assert_eq!(
            json["jump"],
            serde_json::json!({"host": "bastion.example.com", "port": 22, "user": "me",
                "auth": {"type": "key", "path": "~/.ssh/id_ed25519"}})
        );
        let back: SshConfig = serde_json::from_value(json).unwrap();
        assert!(matches!(back.auth, SshAuth::Agent));
        let jump = back.jump.unwrap();
        assert_eq!((jump.host.as_str(), jump.port, jump.user.as_str()), ("bastion.example.com", 22, "me"));
        assert!(matches!(jump.auth, SshAuth::Key { ref path } if path == "~/.ssh/id_ed25519"));

        let secrets: Secrets = serde_json::from_str(r#"{"jumpSecret":"pw"}"#).unwrap();
        assert_eq!(secrets.jump_secret.as_deref(), Some("pw"));
        assert!(secrets.ssh_secret.is_none(), "absent = keep the stored one");
        assert_eq!(SECRET_SLOTS, ["db", "ssh", "jump"], "deleting a connection deletes the jump host's secret too");
    }

    #[test]
    fn jump_hosts_are_saved_without_secrets() {
        let dir = std::env::temp_dir().join(format!("rustgrip-jump-{}", uuid::Uuid::new_v4()));
        let mut store = Store::load(dir.clone()).unwrap();
        let mut c = cfg("behind bastion");
        c.ssh = Some(SshConfig {
            host: "db-gw".into(),
            port: 22,
            user: "u".into(),
            auth: SshAuth::Agent,
            jump: Some(JumpHost { host: "bastion".into(), port: 22, user: "j".into(), auth: SshAuth::Password }),
        });
        let saved = store.upsert(c, &Secrets::default()).unwrap();
        let store = Store::load(dir.clone()).unwrap();
        let ssh = store.get(&saved.id).unwrap().ssh.unwrap();
        assert!(matches!(ssh.auth, SshAuth::Agent));
        assert_eq!(ssh.jump.unwrap().host, "bastion");
        let raw = std::fs::read_to_string(dir.join("connections.json")).unwrap();
        assert!(!raw.to_lowercase().contains("secret"), "no secrets in the file");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn client_certificate_paths() {
        // Files saved before client certificates load without them.
        let raw = r#"{"connections":[{"id":"a","name":"prod","kind":"mysql","host":"db","port":3306,"user":"app",
            "sslMode":"verify-ca","sslCa":"/etc/ca.pem"}]}"#;
        let file: StoreFile = serde_json::from_str(raw).unwrap();
        let old = &file.connections[0];
        assert_eq!(old.ssl_ca.as_deref(), Some("/etc/ca.pem"));
        assert_eq!((old.ssl_cert.as_deref(), old.ssl_key.as_deref()), (None, None));

        // New fields round-trip under their camelCase names, as paths.
        let mut c = cfg("mtls");
        c.ssl_cert = Some("C:/certs/client.crt".into());
        c.ssl_key = Some("C:/certs/client.key".into());
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(
            (json["sslCert"].as_str(), json["sslKey"].as_str()),
            (Some("C:/certs/client.crt"), Some("C:/certs/client.key"))
        );
        let back: ConnectionConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.ssl_cert, c.ssl_cert);
        assert_eq!(back.ssl_key, c.ssl_key);

        let dir = std::env::temp_dir().join(format!("rustgrip-mtls-{}", uuid::Uuid::new_v4()));
        let mut store = Store::load(dir.clone()).unwrap();
        assert!(!store.has_client_file("C:/certs/client.key"));
        store.upsert(c, &Secrets::default()).unwrap();
        let store = Store::load(dir.clone()).unwrap();
        assert!(store.has_client_file("C:/certs/client.crt"));
        assert!(store.has_client_file("C:/certs/client.key"));
        assert!(!store.has_client_file("C:/certs/other.key"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn every_file_a_connection_reads_is_listed() {
        let mut c = cfg("all");
        c.ssl_ca = Some(" /etc/ca.pem ".into());
        c.ssl_cert = Some("".into());
        c.ssl_key = Some("/k/client.key".into());
        let key = |path: &str| SshAuth::Key { path: path.into() };
        c.ssh = Some(SshConfig {
            host: "bastion".into(),
            port: 22,
            user: "me".into(),
            auth: key("~/.ssh/id_ed25519"),
            jump: Some(JumpHost { host: "jump".into(), port: 22, user: "me".into(), auth: key("/keys/jump") }),
        });
        let tls = |path| ClientFile { path, ssh_key: false };
        let ssh = |path| ClientFile { path, ssh_key: true };
        assert_eq!(
            client_files(&c),
            [tls("/etc/ca.pem"), tls("/k/client.key"), ssh("~/.ssh/id_ed25519"), ssh("/keys/jump")]
        );
        c.ssh.as_mut().unwrap().auth = SshAuth::Agent;
        c.ssh.as_mut().unwrap().jump = None;
        assert_eq!(client_files(&c), [tls("/etc/ca.pem"), tls("/k/client.key")]);
    }
}
