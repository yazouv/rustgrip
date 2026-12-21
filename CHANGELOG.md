# Changelog

## [0.5.0](https://github.com/yazouv/rustgrip/compare/v0.4.2...v0.5.0) (2026-12-21)


### Features

* **clickhouse:** ClickHouse connections (HTTP interface, TLS, SSH, Docker) ([817e35d](https://github.com/yazouv/rustgrip/commit/817e35df936295c7c90f43320bc66314f8922b09))
* **clickhouse:** ClickHouse connections in the UI ([829387e](https://github.com/yazouv/rustgrip/commit/829387e64d393362a2925cd5016a6336eba9be6f)), closes [#65](https://github.com/yazouv/rustgrip/issues/65)
* **clickhouse:** connect to ClickHouse over its HTTP interface (backend) ([29580d9](https://github.com/yazouv/rustgrip/commit/29580d9b23f95c7d84acd437ee0978844c871cb4)), closes [#65](https://github.com/yazouv/rustgrip/issues/65)


### Bug Fixes

* **clickhouse:** a host name is kept through an SSH tunnel, for SNI and Host ([9ce758a](https://github.com/yazouv/rustgrip/commit/9ce758a3097f0f39e7a86c153b12ae625bcc28d4))
* **clickhouse:** IPv6 hosts in brackets connect, and the tunnel name is the URL's ([e1197cf](https://github.com/yazouv/rustgrip/commit/e1197cf335846817b271bae1edb160d22fb79fac))
* **clickhouse:** request errors no longer show the URL ([3a61468](https://github.com/yazouv/rustgrip/commit/3a6146852b9672ac87663db7911e7923e38334aa))
* **clickhouse:** review follow-ups of [#86](https://github.com/yazouv/rustgrip/issues/86) ([3f621b1](https://github.com/yazouv/rustgrip/commit/3f621b15f693ab7394a147f91c50cfb5dfb74678))
* **sqlite-ssh:** Stop right after a query no longer ends the session ([2fee02f](https://github.com/yazouv/rustgrip/commit/2fee02f9bc5960ca3ccaacadc0e6dd1ee3d935a1))
* **sqlite-ssh:** Stop right after a query no longer ends the session ([956a7f1](https://github.com/yazouv/rustgrip/commit/956a7f13d02e0d443191c0b7363c9f6c1b1177df))
* **tls:** Postgres and MySQL connections checking the server against a CA file panicked ([99dcaae](https://github.com/yazouv/rustgrip/commit/99dcaaee961e6d76f9567895a1af4e4fc773f4fd))
* **ui:** a new console skips the ClickHouse connections ([eb5ef80](https://github.com/yazouv/rustgrip/commit/eb5ef807ed84258e5a794eb957055000edfe9ee6))
* **ui:** the tree filter applies to ClickHouse databases ([8be7e68](https://github.com/yazouv/rustgrip/commit/8be7e687602af55e702f60fedb2e7f5ec25602f9))

## [0.4.2](https://github.com/yazouv/rustgrip/compare/v0.4.1...v0.4.2) (2026-12-18)


### Bug Fixes

* bugs found by running the live tests against real servers ([685c7d1](https://github.com/yazouv/rustgrip/commit/685c7d1a867c97315523b3d294e1c95362d0be93))
* **datacmp:** read Postgres numeric keys in numeric order, count the rows of a sync over SSH ([01c3e57](https://github.com/yazouv/rustgrip/commit/01c3e57530de30f2d8d3e59b1b1d36afce68d0a7))
* **dump:** read the last value of the dumped sequences only ([781442e](https://github.com/yazouv/rustgrip/commit/781442e52a07f1b3a59be7ef4b412d4e820eda5a))
* **mongo:** a stop wins over a result that is ready at the same time ([c1a1c37](https://github.com/yazouv/rustgrip/commit/c1a1c37d29aa1baaa88701ca9bd59d484ace7e3c))
* **mongo:** Stop always reads as stopped ([2eb199f](https://github.com/yazouv/rustgrip/commit/2eb199f67504897ff5cf57424f6c99ed96e85ed4))
* **mongo:** Stop always reads as stopped ([c93ed53](https://github.com/yazouv/rustgrip/commit/c93ed53d9f73ca6de35168643987cb97e444dbca))

## [0.4.1](https://github.com/yazouv/rustgrip/compare/v0.4.0...v0.4.1) (2026-12-17)


### Bug Fixes

* **release:** build macOS when the Apple signing secrets aren't set ([3228880](https://github.com/yazouv/rustgrip/commit/3228880368eec350b11f907491c37bf2f83ac098))
* **release:** build macOS when the Apple signing secrets aren't set ([cccaefb](https://github.com/yazouv/rustgrip/commit/cccaefbdb7ecc4bf5fd072c7799f8afdeca6d60a))
* **release:** keep the Apple secrets in the build step, pass an empty certificate password ([841c2ef](https://github.com/yazouv/rustgrip/commit/841c2ef133d77c7a36ed32f581d493462cf845e1))

## [0.4.0](https://github.com/yazouv/rustgrip/compare/v0.3.0...v0.4.0) (2026-12-17)


### Features

* a plainer interface, and Settings for accent, corners, density, size and fonts ([5ae8015](https://github.com/yazouv/rustgrip/commit/5ae801520b109d1f01a3bffb13944947675982c0))
* Auto / Manual transactions in SQL consoles, with Commit and Rollback ([2375762](https://github.com/yazouv/rustgrip/commit/23757623da1c18240b41841ffc7ffb40c57fe049))
* data compare between two tables or schemas, with a sync script ([5c1b773](https://github.com/yazouv/rustgrip/commit/5c1b7734befffe737c7c8b8a51e5a7c614ca6220))
* flags for the languages ([0cce5f5](https://github.com/yazouv/rustgrip/commit/0cce5f5da1bf786b95629335e2fee05e09ff2283))
* **i18n:** Spanish, German and Italian for the grid tools, data compare and SQL editor texts ([a647363](https://github.com/yazouv/rustgrip/commit/a64736336a4d7c678d51f325d5439044e962a314))
* query parameters, confirmations, inspections, go to definition and live templates in the SQL editor ([1e9fdaf](https://github.com/yazouv/rustgrip/commit/1e9fdaf4f655512aef7c8fa167513568e4c8da7e))
* results grid tools: selection aggregates, record view, copy as, Excel export, paste rows ([7ab54b0](https://github.com/yazouv/rustgrip/commit/7ab54b0d6232dcdb3eb324b4468af96c147034d3))
* Spanish, German and Italian ([6cb8063](https://github.com/yazouv/rustgrip/commit/6cb8063529259a76b6761f24a52166697832cbe9))
* Spanish, German and Italian ([147cd59](https://github.com/yazouv/rustgrip/commit/147cd591783d947547b244540591e46b9e0710a0))


### Bug Fixes

* **data-compare:** keep the sync script editor after a script error ([b87a121](https://github.com/yazouv/rustgrip/commit/b87a12171459522a124fccef7e7f01658dff830e))
* **data-compare:** release the old comparisons on Swap and Refresh ([01b78db](https://github.com/yazouv/rustgrip/commit/01b78db116c85e62f06ab9bc9d659cf206b983fc))
* **datacmp:** always defer foreign key checks in the sync script ([a01d240](https://github.com/yazouv/rustgrip/commit/a01d2406361802298348fbc7cfa97b5dc932963b))
* **datacmp:** keep numerics beyond Decimal exact and in Postgres order ([b7aeac0](https://github.com/yazouv/rustgrip/commit/b7aeac0ef264a6613dbe641d89dda55759544e8a))
* **datacmp:** match keys whose type differs between the two tables ([55713bb](https://github.com/yazouv/rustgrip/commit/55713bbe3ed2d7688be2a221021e9d3c0fd4b60a))
* **datacmp:** move Postgres sequences past the synced rows ([eca433e](https://github.com/yazouv/rustgrip/commit/eca433ebb42d6347b85c27e110c43bab903a6d4b))
* **datacmp:** read Postgres arrays as text ([2803507](https://github.com/yazouv/rustgrip/commit/28035071a982d9404c73d2ba4c4d1c2b729768bb))
* **grid:** keep the quotes of pasted text that isn't quoted whole ([31a19d9](https://github.com/yazouv/rustgrip/commit/31a19d9e044595b9915cc473908b7e02191ce66e))
* **grid:** never set a binary value in a copied UPDATE when it isn't loaded in full ([4c1e26e](https://github.com/yazouv/rustgrip/commit/4c1e26ea2f1381c88cc220a94c2af455f013d79b))
* **grid:** paste with Ctrl/Cmd+V where the webview sends no paste event ([0ec9984](https://github.com/yazouv/rustgrip/commit/0ec99846e3aaacaa3c5c405b5e84be34c5298a29))
* **params:** keep values typed for a TEXT column as they were typed on SQLite ([838a3d6](https://github.com/yazouv/rustgrip/commit/838a3d66c00fd088349bb05b6a2a18b614849769))
* **params:** read rows with parameters as without, keep char(n) and bit(n) values whole ([196ddb5](https://github.com/yazouv/rustgrip/commit/196ddb52a23092f309f08421351a4b4c2a92fa66))
* **params:** split a script with parameters as its dialect reads it ([032fd7d](https://github.com/yazouv/rustgrip/commit/032fd7dc3c1718089bad7164d5c82784736cdaee))
* **settings:** take the focus, close on its own Escape only, keep column widths ([b72f351](https://github.com/yazouv/rustgrip/commit/b72f351233466e9e20195a5c42dca80714c526de))
* **transactions:** disconnect or quit anyway when Commit or Rollback fails ([53b718f](https://github.com/yazouv/rustgrip/commit/53b718f9dacf0a16d873f2c09b8e2592801f718f))
* **transactions:** keep a connection whose transaction wasn't settled ([d5a7946](https://github.com/yazouv/rustgrip/commit/d5a7946215ba56756ee7d50847f24327bb23d0ea))
* **tx:** leave alone in Manual mode the statements that can't run in a transaction ([d1076a3](https://github.com/yazouv/rustgrip/commit/d1076a3066ddec6612dd5d9acfeed531e4117e1e))
* **tx:** MySQL Manual mode when the server can't tell the transaction state ([017a689](https://github.com/yazouv/rustgrip/commit/017a689171e02093b0428b19e0db479649570ba0))
* **tx:** never report a Postgres commit that was rolled back, never leave the SSH probe's transaction open ([caa397e](https://github.com/yazouv/rustgrip/commit/caa397ea9ab5dee0f49928632476570295ad9fe8))
* **xlsx:** write floating-point values as numbers whatever their digits ([338f2a5](https://github.com/yazouv/rustgrip/commit/338f2a5df0d214834aa737c65e373a4ebe600ada))

## [0.3.0](https://github.com/yazouv/rustgrip/compare/v0.2.0...v0.3.0) (2026-12-17)


### Features

* compare two schemas and generate a migration script ([26b5aa2](https://github.com/yazouv/rustgrip/commit/26b5aa25f7734d47bf766809d15aca8f5f7997ec))
* complete Postgres schema dumps ([579ef6f](https://github.com/yazouv/rustgrip/commit/579ef6fda6d4bc7f425d354b6332148a446be63f))
* connection folders and a French / English interface ([481fdb2](https://github.com/yazouv/rustgrip/commit/481fdb26616a866f47ef2f080b6b82c795b4ff56))
* consoles, history, favorites and preferences saved on disk ([30606e7](https://github.com/yazouv/rustgrip/commit/30606e77bedaeb7c4eb579f1eaa9c92f5ca0f4b9))
* context-aware SQL autocompletion ([9721e6d](https://github.com/yazouv/rustgrip/commit/9721e6dbcea46d84df30e205116d0d1c30040387))
* DDL view, Postgres dumps with structure, CSV export safe for spreadsheets ([50896a1](https://github.com/yazouv/rustgrip/commit/50896a152869ae8b3bfcb7b96396c2ebfe15124e))
* edit console results in place when they come from one table ([ac83a8d](https://github.com/yazouv/rustgrip/commit/ac83a8da9965c97912f5aa616a7a5e1456854da1))
* execution plan viewer (EXPLAIN / ANALYZE) ([f3abb5d](https://github.com/yazouv/rustgrip/commit/f3abb5da23b7908ff3f05d5f588567f85b4795c4))
* favorite queries, saved by name and reopened from a panel or the command palette ([f0754e0](https://github.com/yazouv/rustgrip/commit/f0754e07aa09acc6d7fa5bff82c062d703378c21))
* format SQL in the console ([f288e61](https://github.com/yazouv/rustgrip/commit/f288e619d1aca404490d482801a11fe90db1965e))
* keep passwords out of the query history ([83e5d06](https://github.com/yazouv/rustgrip/commit/83e5d0631bf00311cc2453a39c927bea9308e560))
* light theme ([0635cd6](https://github.com/yazouv/rustgrip/commit/0635cd632836e1787ed0f8d30b4e07bf8a96248a))
* load console results past the 10 000-row cap ([03e0fff](https://github.com/yazouv/rustgrip/commit/03e0fff95c6ebe31e4c4d6189a5279eab6fa3dc2))
* MariaDB's current logo, from its official files ([be01dc6](https://github.com/yazouv/rustgrip/commit/be01dc6c644041b44cfacc28115dd34d5cb9fe9f))
* **mongo:** connection fields, collection browser, document editor and console in the UI, with a browser demo ([6cf3787](https://github.com/yazouv/rustgrip/commit/6cf378771b56f74a9b146cf0bc8f488c4e24dd6f))
* **mongo:** MongoDB sessions, browsing, document editing and console in the backend ([276035d](https://github.com/yazouv/rustgrip/commit/276035d08b53e4ca416af82647f0edcef129c507))
* new logo, the G grips the R ([220ee44](https://github.com/yazouv/rustgrip/commit/220ee440b2df618332b9eab39d834d9541ba92a0))
* open a SQLite file on a server over SSH ([c081195](https://github.com/yazouv/rustgrip/commit/c081195bea01c68dfa2e3a7e706285881693cd61))
* Postgres dumps keep owners, grants and row-level security ([83bc4dc](https://github.com/yazouv/rustgrip/commit/83bc4dc134d44ed633bf6b633429abc5984a897b))
* Postgres dumps keep the schema's default privileges and its publications ([5b23227](https://github.com/yazouv/rustgrip/commit/5b23227c708e267d1f7061b4ca93bb3213014ad9))
* real database and Docker logos ([e62e118](https://github.com/yazouv/rustgrip/commit/e62e1189b16646ceae86170358df98bad1c08117))
* **redis:** command table, redis-cli line splitting and secret redaction in the history ([3942991](https://github.com/yazouv/rustgrip/commit/394299115d9384037e115ff689da4c3ed32a4a1b))
* **redis:** key browser, key view and editing, command console in the UI ([a11295e](https://github.com/yazouv/rustgrip/commit/a11295e581199f6f23c97066f25729a038dfb502))
* **redis:** Redis sessions, key browsing, editing and console in the backend ([3aa2408](https://github.com/yazouv/rustgrip/commit/3aa240801da47088b00da499acaa36e00942b744))
* SQLite table rebuild for type / NOT NULL / DEFAULT changes and foreign keys on existing columns ([bfff4b5](https://github.com/yazouv/rustgrip/commit/bfff4b54e5bd60850bd26b658c3c490061299679))
* **sqlite-ssh:** choose a local file or a server's file in the connection dialog ([22a4a5e](https://github.com/yazouv/rustgrip/commit/22a4a5e0dbeaa86971afcf4bfae5a4c0d45abba4))
* **sqlite-ssh:** open a SQLite file on a server through its sqlite3 shell over SSH ([2d47a55](https://github.com/yazouv/rustgrip/commit/2d47a55ffe25b6037483981e9b342398954de41a))
* **ssh:** SSH agent authentication and jump host (ProxyJump) ([c62fd33](https://github.com/yazouv/rustgrip/commit/c62fd3367c2c1280c1fd43648325a92c84bdb5d5))
* TLS client certificates (mutual TLS) for MySQL/MariaDB and Postgres ([a87b241](https://github.com/yazouv/rustgrip/commit/a87b24196c831ebb6f1f2750b46bcb4dd7a59dc8))
* **ui:** clearer sidebar head, highlighted tree filter matches, richer tabs ([5a73ba2](https://github.com/yazouv/rustgrip/commit/5a73ba222250fdf47ddab5eab5ae1829d6e7503e))
* **ui:** consistent controls, console status bar, readable results grid, clearer sidebar and tabs ([d239359](https://github.com/yazouv/rustgrip/commit/d239359d87834899ba28135ab69a18ddecfb4282))
* **ui:** design tokens, one button system, grouped console toolbars and a console status bar ([e806b9c](https://github.com/yazouv/rustgrip/commit/e806b9c43add09357e748ea3643cae9ce346e45e))
* **ui:** result grid fits its columns, shows whole column types and a value panel ([adb3388](https://github.com/yazouv/rustgrip/commit/adb3388571ff2e55e36c8667a54f19672c9e0e64))
* visual query builder ([54a8796](https://github.com/yazouv/rustgrip/commit/54a879660bf65021164dc1c643e282267dec25de))


### Bug Fixes

* a completion picked inside a word replaces the whole word ([bbe00ea](https://github.com/yazouv/rustgrip/commit/bbe00ea7014f8b696a6ade9dd2e9278ba2fdc122))
* a container picked while SQLite over SSH was selected drops the server file settings ([e8f58ad](https://github.com/yazouv/rustgrip/commit/e8f58ad3d69c3a9a50b8630e918977415fd27793))
* an error in a tab no longer blanks the window ([18ddcda](https://github.com/yazouv/rustgrip/commit/18ddcdadff12a60ff2a472b40efcfb17a7dacb77))
* an open tab no longer reconnects right after a manual disconnect ([93c8c32](https://github.com/yazouv/rustgrip/commit/93c8c32644869b108fd06ee8ea4340980fa37b3c))
* an open table or query builder tab no longer connects again right after the user disconnects ([ffa73a9](https://github.com/yazouv/rustgrip/commit/ffa73a920752f23349e6ace41d36a98543913a27))
* completion in a UNION's ORDER BY offers the output columns only, and an alias named like a column once ([db56672](https://github.com/yazouv/rustgrip/commit/db5667212e6610f3e35ff3afb93b77626173310c))
* completion in a UNION's ORDER BY, Postgres dumps keep default privileges and publications ([a654198](https://github.com/yazouv/rustgrip/commit/a6541985b1bab25f7bf0f7e26ff63ff37eb3dea3))
* completion in unclosed calls, CAST types, USING, ON CONFLICT, ORDER BY aliases and LIMIT ([f8981a6](https://github.com/yazouv/rustgrip/commit/f8981a62e9651b84c6819c7fc97dc232ac5d39b7))
* completion offers excluded in ON CONFLICT DO UPDATE, no ON after a Postgres CROSS JOIN, window clauses in OVER ([8630465](https://github.com/yazouv/rustgrip/commit/8630465b6d2963b7a68b3ff4d2242bd4396fddbb))
* database marks follow each project's trademark rules ([bedeb5b](https://github.com/yazouv/rustgrip/commit/bedeb5b9087ebddc661768d2d5fd23c51f867aea))
* **deps:** align Tauri npm packages with the Rust crates ([cba87ab](https://github.com/yazouv/rustgrip/commit/cba87abbf025936cb821f4cb313086de951ca0ec))
* **explain:** MySQL / MariaDB executable comments count as code in the single-statement and read-only guards ([2f33462](https://github.com/yazouv/rustgrip/commit/2f33462031491e9e5ed5917872ea47d1299ea16f))
* **history:** adding a query no longer re-normalizes the whole history ([3718386](https://github.com/yazouv/rustgrip/commit/3718386104e1d70e3f92b50724086a638523fc16))
* **mongo:** a closed document in the tree view shows its first fields, so documents can be told apart ([828b015](https://github.com/yazouv/rustgrip/commit/828b015a57a11b9f88c8f321ee5763afd2348424))
* **mongodb:** the local TLS bridge requires random per-session SOCKS5 credentials ([0a63d4e](https://github.com/yazouv/rustgrip/commit/0a63d4e192a869dbd04ad0047a860d1cf822677f))
* MySQL and SQLite dumps restore views, triggers and generated columns ([dd1d7c7](https://github.com/yazouv/rustgrip/commit/dd1d7c77d0517d9b991db6d481c759f4b0cbb7cd))
* no statement-only keywords (SET, SHOW TABLES, ROLLBACK...) inside a query's clauses ([da86e53](https://github.com/yazouv/rustgrip/commit/da86e533b26d400bd020ba1633b7b822597552b0))
* **redis:** a filter that matches nothing says so, the TTL counts down, icon buttons have a label, the live tests accept Valkey ([08dbda2](https://github.com/yazouv/rustgrip/commit/08dbda2e8e166ca601bddc94b224b29e12d5c24f))
* **redis:** a Redis connection left on TLS "if available" shows Off, as it connects in clear ([51b2e9e](https://github.com/yazouv/rustgrip/commit/51b2e9e25aa8bb285a85342bfab532f5921779d2))
* **redis:** the key view reads a filtered key once typing pauses, and drops stale reads ([1a92845](https://github.com/yazouv/rustgrip/commit/1a92845268336ae8015e37449ffb32f8d3140a53))
* security audit fixes ([3547770](https://github.com/yazouv/rustgrip/commit/3547770d84629b18dd40a5712a5887f3264e44a8))
* **sqlite-ssh:** the create-file checkbox sits on one line with its text ([88e8c00](https://github.com/yazouv/rustgrip/commit/88e8c009593305506075fc0d5b76cbdaf857a39b))
* **sqlite-ssh:** the local shadow schema only replays single CREATE statements, and can't attach ([3026007](https://github.com/yazouv/rustgrip/commit/3026007137b1868a195fdcbb40c617e32556164c))
* **ssh:** passphrase-protected keys failed with "The key is encrypted" ([bebcf2c](https://github.com/yazouv/rustgrip/commit/bebcf2c48703336446a38fbd55f8b42ee86d71c7))
* the CA file and SSH keys must be picked in a file dialog too ([45c74da](https://github.com/yazouv/rustgrip/commit/45c74daa26ef297f39215b4278e56ae8ec4f2f1d))
* the Docker button stays in the connection dialog when SQLite is selected ([3a7cafe](https://github.com/yazouv/rustgrip/commit/3a7cafe3275801613c92a3e413502edaa03cd705))
* the Docker button stays in the connection dialog when SQLite is selected ([a3b70cd](https://github.com/yazouv/rustgrip/commit/a3b70cd02e0a7406c23b0f1786e55013868df6e4))
* **ui:** every icon-only button has a tooltip and an accessible name ([32a4fe2](https://github.com/yazouv/rustgrip/commit/32a4fe238b51ace348f39e5a8e4b4350bb9e72a1))

## [0.2.0](https://github.com/yazouv/rustgrip/compare/v0.1.0...v0.2.0) (2026-10-14)


### Features

* automatic releases and in-app auto-update ([f0ff8c5](https://github.com/yazouv/rustgrip/commit/f0ff8c53f6a063b700824b99fff4153c6723f080))
* cancel running queries ([d60d753](https://github.com/yazouv/rustgrip/commit/d60d753a151f33ab1f63d61170d80d62598213f8))
* command palette (Ctrl+K / Ctrl+P) ([0ce8057](https://github.com/yazouv/rustgrip/commit/0ce8057abe8942fc0093d88db469e4972cc81d5c))
* create, rename, empty and drop tables ([4f1c315](https://github.com/yazouv/rustgrip/commit/4f1c315d4193effcc89b49a81c98593edb92210f))
* ER diagram ([29a3e78](https://github.com/yazouv/rustgrip/commit/29a3e788f2209a0bd43687856190730a7ad8bc0a))
* export, import and SQL dumps ([aceb835](https://github.com/yazouv/rustgrip/commit/aceb835f5bf661844d871b8d5f160cf4b6ddb86a))
* query history ([fb5e79d](https://github.com/yazouv/rustgrip/commit/fb5e79d2f32aa31808a8526b40c011afd5a556fc))
