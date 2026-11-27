import { env } from "cloudflare:test";
import { is } from "drizzle-orm";
import { getTableConfig, SQLiteTable } from "drizzle-orm/sqlite-core";
import { describe, expect, it } from "vitest";
import * as schema from "../src/db/schema";

const tables = Object.values(schema).filter((v) => is(v, SQLiteTable)) as SQLiteTable[];

// The migrations build the test database, so this fails when src/db/schema.ts
// changed without `npm run db:generate`, or a migration was edited by hand.
describe("schema", () => {
  it("matches what the migrations create", async () => {
    const created = await env.DB.prepare(
      "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '\\_%' ESCAPE '\\' AND name NOT LIKE 'sqlite%' AND name != 'd1_migrations'",
    ).all<{ name: string }>();
    expect(created.results.map((r) => r.name).sort()).toEqual(tables.map((t) => getTableConfig(t).name).sort());
    for (const table of tables) {
      const config = getTableConfig(table);
      const columns = await env.DB.prepare(`PRAGMA table_info(${config.name})`)
        .all<{ name: string; type: string; notnull: number; dflt_value: string | null; pk: number }>();
      const primary = config.primaryKeys[0]?.columns.map((c) => c.name) ?? config.columns.filter((c) => c.primary).map((c) => c.name);
      expect(columns.results.map((c) => [c.name, c.type.toLowerCase(), c.notnull === 1 || c.pk > 0, c.pk > 0]), config.name)
        .toEqual(config.columns.map((c) => [c.name, c.getSQLType(), c.notNull || primary.includes(c.name), primary.includes(c.name)]));
      const indexes = await env.DB.prepare(`PRAGMA index_list(${config.name})`).all<{ name: string; origin: string }>();
      expect(indexes.results.filter((i) => i.origin === "c").map((i) => i.name).sort(), config.name)
        .toEqual(config.indexes.map((i) => i.config.name).sort());
      const sql = await env.DB.prepare("SELECT sql FROM sqlite_master WHERE name = ?").bind(config.name).first<string>("sql");
      expect(/WITHOUT ROWID\s*$/i.test(sql ?? ""), `${config.name} WITHOUT ROWID`)
        .toBe((schema.WITHOUT_ROWID as readonly string[]).includes(config.name));
    }
  });
});
