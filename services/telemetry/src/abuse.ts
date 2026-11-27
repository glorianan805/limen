// Sender tags and proof of work for uploads.

const encoder = new TextEncoder();

function hex(bytes: ArrayBuffer | Uint8Array, length = Infinity): string {
  return [...new Uint8Array(bytes).slice(0, length)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

/** Smallest accepted SOURCE_TAG_SECRET; shorter or absent secrets fail closed. */
export const MIN_SECRET_LENGTH = 32;

/**
 * A daily-rotating anonymous sender code: HMAC-SHA-256 over the edge-supplied
 * address and the UTC day, keyed with a server secret, truncated to 64 bits.
 * Without the secret the address cannot be recovered or linked across days.
 * Never accept a tag from the client.
 */
export async function sourceTag(secret: string, address: string, day: number): Promise<string> {
  const key = await crypto.subtle.importKey("raw", encoder.encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  const mac = await crypto.subtle.sign("HMAC", key, encoder.encode(`limen-source-v1\n${day}\n${address}`));
  return hex(mac, 8);
}

export const PROOF_HEADER = "limen-proof";
/** A proof is valid for this many minutes either side of the server clock. */
export const PROOF_WINDOW_MINUTES = 10;

/** SHA-256 of the proof input; the client searches nonces until it has `bits` leading zero bits. */
export async function proofDigest(body: Uint8Array, minute: number, nonce: string): Promise<Uint8Array> {
  const bodyHash = hex(await crypto.subtle.digest("SHA-256", body));
  const input = encoder.encode(`limen-pow-v1\n${minute}\n${bodyHash}\n${nonce}`);
  return new Uint8Array(await crypto.subtle.digest("SHA-256", input));
}

export function leadingZeroBits(digest: Uint8Array): number {
  let bits = 0;
  for (const byte of digest) {
    if (byte === 0) {
      bits += 8;
      continue;
    }
    return bits + Math.clz32(byte) - 24;
  }
  return bits;
}

/**
 * Checks `limen-proof: v1:<unix minute>:<nonce>`. The proof is bound to the
 * exact body and a self-chosen minute near the server's clock, so it cannot
 * be precomputed far ahead or reused for another batch. Replaying the same
 * batch is harmless: its event IDs are already seen and nothing new is stored.
 */
export async function proofValid(header: string | null, body: Uint8Array, nowMs: number, bits: number): Promise<boolean> {
  const match = header?.match(/^v1:([0-9]{1,12}):([0-9a-f]{1,32})$/);
  if (!match) return false;
  const minute = Number(match[1]);
  if (Math.abs(minute - Math.floor(nowMs / 60_000)) > PROOF_WINDOW_MINUTES) return false;
  return leadingZeroBits(await proofDigest(body, minute, match[2])) >= bits;
}
