# Developing RustGrip

The [README](../README.md#development) has the commands to build, run and test the app. This page covers the rest.

- [Tests against real servers](#tests-against-real-servers)
- [Project layout](#project-layout)
- [CI](#ci)
- [Releases](#releases)

## Tests against real servers

`cargo test` runs without any database server. Some tests also run against a real server when an environment
variable names one; without it, they are skipped.

**All of them at once, with Docker**: `docker/test-servers/compose.yaml` starts Postgres, MySQL, MariaDB, Redis,
MongoDB, ClickHouse and an SSH server with `sqlite3`, plus the TLS servers of the certificate tests, and
`docker/test-servers/test.env` names them (throwaway servers, test passwords, ports on 127.0.0.1 away from the usual
ones). On the first start, its `certs` service writes a throwaway CA and the server and client certificates into
`docker/test-servers/.certs/` (git-ignored; delete it for new ones):

```bash
docker compose -f docker/test-servers/compose.yaml up -d --wait
set -a && . docker/test-servers/test.env && set +a
cd src-tauri && cargo test
docker compose -f docker/test-servers/compose.yaml down
```

In PowerShell, load the variables with
`Get-Content docker/test-servers/test.env | Where-Object { $_ -match '^[A-Z]' } | ForEach-Object { $k, $v = $_ -split '=', 2; Set-Item "env:$k" $v }`.
Data is kept in anonymous volumes while a container is only recreated: `down` before `up` starts from empty servers.

The CI's **Live tests** job does the same on every pull request, on Ubuntu.

| Variable                                             | Server                                                     |
| ---------------------------------------------------- | ---------------------------------------------------------- |
| `RUSTGRIP_TEST_PG=127.0.0.1:5432`                    | Postgres, user `postgres`                                  |
| `RUSTGRIP_TEST_MYSQL=127.0.0.1:3306`                 | MySQL, user `root`                                         |
| `RUSTGRIP_TEST_MARIADB=127.0.0.1:3307`               | MariaDB, user `root`                                       |
| `RUSTGRIP_TEST_REDIS=127.0.0.1:6379`                 | Redis, without a password                                  |
| `RUSTGRIP_TEST_REDIS_TLS=127.0.0.1:6380`             | Redis, TLS only, with a password                           |
| `RUSTGRIP_TEST_MONGO=127.0.0.1:27017`                | MongoDB                                                    |
| `RUSTGRIP_TEST_MONGO_TLS=127.0.0.1:27018`            | MongoDB, TLS only                                          |
| `RUSTGRIP_TEST_CLICKHOUSE=127.0.0.1:8123`            | ClickHouse, its HTTP port                                  |
| `RUSTGRIP_TEST_CLICKHOUSE_TLS=127.0.0.1:8443`        | ClickHouse, its HTTPS port                                 |
| `RUSTGRIP_TEST_SQLITE_SSH=127.0.0.1:52222`           | an SSH server with `sh` and `sqlite3`                      |

Passwords go in `RUSTGRIP_TEST_PG_PASSWORD`, `RUSTGRIP_TEST_MYSQL_PASSWORD` and `RUSTGRIP_TEST_MARIADB_PASSWORD`.

**What they test**: the DDL view, dumps restored into an empty database (with views, triggers and generated
columns on MySQL and MariaDB), results past the row cap, editable results, a schema compare round trip,
execution plans, query parameters, data compare round trips (`src-tauri/src/datacmp_live_tests.rs`, on SQLite
over SSH too), and console transactions.

**What they touch** (created, then dropped):
- Postgres: the schemas `rustgrip_test`, `rustgrip_edit_test`, `rustgrip_cmp_a`, `rustgrip_cmp_b`, `rustgrip_params_test`, `rustgrip_tx_test`, and the databases
  `rustgrip_dump_src`, `rustgrip_dump_target`, `rustgrip_explain_live`; the schemas `rustgrip_dcmp_a` and `rustgrip_dcmp_b`.
- MySQL and MariaDB: the databases `rustgrip_test`, `rustgrip_edit_test`, `rustgrip_cmp_a`, `rustgrip_cmp_b`,
  `rustgrip_explain_live`, `rustgrip_params_test`, `rustgrip_params_types`, `rustgrip_dcmp_a`, `rustgrip_dcmp_b`, `rustgrip_tx_test`.

**Client certificates** (mutual TLS) need a server set up for them (the compose file's `postgres-mtls`, and its
`mysql` / `mariadb` with the user `rg_cert`):
- Postgres: `RUSTGRIP_TEST_PG_MTLS` and `RUSTGRIP_TEST_PG_MTLS_CERTS`; see `postgres_client_certificates` in
  `src-tauri/src/pg_live_tests.rs`.
- MySQL and MariaDB: `RUSTGRIP_TEST_MY_MTLS_CERTS`; see `mysql_client_certificates` in
  `src-tauri/src/my_live_tests.rs`.

**Redis** (`src-tauri/src/redis_live_tests.rs`): databases, `SCAN` pages, reading each type page by page, every
edit, binary values byte for byte, the console's session, refused and confirmed commands, Stop. The tests only touch
keys under `rustgrip_test:` in databases 0 and 15, and delete them.

The TLS test (modes, CA, wrong password, client certificates) also needs `RUSTGRIP_TEST_REDIS_TLS_PASSWORD` and
`RUSTGRIP_TEST_REDIS_CA`, the CA file. A `client.crt` / `client.key` signed by that CA, and optionally a
`rogue.crt` / `rogue.key` signed by another one, are taken from the same folder for the client certificate checks.

**MongoDB** (`src-tauri/src/mongo_live_tests.rs`): databases, collections, pages, every BSON type round trip, the
*changed meanwhile* guard, the console's statements, confirmations and refusals, Stop, connection strings and
credentials. Set `RUSTGRIP_TEST_MONGO_USER` / `RUSTGRIP_TEST_MONGO_PASSWORD` when the server requires authentication
(root user, auth database `admin`). The tests only touch the database `rustgrip_test`, and drop the collections they
create.

The TLS test (modes, CA, client certificates) needs a server started with `--tlsMode requireTLS` and
`--tlsAllowConnectionsWithoutCertificates`, and `RUSTGRIP_TEST_MONGO_CA`, the CA file. A `client.crt` / `client.key`
signed by it, and optionally a `rogue.crt` / `rogue.key` signed by another CA, are used from the same folder.

**ClickHouse** (`src-tauri/src/clickhouse_live_tests.rs`): version, databases, the default database check, the
server's errors, TLS on the wrong port, TLS modes and client certificates. The user is in
`RUSTGRIP_TEST_CLICKHOUSE_USER` (`default` when unset), the password in `RUSTGRIP_TEST_CLICKHOUSE_PASSWORD`, the CA
of the HTTPS port in `RUSTGRIP_TEST_CLICKHOUSE_CA` (with `client.crt` / `client.key` and `rogue.crt` / `rogue.key` next
to it, as for Redis). `RUSTGRIP_TEST_CLICKHOUSE_TLS_SSH` names the HTTPS port as the SQLite over SSH test server
reaches it (`clickhouse:8443`), for HTTPS through a tunnel. The tests only read.

**SQLite over SSH** (`src-tauri/src/sqlite_ssh_live_tests.rs`): connection checks and their messages, missing or too
old `sqlite3`, missing or read-only files and folders, hostile paths, every value type byte for byte against local
SQLite, empty results' columns, scripts failing midway, console state, data editor quoting, rebuilds, exports, dumps,
CSV import, Stop, reconnection, paging, busy timeout and WAL, query parameters. The user is in `RUSTGRIP_TEST_SQLITE_SSH_USER` (default
`rg`), the password in `RUSTGRIP_TEST_SQLITE_SSH_PASSWORD`, and optionally a private key the server accepts in
`RUSTGRIP_TEST_SQLITE_SSH_KEY`. Each test works in its own folder under `~/rgtest/` and removes it. The compose
file's `sqlite-ssh` service is such a server ([its Dockerfile](../docker/test-servers/sqlite-ssh/Dockerfile)); add
your public key to `/home/rg/.ssh/authorized_keys` for the key test.

## Project layout

**Backend** (`src-tauri/src/`)

| File               | What it does                                                                             |
| ------------------ | ---------------------------------------------------------------------------------------- |
| `lib.rs`           | Tauri commands and the app state (sessions, store)                                       |
| `config.rs`        | saved connections and folders (JSON), keychain secrets, known SSH hosts                  |
| `ui_state.rs`      | consoles, history, favorites and preferences on disk (`ui-state.json`)                   |
| `db.rs`            | sessions for each database, running scripts, values to JSON, introspection, edits, Stop  |
| `explain.rs`       | `EXPLAIN` / `ANALYZE` of one statement on the console's connection (rolled back on Postgres) |
| `paging.rs`        | console results past the row cap: the paused row stream and its pages                    |
| `tx.rs`            | console transactions: their state read from the server, Manual mode, Commit / Rollback   |
| `params.rs`        | console statements with query parameters: placeholders per dialect, binding, Postgres types |
| `result_source.rs` | which table a console result comes from (to edit it in place)                            |
| `transfer.rs`      | export (CSV, JSON, SQL, Excel), schema dumps, CSV import                                 |
| `xlsx.rs`          | Excel workbooks written as they stream (zip parts, sheet XML, typed cells)               |
| `ddl.rs`           | creation SQL of a table or view (DDL view, Postgres dump structure)                      |
| `pgdump.rs`        | Postgres dumps: types, functions, views, triggers, privileges, dependency order          |
| `rebuild.rs`       | SQLite table rebuilds (`CREATE TABLE` parser, 12-step procedure)                         |
| `snapshot.rs`      | a whole schema's structure in a few catalog queries (schema compare)                     |
| `datacmp.rs`       | data compare: both tables read in key order and merged, value rules, the sync script     |
| `tunnel.rs`        | SSH connections and port forwarding (russh)                                              |
| `sqlite_ssh.rs`    | SQLite over SSH: the remote sqlite3 processes, Stop, reconnection, paging, editable results |
| `sqlite_cli.rs`    | its protocol with sqlite3: launcher, statement framing, `.mode quote` parsing, literals  |
| `docker.rs`        | Docker container detection (bollard)                                                     |
| `redis_db.rs`      | Redis sessions: connection (TLS, tunnel), `SCAN`, reads by page, guarded edits, console   |
| `redis_cmd.rs`     | Redis console lines (redis-cli quoting), refused and confirmed commands, replies         |
| `tls.rs`           | rustls setup shared by Redis, MongoDB and ClickHouse (modes, CA, client certificates)    |
| `clickhouse_db.rs` | ClickHouse sessions over its HTTP interface (reqwest): connection, TLS, tunnel, databases |
| `mongo_db.rs`      | MongoDB sessions (official driver): connection, browsing, pages, guarded edits, console   |
| `mongo_shell.rs`   | mongosh-like statements and relaxed JSON parser, Extended JSON writer, confirmations     |
| `mongo_bridge.rs`  | in-process SOCKS5 proxy doing the TLS and the SSH routing for the driver                 |

**Frontend** (`src/`)

| File                                                      | What it does                                                    |
| --------------------------------------------------------- | --------------------------------------------------------------- |
| `App.tsx`                                                 | global state, consoles, shortcuts                               |
| `components/Sidebar`                                      | connection folders and schema tree                              |
| `components/Workspace`                                    | tabs, toolbar, editor and results                               |
| `components/SqlEditor`                                    | Monaco (one model per console)                                  |
| `components/ResultGrid`                                   | the virtualized grid                                            |
| `components/RecordView`, `GridFooter`                     | the grid's record and transposed views; selection aggregates    |
| `gridFormats.ts`, `gridAggregate.ts`, `gridPaste.ts`      | copy as (TSV, CSV, SQL, JSON...), aggregates, pasting rows      |
| `components/TableView`, `DdlView`                         | data editor (pages, filter, cell edits); the DDL tab            |
| `components/StructureEditor`, `RelationDialog`, `TableOps` | columns, relations, indexes, tables                             |
| `components/ErDiagram`                                    | ER diagram                                                      |
| `components/QueryBuilder`, `queryBuilder.ts`              | visual query builder, and its SQL                               |
| `components/TxControls`, `transactions.ts`                | console transactions: Auto / Manual, Commit, Rollback, guards   |
| `components/SchemaCompare`, `schemaDiff.ts`               | schema compare: the diff of two snapshots and the migration SQL |
| `components/DataCompare`, `dataCompare.ts`                | data compare: pickers, table pairs and keys, results, sync script |
| `components/CommandPalette`, `HistoryPanel`, `FavoritesPanel`, `ImportDialog`, `UpdateBanner` | panels and dialogs |
| `components/ErrorBoundary`                                | an error in a tab stays in that tab                             |
| `ddl.ts`, `rebuild.ts`                                    | `ALTER` / `CREATE TABLE` for each dialect; SQLite rebuilds      |
| `sql.ts`                                                  | splitting a script into statements                              |
| `plan.ts`, `components/PlanView`                          | each dialect's `EXPLAIN` output as one plan tree, hot spots     |
| `sqlFormat.ts`, `formatPrefs.ts`                          | SQL formatting, checked token by token; keyword case            |
| `components/RedisBrowser`, `RedisKeyView`, `RedisConsole` | Redis key browser, key view and edits, console                  |
| `redis.ts`, `redisCommands.ts`, `redisConsole.ts`         | Redis API and byte-safe values; command table; console log      |
| `components/MongoCollection`, `MongoConsole`, `MongoValue` | MongoDB collection tab, console, values, trees and editor      |
| `mongo.ts`                                                | MongoDB API, ordered Extended JSON, statement splitting         |
| `sqlContext.ts`, `sqlCompletion.ts`, `sqlFunctions.ts`    | completion: cursor context, suggestions, functions per dialect  |
| `sqlParams.ts`, `sqlGuards.ts`, `consoleRun.tsx`          | query parameters, dangerous statements, what's asked before a run |
| `sqlInspect.ts`, `sqlDefinition.ts`, `editorNav.ts`       | inspections (unknown tables / columns), go to definition       |
| `liveTemplates.ts`, `components/TemplatesDialog`          | live templates and their editor                                 |
| `history.ts`, `favorites.ts`, `redact.ts`                 | history, favorites, passwords masked before saving              |
| `uiState.ts`                                              | the interface's storage, loaded from and saved to disk          |
| `paging.ts`, `csv.ts`                                     | loading more rows of a result; CSV writing                      |
| `rowEdits.ts`, `resultEdit.ts`                            | pending grid edits; whether a console result is editable        |
| `theme.ts`                                                | dark, light and system themes                                   |
| `i18n.ts`, `i18n/<lang>/*.ts`                             | languages: the English text is the key, one folder per language |
| `monaco.ts`, `monaco-core.ts`                             | a minimal Monaco (SQL, Redis, MongoDB), and autocompletion     |
| `dev/tauriMock.ts`, `dev/redisMock.ts`, `dev/mongoMock.ts` | the fake backend of `npm run dev` (demo data, screenshots)      |

## CI

`.github/workflows/ci.yml` runs on every push and pull request:

- TypeScript type check, Vitest, the build, and `npm audit`.
- `cargo fmt`, `cargo clippy -D warnings` and the tests, on Windows, macOS and Linux.
- `cargo-deny`: security advisories, licenses, crates from crates.io only.

Dependabot keeps Cargo, npm and the GitHub Actions up to date (weekly, grouped).

Supply chain: every action is pinned to a commit SHA, workflows run with read-only tokens (only the release job can
write), checkouts don't keep credentials, `npm ci --ignore-scripts`, the Rust cache is only written from `master`,
and release builds don't use caches.

## Releases

Versions come from the commit messages, written as [conventional commits](https://www.conventionalcommits.org):
`feat:` bumps the minor version, `fix:` the patch, `feat!:` the major.

1. [release-please](https://github.com/googleapis/release-please) (`.github/workflows/release.yml`) keeps a
   *Release vX.Y.Z* pull request up to date: the changelog, and the version in `package.json`, `tauri.conf.json`,
   `Cargo.toml` and `Cargo.lock`.
2. Merging that pull request publishes the GitHub release and builds the signed installers for Windows, macOS
   (universal) and Linux.

**Automatic updates**: the app checks `latest.json` on the latest GitHub release at startup and every 6 hours,
checks its minisign signature against the public key in `tauri.conf.json`, then offers *Install & restart* (also
`Ctrl+K` → *Check for updates*). The installers are signed with `TAURI_SIGNING_PRIVATE_KEY` and
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, secrets of the `release` environment: only `master` can use it, and each
release build waits for a maintainer's approval.
