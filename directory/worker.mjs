const MAX_BODY = 18 * 1024;
const USERNAME = /^[a-z0-9_.]{3,24}$/;
const KEYWORD = /^[a-z0-9_-]{3,40}$/;
const PUBLIC_KEY = /^[a-fA-F0-9]{64}$/;
const SIGNATURE = /^[a-fA-F0-9]{128}$/;

function reply(value, status = 200) {
  return Response.json(value, { status, headers: { "Cache-Control": "no-store" } });
}

function error(code, status) {
  return reply({ error: code }, status);
}

function matches(pattern, value) {
  return typeof value === "string" && pattern.test(value);
}

function hex(value) {
  return Uint8Array.from(value.match(/../g), byte => Number.parseInt(byte, 16));
}

async function body(request) {
  const reader = request.body?.getReader();
  if (!reader) return null;
  const bytes = new Uint8Array(MAX_BODY);
  let size = 0;
  try {
    for (;;) {
      const chunk = await reader.read();
      if (chunk.done) break;
      if (size + chunk.value.length > MAX_BODY) {
        await reader.cancel();
        return null;
      }
      bytes.set(chunk.value, size);
      size += chunk.value.length;
    }
    return JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes.subarray(0, size)));
  } catch {
    return null;
  }
}

async function verifiesRegistration(value, now) {
  if (Math.abs(now - value.timestamp) > 300_000) return false;
  try {
    const key = await crypto.subtle.importKey("raw", hex(value.publicKey), "Ed25519", false, ["verify"]);
    const message = new TextEncoder().encode(`register_user:${value.username}:${value.publicKey}:${value.timestamp}`);
    return await crypto.subtle.verify("Ed25519", key, hex(value.signature), message);
  } catch {
    return false;
  }
}

async function register(request, db, now) {
  const value = await body(request);
  if (!value || !matches(USERNAME, value.username) || !matches(PUBLIC_KEY, value.publicKey)
      || !matches(SIGNATURE, value.signature) || !Number.isSafeInteger(value.timestamp)
      || !(value.endpointHint === null || (typeof value.endpointHint === "string" && value.endpointHint.length <= 12_288))) {
    return error("invalid_payload", 400);
  }
  if (!await verifiesRegistration(value, now)) return error("invalid_signature_or_timestamp", 401);
  const key = value.publicKey.toLowerCase();
  const row = await db.prepare(`
    INSERT INTO directory_users(username, publicKey, endpointHint, updatedAt, signedAt)
    VALUES(?, ?, ?, ?, ?)
    ON CONFLICT(username) DO UPDATE SET
      endpointHint = excluded.endpointHint, updatedAt = excluded.updatedAt, signedAt = excluded.signedAt
    WHERE directory_users.publicKey = excluded.publicKey AND directory_users.signedAt < excluded.signedAt
    RETURNING username, publicKey, endpointHint, updatedAt
  `).bind(value.username, key, value.endpointHint, now, value.timestamp).first();
  if (row) return reply({ ok: true, user: row });
  const existing = await db.prepare(`
    SELECT username, publicKey, endpointHint, updatedAt
    FROM directory_users WHERE username = ? AND publicKey = ?
  `).bind(value.username, key).first();
  return existing ? reply({ ok: true, user: existing }) : error("username_taken", 409);
}

async function storeInvite(request, db, now) {
  const value = await body(request);
  if (!value || !matches(KEYWORD, value.keyword)
      || typeof value.roomTag !== "string" || value.roomTag.length < 1 || value.roomTag.length > 128
      || typeof value.encryptedInvite !== "string" || value.encryptedInvite.length < 1 || value.encryptedInvite.length > 12_288
      || !Number.isSafeInteger(value.ttlSeconds) || value.ttlSeconds < 60 || value.ttlSeconds > 86_400) {
    return error("invalid_payload", 400);
  }
  const row = await db.prepare(`
    INSERT INTO directory_invites(keyword, roomTag, encryptedInvite, createdAt, expiresAt)
    VALUES(?, ?, ?, ?, ?)
    ON CONFLICT(keyword) DO UPDATE SET
      roomTag = excluded.roomTag, encryptedInvite = excluded.encryptedInvite,
      createdAt = excluded.createdAt, expiresAt = excluded.expiresAt
    WHERE directory_invites.expiresAt <= excluded.createdAt
    RETURNING keyword
  `).bind(value.keyword, value.roomTag, value.encryptedInvite, now, now + value.ttlSeconds * 1000).first();
  return row
    ? reply({ ok: true, keyword: row.keyword, ttlSeconds: value.ttlSeconds }, 201)
    : error("keyword_in_use", 409);
}

async function lookupUser(url, db) {
  const username = url.searchParams.get("username");
  if (!matches(USERNAME, username)) return error("invalid_username", 400);
  const row = await db.prepare(`
    SELECT username, publicKey, endpointHint, updatedAt FROM directory_users WHERE username = ?
  `).bind(username).first();
  return row ? reply(row) : error("not_found", 404);
}

async function lookupInvite(url, db, now) {
  const keyword = url.searchParams.get("keyword");
  if (!matches(KEYWORD, keyword)) return error("invalid_keyword", 400);
  const row = await db.prepare(`
    SELECT keyword, roomTag, encryptedInvite, createdAt
    FROM directory_invites WHERE keyword = ? AND expiresAt > ?
  `).bind(keyword, now).first();
  return row ? reply(row) : error("not_found_or_expired", 404);
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const now = Date.now();
    const route = `${request.method} ${url.pathname}`;
    if (route === "GET /health") return reply({ ok: true, service: "janjinha-directory" });
    try {
      const ip = request.headers.get("CF-Connecting-IP");
      if (ip && env.DIRECTORY_LIMIT && !(await env.DIRECTORY_LIMIT.limit({ key: ip })).success) {
        return error("rate_limited", 429);
      }
      switch (route) {
        case "POST /v1/users/register": return await register(request, env.DB, now);
        case "GET /v1/users/lookup": return await lookupUser(url, env.DB);
        case "POST /v1/invites": return await storeInvite(request, env.DB, now);
        case "GET /v1/invites/lookup": return await lookupInvite(url, env.DB, now);
        default: return error("not_found", 404);
      }
    } catch {
      return error("unavailable", 503);
    }
  },

  async scheduled(_controller, env) {
    await env.DB.prepare("DELETE FROM directory_invites WHERE expiresAt <= ?").bind(Date.now()).run();
  },
};
