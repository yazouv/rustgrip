<img src="src-tauri/icons/icon.svg" width="72" alt="RustGrip logo: a G gripping an R">

# RustGrip

[![CI](https://github.com/yazouv/rustgrip/actions/workflows/ci.yml/badge.svg)](https://github.com/yazouv/rustgrip/actions/workflows/ci.yml)

A fast, lightweight database client, in the spirit of DataGrip.
Built with **Tauri 2** (a Rust backend) and **React** + **Monaco**.

![RustGrip: a console with its results, next to the connection folders and the schema tree](docs/screenshots/console.png)

## Databases

| Database   | Connection                                                                    |
| ---------- | ----------------------------------------------------------------------------- |
| SQLite     | a local file, or a file on a server over SSH (the server's `sqlite3`, no copy) |
| MySQL      | TLS (with your own CA and client certificates), SSH tunnel, Docker detection  |
| MariaDB    | TLS (with your own CA and client certificates), SSH tunnel, Docker detection  |
| PostgreSQL | TLS (with your own CA and client certificates), SSH tunnel, Docker detection  |
| Redis      | TLS (with your own CA and client certificates), SSH tunnel, Docker detection; Valkey too |
| MongoDB    | host or `mongodb://` / `mongodb+srv://` string, TLS, SSH tunnel, Docker detection |
| ClickHouse® | HTTP / HTTPS interface, TLS (with your own CA and client certificates), SSH tunnel, Docker detection; connection and databases so far |

Passwords are kept in the system keychain, never in a file.

## What it does

**Write and run SQL**
- Consoles like DataGrip's: each has its own connection, so `USE`, `SET`, transactions and temporary tables last.
- `Ctrl+Enter` runs the statement under the cursor, `Ctrl+Shift+Enter` the whole script.
- Autocompletion that knows where the cursor is: tables after `FROM`, the columns of the tables in scope, functions,
  join conditions from the foreign keys.
- Query parameters (`:name`, `?`, `$1`) filled in a dialog and bound by the driver; a confirmation before a
  `DELETE` or `UPDATE` without `WHERE`, `TRUNCATE` or `DROP`.
- Unknown tables and columns underlined before you run; `Ctrl+click` / `Ctrl+B` goes to a table, a column or an
  alias; live templates (`sel`, `ins`, `j`...) and your own.
- Execution plans (*Explain*, `Ctrl+Shift+E`) as a tree, with the slow parts flagged; *Analyze* for the real timings.
- SQL formatting (`Shift+Alt+F`) that changes the layout and nothing else.
- Query history, favorite queries, and a Stop button that really cancels the query on the server.

**Browse and edit data**
- A fast grid (smooth with tens of thousands of rows), with sorting, filters, a record view, and the sum, average,
  min and max of the selected cells.
- Copy cells as TSV, CSV, SQL `INSERT` / `UPDATE`, JSON, Markdown or HTML; paste rows from Excel or another grid.
- Edit a table's rows, or a query's results, then save everything in one transaction.
- Date pickers, a JSON editor, and links that follow foreign keys to the row they point to.

**Design the schema**
- Create, change and drop tables, columns, indexes and foreign keys, with the SQL shown before it runs.
- The creation SQL (DDL) of any table or view.
- An ER diagram, a visual query builder, and a schema compare that writes the migration SQL.

**Move data**
- Export a table or a result to CSV, JSON, SQL or Excel; import a CSV.
- Dump a whole schema to a `.sql` file that restores into an empty database.

**Redis**
- A key browser: keys read with `SCAN`, grouped by `:` into folders, filtered by pattern and type.
- A view and an editor for each type: strings (text, JSON, hex), hashes, lists, sets, sorted sets, streams.
- A console with completion of the commands; dangerous commands ask first.

**MongoDB**
- Collections with filter, sort and projection in mongosh syntax, as a grid, trees or Extended JSON.
- Insert, edit and delete documents; a save never overwrites a change made meanwhile.
- A console for the mongosh statements (`find`, `aggregate`, `insertOne`...); dangerous ones ask first.

**Everyday comfort**
- Command palette (`Ctrl+K`): every table, tab, connection and action.
- Connection folders, one per project. English, French, Spanish, German and Italian. Dark and light themes, accent color, density and fonts to taste.
- Signed automatic updates.

The details of each feature are in **[docs/features.md](docs/features.md)**.

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/data-editor.png" alt="Data editor with pending changes"><br>
      <b>Data editor</b>: edit cells, add and delete rows, then save everything in one transaction.</td>
    <td width="50%"><img src="docs/screenshots/autocompletion.png" alt="Context-aware autocompletion"><br>
      <b>Autocompletion</b>: the columns of the tables in scope, then functions and keywords.</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/er-diagram.png" alt="ER diagram"><br>
      <b>ER diagram</b>: relations drawn column to column; drag a column onto another to add a foreign key.</td>
    <td><img src="docs/screenshots/query-builder.png" alt="Visual query builder"><br>
      <b>Query builder</b>: pick tables and columns, joins come from the foreign keys, the SQL is written live.</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/schema-compare.png" alt="Schema compare"><br>
      <b>Schema compare</b>: what differs between two schemas, and the SQL that aligns them.</td>
    <td><img src="docs/screenshots/command-palette.png" alt="Command palette"><br>
      <b>Command palette</b> (<code>Ctrl+K</code>): tables of every connected database, tabs, connections and actions.</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/light-theme.png" alt="Light theme"><br>
      <b>Light theme</b>: follows the system, or pick it yourself.</td>
    <td><img src="docs/screenshots/ddl-view.png" alt="DDL view"><br>
      <b>DDL view</b>: the creation SQL of a table or view, with its keys, indexes and triggers.</td>
  </tr>
</table>

<sub>Taken in the browser build with the demo data of <code>npm run dev</code>.</sub>

## Keyboard shortcuts

| Shortcut                | Action                                                 |
| ----------------------- | ------------------------------------------------------ |
| `Ctrl+Enter`            | Run the statement under the cursor (or the selection)  |
| `Ctrl+Shift+Enter`      | Run the whole script                                   |
| `Ctrl+F2`               | Stop the running query                                 |
| `Ctrl+Alt+Enter`        | Commit the console's transaction                       |
| `Ctrl+Alt+Z`            | Roll back the console's transaction                    |
| `Ctrl+Shift+E`          | Execution plan of the statement under the cursor       |
| `Shift+Alt+F`           | Format the script (or the selection)                   |
| `Ctrl+K` / `Ctrl+P`     | Command palette                                        |
| `Ctrl+Shift+H`          | Query history                                          |
| `Ctrl+Shift+S`          | Save the query as a favorite                           |
| `Ctrl+.`                | Expand `SELECT *` into the column list                 |
| `Ctrl+B` / `Ctrl+click` | In a console: go to the table, column or alias         |
| `Ctrl+S`                | Save the changes made in the grid                      |
| `Alt+Insert` / `Delete` | Add a row / mark the selected rows for deletion        |
| `Ctrl+Alt+N`            | Set the cell to NULL                                   |
| `Ctrl+B`                | Go to the row a foreign key points to                  |
| `Ctrl+Alt+R`            | Record view of the selected row (again: the grid)      |
| `Ctrl+Alt+T`            | Transposed view of the result (again: the grid)        |
| `Ctrl+Alt+C`            | Copy the selection as TSV, CSV, SQL, JSON, Markdown... |
| `Ctrl+V`                | Paste rows into an editable grid                       |
| `Ctrl+A` / `Ctrl+Space` | Select every cell / the column (`Shift+Space`: rows)   |

## Install

Installers for Windows, macOS and Linux are attached to each
[GitHub release](https://github.com/yazouv/rustgrip/releases). The app then updates itself.

Connections and settings are saved in the app's config folder (`connections.json` and `ui-state.json`):
`%APPDATA%\dev.rustgrip.app` on Windows, `~/Library/Application Support/dev.rustgrip.app` on macOS,
`~/.config/dev.rustgrip.app` on Linux.

## Development

You need Rust (stable) and Node 20+.

```bash
npm install
npm run tauri dev            # the app, with hot reload
npm run dev                  # the interface only, in a browser at http://localhost:1420, with demo data
npm test                     # frontend tests (Vitest)
cd src-tauri && cargo test   # backend tests
npm run tauri build          # installers, in src-tauri/target/release/bundle/
```

Tests against real database servers, the project layout, CI and releases are described in
**[docs/development.md](docs/development.md)**.

## Roadmap

Done: query cancellation, table editing, ER diagram, visual query builder, schema compare with the migration
script, context-aware autocompletion, export / import and dumps, query history, connection folders, favorites,
DDL view, SQLite table rebuilds, full Postgres dumps, TLS and client certificates, SSH agent and jump hosts, paging
of large results, SQLite over SSH, execution plans, SQL formatting, Redis, MongoDB, results grid tools (aggregates,
record view, copy as, Excel export, paste rows), data compare with a sync script, query parameters and live
templates, Auto / Manual transactions, light theme, Settings (accent, corners, density, size, fonts), French,
Spanish, German and Italian.

Next, by milestone: [0.5, ClickHouse](https://github.com/yazouv/rustgrip/milestone/3), then
[0.6, moving MongoDB and Redis data](https://github.com/yazouv/rustgrip/milestone/4) (export / import, dump /
restore). Smaller items are in [Backlog & polish](https://github.com/yazouv/rustgrip/milestone/5).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) and the [code of conduct](CODE_OF_CONDUCT.md).

## Security

See [SECURITY.md](SECURITY.md) to report a vulnerability privately.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.

### Logos

Database logos are shown only to say which database a connection uses, following each project's rules:

- **PostgreSQL**: the [official logo](https://wiki.postgresql.org/wiki/Logo), unmodified. Postgres, PostgreSQL and the
  Slonik Logo are trademarks or registered trademarks of the PostgreSQL Community Association of Canada.
- **MariaDB**: the symbol of its [official logo](https://mariadb.com/about-us/logos/), in white (black on the light
  theme). MariaDB is a trademark of MariaDB plc.
- **SQLite**: the feather from [Simple Icons](https://simpleicons.org) (CC0).
- **Redis**: a neutral icon. Redis Ltd.'s [trademark policy](https://redis.io/legal/trademark-policy/) lets open
  source clients use the Redis name without a separate license; it doesn't explicitly approve its logos for that use
  and asks not to imitate its visual identity, so RustGrip shows the name only. RustGrip is not endorsed by or
  affiliated with Redis Ltd.; it is tested with Redis® 7.4. Redis is a registered trademark of Redis Ltd. Any rights
  therein are reserved to Redis Ltd.
- **MongoDB**: a neutral icon (braces, not the leaf). MongoDB, Inc.'s
  [trademark standards](https://www.mongodb.com/legal/trademark-usage-guidelines) say "You may use the MongoDB
  trademarks only to identify and distinguish MongoDB products and services", that you may not "edit, change,
  distort, recolor, or reconfigure our marks (including our leaf logo)", and that describing "services for MongoDB" is
  fine "as long as it's true". They don't say whether a client may show the leaf to label its connections, and point
  to trademark@mongodb.com for uses they don't cover, so RustGrip uses the name only. RustGrip is not endorsed by or
  affiliated with MongoDB, Inc. MongoDB® is a registered trademark of MongoDB, Inc.
- **ClickHouse**: a neutral icon (columns, not its bars and not in its yellow). ClickHouse, Inc.'s
  [trademark policy](https://clickhouse.com/legal/trademark-policy) lets software "use the word mark, but not the logo,
  to truthfully describe the relationship between your software and ours", and asks to discuss a license for any use of
  the logo, so RustGrip uses the name only. RustGrip is not endorsed by or affiliated with ClickHouse, Inc. ClickHouse
  is a registered trademark of ClickHouse, Inc. https://clickhouse.com/
- **MySQL** and **Docker**: neutral icons. Oracle keeps the MySQL logo for companies with a written agreement, and
  Docker's whale needs Docker's permission. MySQL is a trademark of Oracle, Docker of Docker, Inc.
