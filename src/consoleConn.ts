import type { ConnectionConfig, DbKind } from "./api";

/** The kinds that open a console: SQL, Redis and MongoDB. ClickHouse's console comes later. */
export const hasConsole = (kind: DbKind | null | undefined) => kind !== "clickhouse";

/**
 * The connection a new console opens on: `preferred` (the current tab's) when it has a console,
 * or else the first connection that has one, a connected one first when `connected` is given.
 * Null when none has a console: the console opens without a connection.
 */
export function consoleConnId(
  connections: Pick<ConnectionConfig, "id" | "kind">[],
  preferred?: string | null,
  connected?: (id: string) => boolean,
): string | null {
  const usable = connections.filter((c) => hasConsole(c.kind));
  if (preferred && usable.some((c) => c.id === preferred)) return preferred;
  return ((connected && usable.find((c) => connected(c.id))) || usable[0])?.id ?? null;
}
