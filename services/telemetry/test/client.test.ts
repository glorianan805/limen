import { env } from "cloudflare:test";
import { describe, expect, expectTypeOf, it } from "vitest";
import fixture from "./fixtures/upload-event-full.json";
import { createApp, handle } from "../src/index";
import { telemetryClient, type UploadBatch } from "../src/client";

// The client's request and response types come from the routes (src/client.ts).
describe("typed client", () => {
  const app = createApp();
  const client = telemetryClient("https://telemetry.example", {
    fetch: (input: RequestInfo | URL, init?: RequestInit) => app.fetch(new Request(input, init), env),
  });

  it("infers response bodies from the routes", async () => {
    const response = await client.v1.titles.$get({}, { headers: { "cf-connecting-ip": "203.0.113.7" } });
    expect(response.status).toBe(200);
    if (response.status === 200) {
      const body = await response.json();
      expectTypeOf<(typeof body.titles)[number]["steam_app_id"]>().toEqualTypeOf<number>();
      expect(body.titles).toEqual([]);
    }
  });

  it("types the upload body from the validator's schema", async () => {
    const batch = { schema_version: 1, events: [{ ...fixture, event_id: "ab".repeat(16) }] } as UploadBatch;
    const response = await client.v1.events.$post({ json: batch }, { headers: { "cf-connecting-ip": "203.0.113.8" } });
    expect(response.status).toBe(200);
    // @ts-expect-error a batch needs its schema version
    await client.v1.events.$post({ json: { events: [] } });
  });

  it("types both recommendation documents", async () => {
    const headers = { "cf-connecting-ip": "203.0.113.71" };
    const response = await client.v1.recommendations.$get({}, { headers });
    expect(response.status).toBe(200);
    if (response.status === 200) {
      const body = await response.json();
      expectTypeOf<(typeof body.games)[number]["steam_app_id"]>().toEqualTypeOf<number>();
      expect(body.games).toEqual([]);
    }
    const admin = await client.v1.admin.recommendations.$get({}, { headers: { ...headers, authorization: `Bearer ${env.ADMIN_TOKEN}` } });
    expect(admin.status).toBe(200);
    if (admin.status === 200) expect((await admin.json()).window_days).toBe(90);
    expect(admin.headers.get("cache-control")).toBe("no-store");
  });
});

describe("routing", () => {
  const request = (path: string, init: RequestInit = {}) => handle(new Request(`https://telemetry.example${path}`, init), env);

  it("keeps the service's methods, preflight, headers and not-found answers", async () => {
    expect((await request("/v1/events")).status).toBe(405);
    const preflight = await request("/v1/titles/570", { method: "OPTIONS" });
    expect(preflight.status).toBe(204);
    expect(preflight.headers.get("access-control-allow-origin")).toBe("*");
    expect(preflight.headers.get("access-control-allow-methods")).toBe("GET");
    for (const path of ["/", "/v1/titles/", "/v1/titles/abc", "/v1/admin/titles/570"]) {
      const response = await request(path, { headers: { "cf-connecting-ip": "203.0.113.9" } });
      expect(response.status, path).toBe(404);
      expect(response.headers.get("content-type"), path).toBe("application/json; charset=utf-8");
      expect(response.headers.get("cache-control"), path).toBe("no-store");
    }
    expect((await request("/v1/titles", { method: "POST" })).status).toBe(404);
  });
});
