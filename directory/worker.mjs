const TTL = 15 * 60;
const DOMAIN = new TextEncoder().encode("janjinha/account/v1\n");
const MAX_BODY = 18 * 1024;
const USERNAME = /^[a-z][a-z0-9_]{2,23}$/;
const TOKEN = /^[A-Za-z0-9_-]{43}$/;

function reply(value, status = 200) {
  return Response.json(value, { status, headers: { "Cache-Control": "no-store" } });
}

function decode(value, size) {
  if (typeof value !== "string" || !/^[A-Za-z0-9_-]+$/.test(value)) throw new Error();
  const bytes = Uint8Array.from(atob(value.replace(/-/g, "+").replace(/_/g, "/")), c => c.charCodeAt(0));
  const canonical = btoa(String.fromCharCode(...bytes)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  if (value !== canonical || (size !== undefined && bytes.length !== size)) throw new Error();
  return bytes;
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

async function verify(value, now) {
  try {
    const bytes = decode(value.payload);
    const account = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
    if (typeof account.username !== "string" || !USERNAME.test(account.username)
        || typeof account.nick !== "string" || account.nick.length < 1 || account.nick.length > 96
        || !Number.isSafeInteger(account.issued) || Math.abs(now - account.issued) > 300) return null;
    const publicKey = await crypto.subtle.importKey("raw", decode(account.key, 32), "Ed25519", false, ["verify"]);
    const message = new Uint8Array(DOMAIN.length + bytes.length);
    message.set(DOMAIN);
    message.set(bytes, DOMAIN.length);
    if (!await crypto.subtle.verify("Ed25519", publicKey, decode(value.signature, 64), message)) return null;
    return account;
  } catch {
    return null;
  }
}

async function register(request, db, now) {
  const claim = await body(request);
  const account = await verify(claim, now);
  if (!account) return reply({}, 400);
  try {
    const row = await db.prepare(`
      INSERT INTO accounts(username, key, issued, payload, signature) VALUES(?, ?, ?, ?, ?)
      ON CONFLICT(username) DO UPDATE SET issued = excluded.issued, payload = excluded.payload, signature = excluded.signature
      WHERE accounts.key = excluded.key AND excluded.issued > accounts.issued
      RETURNING payload, signature
    `).bind(account.username, account.key, account.issued, claim.payload, claim.signature).first();
    if (row) return reply(row, 201);
    const existing = await db.prepare("SELECT payload, signature FROM accounts WHERE username = ? AND key = ?")
      .bind(account.username, account.key).first();
    return existing ? reply(existing) : reply({}, 409);
  } catch (error) {
    if (String(error).includes("UNIQUE constraint failed")) return reply({}, 409);
    throw error;
  }
}

async function storeRoom(request, db, now) {
  const value = await body(request);
  try {
    if (typeof value.token !== "string" || !TOKEN.test(value.token)) return reply({}, 400);
    decode(value.token, 32);
    const bytes = decode(value.ciphertext);
    if (bytes.length < 29 || bytes.length > 8500) return reply({}, 400);
  } catch {
    return reply({}, 400);
  }
  const expires = now + TTL;
  const row = await db.prepare(`
    INSERT INTO rooms(token, ciphertext, expires) VALUES(?, ?, ?)
    ON CONFLICT(token) DO NOTHING RETURNING expires
  `).bind(value.token, value.ciphertext, expires).first();
  return row ? reply(row, 201) : reply({}, 409);
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const now = Math.floor(Date.now() / 1000);
    const ip = request.headers.get("CF-Connecting-IP");
    if (ip && env.DIRECTORY_LIMIT && !(await env.DIRECTORY_LIMIT.limit({ key: ip })).success) {
      return reply({}, 429);
    }
    try {
      if (request.method === "POST" && url.pathname === "/accounts") return await register(request, env.DB, now);
      if (request.method === "POST" && url.pathname === "/rooms") return await storeRoom(request, env.DB, now);
      if (request.method !== "GET") return reply({}, 405);
      const [, route, name, extra] = url.pathname.split("/");
      if (name === undefined || extra !== undefined) return reply({}, 404);
      if (route === "accounts" && USERNAME.test(name)) {
        const row = await env.DB.prepare("SELECT payload, signature FROM accounts WHERE username = ?").bind(name).first();
        return row ? reply(row) : reply({}, 404);
      }
      if (route === "rooms" && TOKEN.test(name)) {
        const row = await env.DB.prepare("SELECT token, ciphertext FROM rooms WHERE token = ? AND expires > ?").bind(name, now).first();
        return row ? reply(row) : reply({}, 404);
      }
      return reply({}, 404);
    } catch {
      return reply({}, 503);
    }
  },

  async scheduled(_controller, env) {
    await env.DB.prepare("DELETE FROM rooms WHERE expires <= ?").bind(Math.floor(Date.now() / 1000)).run();
  },
};
