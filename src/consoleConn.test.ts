import { describe, expect, it } from "vitest";
import { consoleConnId } from "./consoleConn";

const ch = { id: "ch", kind: "clickhouse" as const };
const pg = { id: "pg", kind: "postgres" as const };
const redis = { id: "redis", kind: "redis" as const };

describe("consoleConnId", () => {
  it("skips a ClickHouse connection first in the list", () => {
    expect(consoleConnId([ch, pg, redis])).toBe("pg");
  });
  it("keeps the preferred connection when it has a console", () => {
    expect(consoleConnId([ch, pg, redis], "redis")).toBe("redis");
    expect(consoleConnId([ch, pg, redis], "ch")).toBe("pg");
    expect(consoleConnId([ch, pg, redis], "gone")).toBe("pg");
  });
  it("prefers a connected one when told which are", () => {
    expect(consoleConnId([ch, pg, redis], null, (id) => id === "redis" || id === "ch")).toBe("redis");
    expect(consoleConnId([ch, pg, redis], null, () => false)).toBe("pg");
  });
  it("is null when no connection has a console", () => {
    expect(consoleConnId([ch])).toBeNull();
    expect(consoleConnId([])).toBeNull();
  });
});
