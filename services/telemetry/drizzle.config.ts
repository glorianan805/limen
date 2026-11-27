// `npm run db:generate` diffs src/db/schema.ts against the last snapshot in
// migrations/meta and writes the next migration. Wrangler applies them (it
// records them in D1's d1_migrations table); drizzle-kit never connects to D1.
import { defineConfig } from "drizzle-kit";

export default defineConfig({
  dialect: "sqlite",
  schema: "./src/db/schema.ts",
  out: "./migrations",
});
