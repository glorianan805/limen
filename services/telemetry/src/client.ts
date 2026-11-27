// A typed client for the service, inferred from its routes:
//   const api = telemetryClient("https://limen-telemetry.jilrot.workers.dev");
//   const titles = await (await api.v1.titles.$get()).json();
// The Rust app uploads with its own types; test/fixtures/upload-event-full.json
// keeps both sides in step.
import { hc } from "hono/client";
import type { AppType } from "./index";

export type { AppType };
export type { UploadBatch, UploadEvent } from "./validate";
export type { Recommendations } from "./recommendations";

export function telemetryClient(baseUrl: string, options?: Parameters<typeof hc>[1]) {
  return hc<AppType>(baseUrl, options);
}
