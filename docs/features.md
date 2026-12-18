# RustGrip features

The [README](../README.md) gives the overview. This page has the details, by topic.

- [Connections](#connections)
- [SQLite over SSH](#sqlite-over-ssh)
- [Consoles](#consoles)
- [Autocompletion](#autocompletion)
- [SQL editor](#sql-editor)
- [Execution plans](#execution-plans)
- [SQL formatting](#sql-formatting)
- [Results](#results)
- [Data editor](#data-editor)
- [Schema](#schema)
- [ER diagram](#er-diagram)
- [Query builder](#query-builder)
- [Schema compare](#schema-compare)
- [Data compare](#data-compare)
- [Export, import and dumps](#export-import-and-dumps)
- [History and favorites](#history-and-favorites)
- [Redis](#redis)
- [MongoDB](#mongodb)
- [ClickHouse](#clickhouse)
- [Interface](#interface)

## Connections

**Databases**: SQLite, MySQL, MariaDB and PostgreSQL, through [sqlx](https://github.com/launchbadge/sqlx). Redis
(and Valkey), MongoDB and ClickHouse have their own sections: [Redis](#redis), [MongoDB](#mongodb),
[ClickHouse](#clickhouse).

**TLS** (through rustls), for MySQL, MariaDB and Postgres:
- Modes: off, if available, required, or required with a check of the certificate and the host name.
- The certificate can be checked against your own CA file.
- Client certificates (mutual TLS), with an unencrypted PEM key.

**SSH tunnels** (through [russh](https://github.com/Eugeny/russh)):
- Log in with a password, a private key, or an SSH agent (the OpenSSH agent or Pageant on Windows, `SSH_AUTH_SOCK`
  elsewhere).
- An optional jump host (like `ProxyJump`).
- Host keys are trusted the first time, then checked: a changed key raises an alert, for the jump host too.

**Docker detection**: running MySQL, MariaDB, Postgres, Redis, MongoDB and ClickHouse containers are listed, and their port, user, password and
database are filled in from the container's environment.

**Folders**: one folder per project. Drag connections from one folder to another; renaming or deleting a folder keeps
its connections. *Duplicate* a connection to reach the same server with another user or database.

**Passwords** are stored in the system keychain (Windows Credential Manager, macOS Keychain, Secret Service on
Linux), never in plain text.

## SQLite over SSH

Open a SQLite file that lives on a server (a Laravel `database/database.sqlite` on a dev server, say) without copying
it. RustGrip runs the server's own `sqlite3` command-line tool (3.28 or later) over SSH and talks to it: the file
never leaves the server.

**Connection**: pick SQLite, then *On a server, over SSH*:
- the path of the file on the server: absolute, `~/...`, or relative to the SSH user's home;
- the SSH settings: password, key or agent, jump host, host key check, as for tunnels;
- optionally the `sqlite3` binary to use.

**Test** says which SQLite version runs, the absolute path the file resolved to, whether it's in WAL mode, and
whether it's writable. If not, it says why: the file isn't writable, or its folder isn't (SQLite writes its journal,
`-wal` and `-shm` files next to the database, so writing needs both). A missing file is an error, unless *Create the
database file if it doesn't exist* is ticked.

**On the server**:
- `sqlite3` must be installed; PHP's `pdo_sqlite` doesn't provide it. `sudo apt install sqlite3` (Debian / Ubuntu),
  `sudo dnf install sqlite` (RHEL / Fedora), `apk add sqlite` (Alpine).
- The SSH user's login shell must be able to run `sh -c '...'` (bash, dash, ash, zsh...).

**Next to a running application**: every session waits up to 5 s for a lock before reporting *database is locked*,
and WAL databases are read without waiting for writers.

**What works**: everything local SQLite offers: consoles (their session state kept), schema tree, data editor,
structure editor and table rebuilds, DDL view, ER diagram, query builder, schema compare, execution plans, exports,
dumps, CSV import (from a file on this computer), autocompletion, results past the row cap, editable console results.

**Differences**:
- *Stop* ends the remote `sqlite3` process, the only way to interrupt it. An open transaction is rolled back, and the
  temp tables, `ATTACH`es and `PRAGMA` settings of that console are reset (the result says so).
- A dropped SSH connection is reported once, and the next query reconnects.
- The shell's dot-commands (`.tables`, `.import`...) aren't available: use SQL.
- Text values containing a NUL character are cut at the NUL when read (BLOBs are exact).
- Results from temp tables or attached databases aren't editable in place.
- Execution plans don't see the console's temp tables.
- There's no *Browse* button for a path on the server.

## Consoles

- Like DataGrip's: the consoles run on a connection of their own (one per database connection, shared by its
  consoles), so `USE`, `SET`, transactions and temporary tables last from one run to the next. The SQL of each
  console is kept across restarts.
- `Ctrl+Enter` runs the statement under the cursor (or the selection); `Ctrl+Shift+Enter` runs the whole script.
- A script gives one result tab per statement. If a statement fails, the results before it are kept.
- **Stop** (`Ctrl+F2`), with a live timer, cancels the query on the server: `KILL QUERY` on MySQL and MariaDB,
  `pg_cancel_backend` on Postgres, `sqlite3_interrupt` on SQLite. The console stays usable.
- Open a `.sql` file in a new console.

### Transactions

- **Auto / Manual**, per console (in the toolbar; saved with the console). *Auto*: each statement is committed, as
  usual. *Manual*: the first statement opens a transaction, and nothing is committed until **Commit**
  (`Ctrl+Alt+Enter`); **Rollback** (`Ctrl+Alt+Z`) undoes it. Right-click the switch (or use the command palette)
  for the mode of new consoles.
  - Postgres and SQLite: `BEGIN` before the statements, unless the script starts with its own `BEGIN`, `COMMIT`,
    `ROLLBACK`... or with a statement that can't run in a transaction (`VACUUM`, `CREATE DATABASE`). A `COMMIT`
    typed in a script ends the transaction: the statements after it in that run are each committed.
  - MySQL and MariaDB: `SET autocommit = 0`, so the server opens a new transaction by itself after a `COMMIT`, a
    `ROLLBACK` or a statement that commits implicitly (DDL), even in the middle of a script. DDL still commits what
    came before it: MySQL can't undo it.
  - Back to Auto with a transaction open asks to commit or roll it back first.
- **The state**, in both modes, comes from the server after each run, so a `BEGIN` or `COMMIT` typed by hand, an
  error, a deadlock or Stop are seen: *Transaction open · 3 statements* in the status bar, a dot on the tab.
  - Postgres: the backend's state in `pg_stat_activity` (or, when activity isn't tracked, asked on the console
    connection). After an error, *Transaction failed: roll back*: Postgres refuses every statement until the
    transaction ends, and Commit would roll it back anyway.
  - MariaDB: `@@in_transaction`. MySQL: the console's current transaction in `performance_schema`
    (`events_transactions_current`, on by default in MySQL 8); with the performance schema off, the state isn't
    shown. SQLite: `sqlite3_get_autocommit`. SQLite over SSH: an empty `BEGIN`, refused inside a transaction.
  - Stop: Postgres aborts the transaction; MySQL and MariaDB keep it open; SQLite may roll it back; SQLite over SSH
    always does (the remote process ends).
- **The consoles of a connection share its session**, so a transaction opened in one is open in the others (they
  show it too).
- **Before losing a transaction**, the app asks to commit or roll it back (or cancel): closing the last console of the
  connection, disconnecting, or quitting.
- *Explain Analyze* keeps working in a transaction (Postgres runs it in a savepoint that is rolled back). Commit and
  Rollback finish a result still loading rows on the session first: it can't load more after that.

## Autocompletion

Suggestions follow the statement under the cursor:

- After `FROM`, `JOIN`, `UPDATE` or `INTO`: tables, views and schemas.
- In expressions: first the columns of the tables in scope (aliases, CTEs and subqueries included), then the
  dialect's functions with their signature, then the keywords that fit there. A column name found in two tables is
  inserted as `u.id`.
- After `alias.` or `schema.table.`: that table's columns. Names are quoted when needed.
- After `JOIN x ON`: the join condition, taken from the foreign keys.
- `SELECT *` expands to the list of columns (from the completion list, or with `Ctrl+.`).
- Nothing is suggested inside strings and comments.

## SQL editor

**Query parameters**: a statement with parameters asks for their values before it runs (and before *Explain*).
- Recognized: `:name` everywhere; `?` on MySQL, MariaDB and SQLite (`?3` too on SQLite); `$1`, `$2`... on
  Postgres; `@name` on SQLite only, since on MySQL and MariaDB it's a user variable (`SET @n = 1`) and on Postgres
  an operator (`@>`). Never inside strings, comments, quoted names or `$$` bodies, nor `::type` casts, `:=`,
  array slices (`a[lo:hi]`) or Postgres's `?`, `?|` and `?&` jsonb operators.
- Each value is typed as text, or set to NULL. The values are remembered for each parameter until the app closes.
  Running a script asks once for all its parameters (a `:name` used in several statements gets one value).
- The values are bound by the driver, never pasted into the SQL: the statement runs as a prepared statement on
  the console's connection (session, transaction and temp tables as usual). On Postgres each value is cast from
  text to the type the server infers for its placeholder, so numbers, dates, enums or arrays (`{1,2}`) all work.
  On SQLite a value written as a number (`42`, `-1.5`) is bound as a number, anything else as text, as the
  literal typed in its place would be. SQLite over SSH has no bind API (it talks to the `sqlite3` shell): there the values are written as quoted
  literals, with the data editor's quoting.

**Confirmation of dangerous statements**: a `DELETE` or `UPDATE` without a `WHERE`, a `TRUNCATE` or a `DROP`
asks before it runs, listing the statements. Comments, strings and a `WHERE` that only belongs to a subquery don't
count; the statement after a `WITH`, a data-modifying CTE (`WITH d AS (DELETE ...)`) and `EXPLAIN ANALYZE` (which
runs it) are checked. Turn it off with *Don't ask again* in the dialog, or from the command palette.

**Inspections**: unknown tables, and unknown columns of known tables, are underlined while you type (hover for the
message). They use the schema the completion loads, and only say what is certain: nothing while the schema isn't
loaded, nothing about CTEs, aliases, subqueries, table functions, schemas that aren't loaded, tables the script
creates, or after a `USE` / `SET search_path`. Names follow each dialect's rules (Postgres folds unquoted names to
lower case; MySQL, MariaDB and SQLite ignore case).

**Go to definition** (`Ctrl+click`, `Ctrl+B` or `F12`): on a table, its tab opens; on a column, its table's
Structure tab, with the column highlighted; on an alias, a CTE or a subquery, the cursor jumps to where the
statement defines it. Holding `Ctrl` over a table or column underlines it and previews its columns.

**Live templates**: type an abbreviation and pick it in the completion list (snippet icon); `Tab` goes from one
placeholder to the next. Built in: `sel`, `selw`, `cnt`, `grp`, `ins`, `upd`, `del`, `j`, `lj`, `cte`. Add your own
with *Live templates…* in the command palette: an abbreviation, a description and a body in snippet syntax (`$1`,
`${1:table}`, `$0` for the final cursor, `\$` for a dollar). Yours are saved with the other preferences, and one
with the abbreviation of a built-in replaces it.

## Execution plans

*Explain* (next to Run, `Ctrl+Shift+E`, or the command palette) shows the plan of the statement under the cursor (or
the selection). It runs on the console's own connection.

- The plan is a tree of operations, with their estimated cost and rows, and the table, index and conditions each
  one uses. Nodes fold; the raw plan the server returned can be shown and copied.
- Flagged: full scans of big tables, the nodes taking the largest share of the cost (or time), and estimates far
  from the actual rows.
- *Analyze* also runs the statement, for the actual time, rows and loops:
  - Postgres (`EXPLAIN (ANALYZE, BUFFERS)`): always inside a transaction that is rolled back (a savepoint when the
    console is already in a transaction), so a `DELETE` deletes nothing.
  - MySQL (`EXPLAIN ANALYZE`) and MariaDB (`ANALYZE FORMAT=JSON`): `SELECT`s only, since MyISAM tables and implicit
    commits can't be undone.
  - SQLite shows `EXPLAIN QUERY PLAN`, without Analyze.

## SQL formatting

*Format* (the button, `Shift+Alt+F`, *Format Selection*, or the command palette) lays out the script or the
selection for its dialect, with [sql-formatter](https://github.com/sql-formatter-org/sql-formatter).

- One undo step, and the cursor stays on its token.
- Keywords keep their case by default, or become UPPER or lower case (right-click the button).
- The result is checked token by token against the original. If anything but the layout would change, or the SQL
  can't be parsed, or it's a MySQL `DELIMITER` script, the text is left as it was, with a message.

## Results

- A virtualized grid: tens of thousands of rows stay smooth. Sorting, filtering, resizable columns, keyboard
  navigation.
- **Select cells** like in a spreadsheet: `Shift`+click or `Shift`+arrows for a block, `Ctrl`+click for more rows,
  `Ctrl`+click on a header or `Ctrl+Space` for a column, `Shift+Space` for whole rows, `Ctrl+A` for everything.
  `Ctrl+C` copies the cells as TSV, ready to paste in a spreadsheet.
- **Aggregates of the selection**: with several cells selected, the footer shows their count, the NULLs, and the
  sum, average, min and max of the numbers. Click one to copy it.
  - Integers are summed exactly, even past 2^53; decimals are shown to 15 significant digits.
  - They are computed over the rows loaded: *over loaded rows* says so when the result (or the table) has more.
    A selection of a whole big column is added up in slices, without blocking the grid.
- **Record view** (`Ctrl+Alt+R`): the selected row as a form, each column with its type and value; previous and next
  row with the buttons or `PageUp` / `PageDown`, fields with the arrows. It edits like the grid where the grid can
  be edited (table tabs, editable results), and is read-only elsewhere.
- **Transposed** (`Ctrl+Alt+T`): the rows as columns, the columns as rows (read-only; `Enter` or a double-click opens
  the record view of that row). Again to go back to the grid.
- **Copy as** (the toolbar's *Copy as*, the context menu or `Ctrl+Alt+C`): TSV, CSV, SQL `INSERT`, SQL `UPDATE`,
  JSON, Markdown or HTML.
  - The selected cells (a single cell: its whole row); from the toolbar with one cell selected, every row shown.
  - `INSERT`s go into the table the result comes from (its computed columns left out), else into `my_table`;
    identifiers and strings are quoted for the connection's database. `UPDATE`s are offered where the grid can be
    edited: one per row, on its key as read, setting the selected columns.
  - JSON is an array of objects: numbers stay numbers, NULL is `null`, JSON columns are embedded as JSON, and
    integers past 2^53 (or decimals past 15 digits) are strings so a JavaScript reader doesn't round them.
  - Binary values become hex literals in SQL; a value the grid only holds the start of (over 32 bytes) is written
    `NULL /* n bytes not loaded */` in an `INSERT` rather than cut, and left out of an `UPDATE` (a comment after the
    statement names it), so running it never erases the value.
  - HTML is also put on the clipboard as rich text: pasted in a mail or a document, it is a table.
- **Large results**: a console result shows its first 10 000 rows. *Load more* reads the next 10 000, *Load all*
  reads the rest page by page (it asks before going past 200 000 rows, and Stop keeps the rest available).
  - The query is not run again: its rows keep streaming on the console's connection, so the pages are the same
    result, in the same order.
  - In a script, the statements after that result run once its rows are all read. Running another query on the
    connection skips the remaining rows and finishes the script first.
  - Stop, closing the console or disconnecting releases the result.
- **Edit results in place**, when a result comes from one table and includes its primary key (or a unique NOT NULL
  key):
  - An *Editable: schema.table* badge says so. A read-only result says why: a join, a view, no key column, an
    aggregate...
  - The source table comes from the driver's column information, and the statement is checked to be a plain
    `SELECT ... FROM table`. Only the columns of that table can be edited; computed columns stay read-only.
  - Editing works like in a table tab (cells, NULL, deleting rows, `Ctrl+S`), across the loaded pages.
  - Changes are saved in one transaction, on the key values as they were read. If a row changed or was deleted in
    the meantime, nothing is saved.
  - In a console in Manual mode, or while a transaction is open on its session, the changes go into that
    transaction (in a savepoint, undone alone if a row doesn't match), and are committed with it. Saving them on
    another connection would wait for the locks the transaction holds, or not see its changes.
  - Running the query again asks before dropping unsaved changes.

## Data editor

Clicking a table opens its data: pages of 500 rows, sorting on the server, and a `WHERE` filter with autocompletion
(the table's columns first, then functions and keywords).

- **Edit**: double-click, `Enter` or start typing to edit a cell; `Ctrl+Alt+N` sets it to NULL.
- **Rows**: `Alt+Insert` adds a row (cells left empty get their DEFAULT); `Delete` marks the selected rows for
  deletion (Shift or Ctrl+click to select several).
- **Save** with `Ctrl+S`: every change is applied in one transaction, with parameterized `UPDATE`s on the primary
  key. If a row no longer matches exactly, nothing is saved. Tables without a primary key can only get new rows.
- **Cell editors**: date, datetime, timestamp and time pickers (with a "now" button). JSON cells (JSON columns, or
  text that is valid JSON) open an editor with highlighting, folding, Format / Minify and live validation.
- **Paste rows** (`Ctrl+V`): TSV or CSV from the clipboard (Excel, another grid, *Copy as*) fills the cells from the
  selected one, as pending changes saved with `Ctrl+S`. Rows past the last one are added as new rows; an empty
  field is NULL, or leaves a new row's cell to its DEFAULT. A first line naming the columns is skipped, and one
  value pasted over several selected cells fills them all. Quotes are read as Excel writes them (a field quoted
  whole); text that merely starts with a quote is pasted as it is. A preview asks first when the paste is large,
  when the values don't fit the columns, or when some fall on read-only cells (skipped). Editable console results
  take pastes too, on their loaded rows.
- **Context menu** (right-click a cell): editor, NULL, copy, copy as, paste, record view, add or delete rows.
- **Foreign keys**: a value that references another table gets an arrow to the row it points to (`Ctrl+B`).
  Right-click a key to see the rows that point to it.

## Schema

**Schema tree**, loaded as you open it: connections, schemas, tables and views, columns with their types and keys.

**Tables**: create a table (columns, primary key, auto-increment, NOT NULL, defaults, with a live SQL preview),
rename it (open tabs follow), empty it or drop it. Emptying and dropping ask you to type the table name.

**Structure editor** (the Structure tab, or the icon of a table in the tree):
- Add, drop and rename columns; change their type, NOT NULL and DEFAULT.
- The generated `ALTER TABLE` is shown before it runs. Postgres and SQLite apply it in a transaction.
- **SQLite table rebuilds**: what SQLite's `ALTER TABLE` can't do (change a column's type, NOT NULL or DEFAULT, add
  or drop a foreign key or a UNIQUE constraint) is done by rebuilding the table, following SQLite's 12-step
  procedure in one transaction:
  - the new table is made from the stored `CREATE TABLE`, keeping AUTOINCREMENT and its counter, WITHOUT ROWID,
    STRICT, collations, generated columns, CHECK and UNIQUE;
  - the rows are copied, then the indexes and triggers created again;
  - `foreign_key_check` runs before committing, and any violation rolls everything back.
  
  The preview shows the whole script.

**Relations** (Structure tab):
- Add a foreign key from a column (the link button), or with *Add relation*: an existing or new column, the target
  table and column, ON DELETE and ON UPDATE, with type checks.
- See which tables reference this one.
- Add and drop indexes.

**DDL view** (the DDL tab of a table or view): its creation SQL, read-only, with a Copy button.
- MySQL and MariaDB: `SHOW CREATE TABLE` / `SHOW CREATE VIEW`, and the table's triggers.
- SQLite: the stored SQL of the table, its indexes and triggers.
- Postgres: rebuilt from the catalogs: columns, identity and generated columns with their sequence options,
  collations, constraints, indexes, triggers, comments, view definitions, `PARTITION BY`, `PARTITION OF` and
  `INHERITS`.

## ER diagram

Open it from a schema's menu, or the icon of a schema in the tree.

- Automatic layout; drag the cards, pan, zoom, fit to the window, show only the keys, find a table.
- Card positions are remembered for each schema.
- Relations are drawn from column to column. Drag a column's handle onto another column to create a foreign key.
- Double-click a card to open its data.

## Query builder

Open it from a schema's menu, the icon of a schema in the tree, or the command palette.

- Pick tables (click them, or drag them onto the canvas). They are joined through their foreign keys.
- Drag a column onto another to join them yourself; click a join to make it LEFT, RIGHT or FULL.
- Tick the columns to show, then set aggregates (count, sum, average...), names and sort order in a grid.
- Add conditions with plain words (equal to, contains, between, in the list, empty...), joined with AND or OR.
- The SQL is written live, with `GROUP BY` and `HAVING` when needed. Run it in the tab (`Ctrl+Enter`), or open it in
  a console to finish it by hand. The builder is saved with the tab.

## Schema compare

Open it with *Compare schema with…* in a schema's menu, or from the command palette.

- Pick a source and a target schema of the same kind of database. Connections of the same folder come first
  (dev, staging, prod...).
- It lists what differs in the structure, table by table: tables, views, columns (type, NULL, DEFAULT), primary
  keys, unique constraints, indexes, foreign keys and checks. The data is not compared.
- It writes the SQL that brings the target to the source: drops first, then new tables, columns, constraints and
  indexes, foreign keys last.
- Destructive statements (dropping a table or column, narrowing a type) are marked `-- DESTRUCTIVE` and left out
  unless *Include destructive changes* is ticked.
- On SQLite, what `ALTER TABLE` can't do is listed as "needs a table rebuild".
- Copy the SQL, save it, or open it in a console on the target: nothing runs by itself.

## Data compare

Open it with *Compare data with…* in a table's or a schema's menu, or from the command palette.

- **Two tables** (on the same connection or two, even two tables of one schema), or **two schemas**: their
  tables are paired by name and compared one after the other; the list shows each pair's result, and the tables
  found on one side only.
- **Rows are matched on a key**: the primary key, else a unique index on NOT NULL columns, else columns you pick.
  It must be unique on both sides. Columns are matched by name (regardless of case when that's unambiguous);
  columns found on one side only are listed and left out.
- **Ignored columns** (*Key and columns*): `updated_at` and other last-change columns are ignored by default.
  They aren't compared nor updated, but new rows get their value.
- **Results**: identical rows are counted, and the *Different*, *Only in source* and *Only in target* rows are
  listed, the differing cells highlighted, the source's row above the target's.
- **Big tables**: both sides are read in key order, on a connection of their own, and compared as the rows come,
  so memory stays flat whatever the size. The counts are exact; the first 10,000 rows of each category are kept
  for the view and the script. The progress (rows read) shows while it runs, and *Stop* ends it.
- **Values are compared by what they mean**: `1`, `1.0` and `1.00` (integer, decimal, float) are equal, floats
  at the precision of the less precise side, big integers and decimals exactly; NULL is not `''`; text equals a
  blob of the same bytes; a timestamp with a time zone equals the same UTC time without one; JSON compares as
  documents (key order and spacing don't matter, MariaDB's JSON too); text holding a number, a date or JSON
  (SQLite) equals that value.
- **Sync script**: the `INSERT`s, `UPDATE`s (only the differing columns) and `DELETE`s that make the target's rows
  the same as the source's, in one transaction, each in the target's dialect, with the same literals as the dumps.
  `DELETE`s are left out unless ticked. Generated columns aren't written. Across tables, the deletes go children
  first and the inserts parents first (foreign keys), and foreign key checks are deferred to the commit where the
  database can (Postgres `DEFERRABLE` constraints, SQLite).
- Copy the script, save it, open it in a console on the target, or **apply** it after a confirmation: one
  transaction, where each statement must change exactly one row, otherwise nothing is changed (the target changed
  since the comparison). The tables are compared again afterwards.
- When more rows differ than were kept, *Save the full script…* compares the tables again and writes every
  statement to the file as it goes.
- The two sides can be different kinds of databases (SQLite and Postgres, say): values are compared by meaning and
  the script is written for the target.

## Export, import and dumps

**Export** a table (following its `WHERE` filter) to CSV, JSON, SQL `INSERT`s or Excel; the backend streams it to the
file. Console results can be saved as CSV, JSON, SQL `INSERT`s, Markdown, HTML or Excel.

**Excel** (`.xlsx`): one sheet, a bold frozen header row, columns sized to their first values. Floating-point values
(`DOUBLE`, `REAL`...) are numbers. Exact ones (integers, decimals) are numbers when Excel holds them exactly (15
significant digits), else text, like big integers; NULL leaves the cell empty. A sheet holds at most 1,048,575
rows: past that, the export stops with an error (use CSV).

*CSV (safe for Excel)* puts a `'` before text cells that start with `=`, `+`, `-`, `@`, a tab or a carriage return,
so a spreadsheet doesn't run them as formulas. Numbers are left alone.

**Import** a CSV: preview, delimiter and header detection, column mapping, all in one transaction.

**Dump a schema** to a `.sql` file, with or without the data.

- On restore, SQLite and Postgres dumps run in one transaction (MySQL can't roll back DDL).
- The dump first drops what it creates, so it can be restored again over itself.
- Generated columns are left out of the rows: the restore computes them again.
- Views come after the tables, in dependency order. Triggers come after the rows, so restoring doesn't fire them.
- MySQL and MariaDB views are written without their DEFINER (the user restoring becomes it) and without the
  database name, so the dump restores into any database.

<details>
<summary><b>What a Postgres dump contains</b></summary>

The structure is rebuilt from the catalogs, so the dump restores into an empty database. In order:

1. The extensions the schema uses.
2. Sequences, with their start, increment, bounds and cycle (identity options too).
3. Enums, composite types, domains, range types, functions and procedures, in dependency order.
4. Tables (partitioned tables with their partitions, inheritance) and their rows (each row once, from the
   partitions).
5. Foreign keys, indexes, views and materialized views, in dependency order.
6. Triggers (after the rows, so restoring doesn't fire them) and comments.
7. Owners and privileges: on tables, columns, sequences, functions, types and the schema, including revoked
   defaults such as PUBLIC's EXECUTE.
8. Row-level security, after the rows: `ENABLE` / `FORCE ROW LEVEL SECURITY` and the policies.
9. The schema's default privileges (`ALTER DEFAULT PRIVILEGES ... IN SCHEMA`).
10. On Postgres 15 and later, the publications whose tables are all in the schema. A publication of that name that
    already exists gets the dumped tables, row filters, column lists and options. A user without the right to do
    so gets a warning.

Roles may not exist on the server you restore to. So each statement that names a role only runs where that role
exists (an owner also needs the restoring user to be a member of it), and what can't be given is skipped. A policy
keeps the roles that exist, and is skipped when none do.

Not included: database-wide default privileges, publications `FOR ALL TABLES` or naming other schemas, who granted
a privilege (the owner does, on restore), rules, aggregates, operators and foreign tables.

</details>

## History and favorites

**Query history** (`Ctrl+Shift+H`): every query with its connection, schema, duration, rows and status. Search it,
show only the current connection, put a query back in the console, or run it again. Passwords written in SQL
(`CREATE USER ... IDENTIFIED BY`, `ALTER ROLE ... PASSWORD`, `SET PASSWORD`...) are stored as `'***'`.

**Favorite queries**: save a console's query (or the selection) under a name, with the star button or
`Ctrl+Shift+S`. The *Favorites* panel (or the command palette) searches them, opens them in a new console on the
connection they were saved from, runs, renames or deletes them, updates them with the console's SQL, and copies
them.

## Redis

RustGrip also connects to Redis and Valkey (tested with Redis 7.4 and Valkey 8.1).

**Connection**: host and port, an optional ACL user, the password in the keychain, the database number. The same
TLS options, CA and client certificates as the SQL databases (there is no "if available" mode: a Redis port is
either plain or TLS), SSH tunnel and jump host, Docker detection. The connection tree lists the databases with their
number of keys.

**Key browser** (a tab per database):
- Filter by text or glob pattern (`user:*:cart`) and by type.
- Keys are read with `SCAN`, a thousand at a time with *Load more*. `KEYS` is never used.
- Keys are grouped into folders by `:`, with the number of loaded keys. Each key shows its type, TTL and memory
  size (`MEMORY USAGE`, when the server allows it). The list is virtualized, so large key spaces stay smooth.

**Key view**: type, TTL, size, encoding and memory, then the value, page by page:
- strings as text, formatted JSON or a hex dump;
- hashes (`HSCAN`, with a field filter), lists (`LRANGE`), sets (`SSCAN`), sorted sets with their scores
  (`ZRANGE`), streams (`XRANGE`).

Keys and values are carried byte for byte. Binary data is shown escaped (`\x00`, like redis-cli) or in hex, and
stays read-only.

**Editing**:
- Strings (in an editor that knows JSON), hash fields, list elements, set members, sorted set members and their
  scores, stream entries.
- Set or remove the TTL; rename a key (refused when the new name is taken); delete it (after a confirmation).
- Create a key of any type, with its first value and an optional TTL.
- Before writing, each edit checks that the key still has the type (and the list element the value) that was shown,
  in a `WATCH` / `MULTI` transaction. If someone changed it meanwhile, the edit fails instead of writing over it.

**Console**:
- One command per line, quoted like redis-cli, with highlighting and completion of the commands and their syntax.
- `Ctrl+Enter` runs the line under the cursor (or the selection), `Ctrl+Shift+Enter` every line.
- Replies read like redis-cli's (nil, integers, nested arrays, RESP3 maps, escaped binary strings, errors in red),
  with their timing.
- The console has its own connection, so `SELECT`, `CLIENT SETNAME` and `MULTI` ... `EXEC` last from one run to
  the next. *Stop* drops that connection; the next command connects again.
- Refused, because they would never return: `SUBSCRIBE`, `MONITOR`, and blocking commands without a timeout.
- Asked first: `FLUSHALL`, `FLUSHDB`, `SHUTDOWN`, `DEBUG`, `CONFIG SET` / `REWRITE`, `SCRIPT FLUSH` /
  `FUNCTION FLUSH`, cluster changes and the like.
- `KEYS` gets a warning that it blocks the server, and a pointer to the key browser.
- Commands go to the query history with their secrets masked (`AUTH`, `HELLO ... AUTH`,
  `CONFIG SET requirepass` / `masterauth`, `ACL SETUSER >password`, `MIGRATE ... AUTH` / `AUTH2`).

The SQL features (SQL consoles, tables, ER diagram, query builder, schema compare, dumps, CSV import and export,
DDL view) aren't offered on Redis connections.

**Not supported yet**: Redis Cluster and Sentinel, Pub/Sub and `MONITOR`, a Lua script editor, import, export or
dumps of keys, consumer groups, module types (RedisJSON, RediSearch...: they are listed with their type name, and
can be read in the console).

## MongoDB

Tested with MongoDB 8.3.

**Connection**: host and port, or a `mongodb://` / `mongodb+srv://` connection string (replica sets, options). A
password pasted in the string is moved to the keychain and taken out of the saved string. Optional user, auth
database (`authSource`) and default database; the same TLS modes, CA and client certificates as the other databases;
SSH tunnel and jump host; Docker detection (`MONGO_INITDB_ROOT_USERNAME` / `_PASSWORD`). *Test* shows the server
version.

Through an SSH tunnel, RustGrip talks to one server with `directConnection` (the host given, or the first host of the
connection string): `mongodb+srv://` strings can't be tunneled.

**Tree**: databases, then collections and views with their estimated document counts, then each collection's indexes.

**Collection tab**:
- Filter, sort and projection in mongosh syntax: `{ status: 'paid', total: { $gt: 100 } }`, unquoted keys,
  `ObjectId('…')`, `ISODate('…')`.
- 50 documents at a time with *Load more*, shown as a grid of the top-level fields, as trees (a closed document shows
  its first fields) or as Extended JSON. *Count* runs `countDocuments`.
- Insert, edit (in a JSON editor) and delete (after a confirmation) by `_id`.
- A save replaces the document only if it is still the one that was read (same fields, order and values). A change
  made meanwhile makes it fail with *changed meanwhile* and a *Reload* button, instead of writing over it.
- Indexes are listed, created and dropped from the tab.

**Types survive the round trip**: documents travel as Extended JSON v2, read in order. ObjectIds, dates (any year),
Decimal128, Int32 / Int64 / Double, binary data and UUIDs, regular expressions, timestamps, MinKey / MaxKey, code,
symbols, DBPointers and `undefined` are saved back exactly as they were.

**Console**: mongosh-like statements, read by a parser (not run as JavaScript):
- `db.coll.find(…)` with `.sort()`, `.limit()`, `.skip()`, `.projection()`...; `findOne`, `aggregate`,
  `countDocuments`, `distinct`, `insertOne` / `Many`, `updateOne` / `Many`, `replaceOne`, `deleteOne` / `Many`, the
  `findOneAnd…` methods, `createIndex`, `dropIndex`, `getIndexes`, `db.runCommand(…)` / `adminCommand`, `show dbs`,
  `show collections`, `use <db>`.
- Arguments accept relaxed JSON (unquoted keys, single quotes, trailing commas, comments, regex literals) and the
  shell's constructors (`ObjectId`, `ISODate`, `NumberLong`, `NumberDecimal`, `UUID`, `Timestamp`...).
- Results show with their timing, documents as trees 50 at a time. Syntax errors point at their line and column.
- Asked first: `drop`, `dropDatabase`, `deleteMany({})`, `updateMany({}, …)` and dangerous server commands
  (`shutdown`, `dropUser`, `replSetReconfig`...). `watch()` is refused.
- *Stop* kills the running operation on the server (`killOp`).
- Statements go to the query history with passwords masked (`pwd`, `db.auth`, connection strings).

The SQL features aren't offered on MongoDB connections.

**Not supported yet**: a real JavaScript shell (variables, loops, functions), a visual aggregation builder, dumps,
import and export, sharding and cluster administration, GridFS browsing, change streams.

## ClickHouse

Tested with ClickHouse 25.8.

**Connection**, through ClickHouse's HTTP interface: host and port (8123, or 8443 with TLS: the default port follows
the TLS setting), user (`default` when empty), password, optional default database. The same TLS modes, CA and client
certificates as the other databases (no "if available": a port speaks HTTP or HTTPS, not both); SSH tunnel and jump
host, the certificate still checked against the host of the settings; Docker detection (`CLICKHOUSE_USER` /
`_PASSWORD` / `_DB`, Bitnami's `CLICKHOUSE_ADMIN_*`). *Test* shows the server version, and the default database is
checked when connecting.

Errors say which setting to change: TLS on against the HTTP port, or off against the HTTPS one. The server's own
errors (wrong password, unknown database) are shown as it sends them, without its version and advice paragraphs.

**In the tree**: the server's databases, its own (`system`, `information_schema`) last.

**Not supported yet**: the schema tree and DDL view, the SQL console, the results grid and exports. They come next,
in that order.

## Interface

- **Command palette** (`Ctrl+K` or `Ctrl+P`): fuzzy search over the tables of every connected database, the open
  tabs, the connections and the actions.
- **Languages**: English, French, Spanish, German and Italian. The app follows the system language; switch with the
  language button, the settings or the command palette.
- **Themes**: dark and light. The app follows the system theme, live, or you pick one with the theme button or the
  command palette.
- **Settings** (`Ctrl+,`, the gear button or the command palette): theme and language, plus the accent color
  (eight, each tuned for both themes), the corners (sharp, slight, rounded), the density (compact, normal,
  comfortable: rows of the tree, the grid, tabs and toolbars), the interface size (80 to 150 %) and the monospace
  font and size of the editors and the result grid. Changes apply at once.
- **Saved on disk**: open consoles and their SQL, the query history, favorites, theme, language, appearance settings and layout are
  saved in `ui-state.json`, next to `connections.json` in the config folder. They survive a cleared WebView cache,
  and are the same in every build of the app (dev or installed).
- **Errors stay in their tab**: an error in a tab shows in that tab instead of blanking the window.
- **Automatic updates**: signed updates from the GitHub releases (see [development.md](development.md#releases)).
