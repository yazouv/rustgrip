import { Braces, Columns3, Container, DatabaseZap } from "lucide-react";
import { siSqlite } from "simple-icons";
import type { DbKind } from "../api";
import { MARIADB_SYMBOL } from "../brands/mariadb";
import postgresLogo from "../brands/postgresql-3colors.svg";

/* Database marks follow each project's trademark rules (see README, "Logos"):
 *  - PostgreSQL: its official three-color file, unmodified (shown as an image).
 *  - MariaDB: its official symbol, in its own white (its black version on the light theme).
 *  - SQLite: Simple Icons' feather (CC0); SQLite publishes no logo rules.
 *  - MySQL: Oracle allows its logo only under a written agreement, so a neutral badge.
 *  - Docker: its whale needs Docker's authorization, so a generic container icon.
 *  - Redis: Redis Ltd.'s trademark policy doesn't clearly allow its logo here, so a generic icon,
 *    not in Redis red (the policy also asks not to imitate its visual identity).
 *  - MongoDB: its policy forbids altering the leaf and allows the marks "only to identify and
 *    distinguish MongoDB products and services", without a clear rule for this use, so a generic
 *    icon (braces, for documents), not a leaf and not in MongoDB green.
 *  - ClickHouse: its trademark policy allows the word mark, "but not the logo", to describe
 *    compatibility, so a generic icon (columns, for a column store), not its bars nor its yellow. */

/** The database's mark. */
export function KindIcon({ kind, size = 18 }: { kind: DbKind; size?: number }) {
  switch (kind) {
    case "postgres":
      return (
        <span className="kind-icon" title="PostgreSQL" style={{ width: size, height: size }}>
          <img src={postgresLogo} width={size} height={size} alt="" draggable={false} />
        </span>
      );
    case "mariadb":
      return <Glyph title={MARIADB_SYMBOL.title} viewBox={MARIADB_SYMBOL.viewBox} color={`var(--mariadb-mark, ${MARIADB_SYMBOL.color})`} paths={MARIADB_SYMBOL.paths} size={size} />;
    case "sqlite":
      return <Glyph title="SQLite" viewBox="0 0 24 24" color={readable(siSqlite.hex)} paths={[siSqlite.path]} size={size} />;
    case "mysql":
      return (
        <span className="kind-icon kind-badge" title="MySQL" style={{ width: size, height: size, fontSize: size * 0.5, color: MYSQL_BLUE, borderColor: `${MYSQL_BLUE}66` }}>
          My
        </span>
      );
    case "redis":
      return (
        <span className="kind-icon" title="Redis" style={{ width: size, height: size, color: "var(--redis-icon)" }}>
          <DatabaseZap size={size} strokeWidth={1.8} />
        </span>
      );
    case "mongo":
      return (
        <span className="kind-icon" title="MongoDB" style={{ width: size, height: size, color: "var(--mongo-icon)" }}>
          <Braces size={size} strokeWidth={1.8} />
        </span>
      );
    case "clickhouse":
      return (
        <span className="kind-icon" title="ClickHouse" style={{ width: size, height: size, color: "var(--clickhouse-icon)" }}>
          <Columns3 size={size} strokeWidth={1.8} />
        </span>
      );
  }
}

const MYSQL_BLUE = "#5b8fc0";

/** A neutral container icon: Docker's whale may not be used without its authorization. */
export function DockerIcon({ size = 14 }: { size?: number }) {
  return (
    <span className="kind-icon" title="Docker" style={{ width: size, height: size, color: "var(--docker)" }}>
      <Container size={size} strokeWidth={1.8} />
    </span>
  );
}

function Glyph(p: { title: string; viewBox: string; color: string; paths: string[]; size: number }) {
  return (
    <span className="kind-icon" title={p.title} style={{ width: p.size, height: p.size }}>
      <svg viewBox={p.viewBox} width={p.size} height={p.size} aria-hidden="true">
        <g fill={p.color}>
          {p.paths.map((d, i) => (
            <path key={i} d={d} />
          ))}
        </g>
      </svg>
    </span>
  );
}

const cache = new Map<string, string>();

/** Mixes the color with white until its relative luminance passes `min` (exported for tests). */
export function readable(hex: string, min = 0.2): string {
  const key = `${hex}:${min}`;
  const hit = cache.get(key);
  if (hit) return hit;
  const rgb = [0, 2, 4].map((i) => parseInt(hex.slice(i, i + 2), 16));
  let out = rgb;
  for (let t = 0; t <= 1 && luminance(out) < min; t += 0.05) out = rgb.map((c) => Math.round(c + (255 - c) * t));
  const res = `#${out.map((c) => c.toString(16).padStart(2, "0")).join("")}`;
  cache.set(key, res);
  return res;
}

function luminance([r, g, b]: number[]): number {
  const lin = (c: number) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}
