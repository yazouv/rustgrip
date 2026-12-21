//! Detects database containers running in the local Docker daemon and turns
//! them into ready-to-save connection drafts (port, user, password, db).

use std::collections::HashMap;

use bollard::Docker;
use bollard::query_parameters::ListContainersOptions;
use serde::Serialize;

use crate::config::DbKind;
use crate::error::Result;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerCandidate {
    pub container_id: String,
    pub name: String,
    pub image: String,
    pub kind: DbKind,
    /// Port published on the host, if any.
    pub host_port: Option<u16>,
    pub user: String,
    pub password: Option<String>,
    pub database: Option<String>,
    pub status: String,
}

fn guess_kind(image: &str) -> Option<DbKind> {
    let image = image.rsplit('/').next().unwrap_or(image).to_lowercase();
    if image.starts_with("mongo") || image.starts_with("percona-server-mongodb") {
        // mongo, mongodb/mongodb-community-server, bitnami/mongodb, percona/percona-server-mongodb.
        Some(DbKind::Mongo)
    } else if image.starts_with("mariadb") {
        Some(DbKind::Mariadb)
    } else if image.starts_with("mysql") || image.starts_with("percona") {
        Some(DbKind::Mysql)
    } else if image.starts_with("postgres") || image.starts_with("postgis") || image.starts_with("timescale") {
        Some(DbKind::Postgres)
    } else if image.starts_with("clickhouse") {
        // clickhouse/clickhouse-server, clickhouse (the Docker official image), bitnami/clickhouse.
        Some(DbKind::Clickhouse)
    } else if image.starts_with("redis") || image.starts_with("valkey") {
        // redis, redis/redis-stack(-server), bitnami/redis, valkey/valkey: they speak the same protocol.
        Some(DbKind::Redis)
    } else {
        None
    }
}

pub async fn discover() -> Result<Vec<DockerCandidate>> {
    let docker = Docker::connect_with_local_defaults()?;
    let containers = docker.list_containers(Some(ListContainersOptions { all: false, ..Default::default() })).await?;

    let mut out = Vec::new();
    for c in containers {
        let image = c.image.clone().unwrap_or_default();
        let Some(kind) = guess_kind(&image) else { continue };
        let id = c.id.clone().unwrap_or_default();
        let internal = kind.default_port();
        let host_port = c
            .ports
            .iter()
            .flatten()
            .find(|p| p.private_port == internal && p.public_port.is_some())
            .and_then(|p| p.public_port);

        let env: HashMap<String, String> = docker
            .inspect_container(&id, None)
            .await
            .ok()
            .and_then(|i| i.config)
            .and_then(|cfg| cfg.env)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())))
            .collect();
        let var = |keys: &[&str]| keys.iter().find_map(|k| env.get(*k).cloned());

        let (user, password, database) = match kind {
            DbKind::Postgres => (
                var(&["POSTGRES_USER"]).unwrap_or_else(|| "postgres".into()),
                var(&["POSTGRES_PASSWORD"]),
                var(&["POSTGRES_DB"]).or_else(|| var(&["POSTGRES_USER"])),
            ),
            // The official image has no password variable (a password comes from its command
            // line); Bitnami's images take REDIS_PASSWORD / VALKEY_PASSWORD.
            DbKind::Redis => (String::new(), var(&["REDIS_PASSWORD", "VALKEY_PASSWORD"]), None),
            // The official images' root user (MONGO_INITDB_*), Bitnami's MONGODB_ROOT_* (or its
            // MONGODB_USERNAME / MONGODB_PASSWORD / MONGODB_DATABASE user).
            DbKind::Mongo => match var(&["MONGO_INITDB_ROOT_USERNAME", "MONGODB_INITDB_ROOT_USERNAME"]) {
                Some(user) => (
                    user,
                    var(&["MONGO_INITDB_ROOT_PASSWORD", "MONGODB_INITDB_ROOT_PASSWORD"]),
                    var(&["MONGO_INITDB_DATABASE"]),
                ),
                None => match var(&["MONGODB_ROOT_PASSWORD"]) {
                    Some(pw) => (var(&["MONGODB_ROOT_USER"]).unwrap_or_else(|| "root".into()), Some(pw), None),
                    None => (
                        var(&["MONGODB_USERNAME"]).unwrap_or_default(),
                        var(&["MONGODB_PASSWORD"]),
                        var(&["MONGODB_DATABASE"]),
                    ),
                },
            },
            // The official image's CLICKHOUSE_*; Bitnami's CLICKHOUSE_ADMIN_*.
            DbKind::Clickhouse => (
                var(&["CLICKHOUSE_USER", "CLICKHOUSE_ADMIN_USER"]).unwrap_or_else(|| "default".into()),
                var(&["CLICKHOUSE_PASSWORD", "CLICKHOUSE_ADMIN_PASSWORD"]),
                var(&["CLICKHOUSE_DB"]),
            ),
            _ => match var(&["MYSQL_USER", "MARIADB_USER"]) {
                Some(user) => {
                    (user, var(&["MYSQL_PASSWORD", "MARIADB_PASSWORD"]), var(&["MYSQL_DATABASE", "MARIADB_DATABASE"]))
                }
                None => (
                    "root".into(),
                    var(&["MYSQL_ROOT_PASSWORD", "MARIADB_ROOT_PASSWORD"]),
                    var(&["MYSQL_DATABASE", "MARIADB_DATABASE"]),
                ),
            },
        };

        out.push(DockerCandidate {
            container_id: id,
            name: c.names.unwrap_or_default().first().map(|n| n.trim_start_matches('/').to_owned()).unwrap_or_default(),
            image,
            kind,
            host_port,
            user,
            password,
            database,
            status: c.status.unwrap_or_default(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_give_the_database_kind() {
        assert_eq!(guess_kind("redis:7.4"), Some(DbKind::Redis));
        assert_eq!(guess_kind("redis/redis-stack-server:latest"), Some(DbKind::Redis));
        assert_eq!(guess_kind("bitnami/redis"), Some(DbKind::Redis));
        assert_eq!(guess_kind("valkey/valkey:8"), Some(DbKind::Redis));
        assert_eq!(guess_kind("postgres:16"), Some(DbKind::Postgres));
        assert_eq!(guess_kind("mariadb:11"), Some(DbKind::Mariadb));
        assert_eq!(guess_kind("mongo:8"), Some(DbKind::Mongo));
        assert_eq!(guess_kind("mongodb/mongodb-community-server:7.0-ubi8"), Some(DbKind::Mongo));
        assert_eq!(guess_kind("bitnami/mongodb"), Some(DbKind::Mongo));
        assert_eq!(guess_kind("percona/percona-server-mongodb:7.0"), Some(DbKind::Mongo));
        assert_eq!(guess_kind("clickhouse/clickhouse-server:25.8"), Some(DbKind::Clickhouse));
        assert_eq!(guess_kind("clickhouse:latest"), Some(DbKind::Clickhouse));
        assert_eq!(guess_kind("bitnami/clickhouse"), Some(DbKind::Clickhouse));
        assert_eq!(guess_kind("nginx"), None);
    }
}
