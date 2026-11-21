const MAX_REQUEST_BYTES = 96 * 1024;
const MAX_BODY_BYTES = 60 * 1024;
const REPORT_INTERVAL_SECONDS = 60;
const BLOCK_SECONDS = 5 * 60;

function json(status, value, headers = {}) {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json; charset=utf-8", ...headers },
  });
}

function bearer(request) {
  const value = request.headers.get("authorization") || "";
  return value.startsWith("Bearer ") ? value.slice(7) : "";
}

async function digest(value) {
  const bytes = new TextEncoder().encode(value);
  const hash = await crypto.subtle.digest("SHA-256", bytes);
  return [...new Uint8Array(hash)].map((part) => part.toString(16).padStart(2, "0")).join("");
}

async function authorized(request, secret) {
  const supplied = bearer(request);
  if (!supplied || !secret) return false;
  return (await digest(supplied)) === (await digest(secret));
}

function clientAddress(request) {
  return request.headers.get("cf-connecting-ip") || request.headers.get("x-forwarded-for") || "unknown";
}

async function rateState(env, request) {
  if (!env.RATE_LIMIT) return { error: json(503, { error: "Rate limit indisponível." }) };
  const key = `report:${await digest(clientAddress(request))}`;
  const now = Math.floor(Date.now() / 1000);
  const state = (await env.RATE_LIMIT.get(key, { type: "json" })) || {};
  if (Number(state.blocked_until || 0) > now) {
    const retry = Number(state.blocked_until) - now;
    return { error: json(429, { error: "Muitos relatos enviados.", retry_after: retry }, { "retry-after": String(retry) }) };
  }
  if (Number(state.last || 0) + REPORT_INTERVAL_SECONDS > now) {
    const blockedUntil = now + BLOCK_SECONDS;
    await env.RATE_LIMIT.put(key, JSON.stringify({ last: now, blocked_until: blockedUntil }), {
      expirationTtl: BLOCK_SECONDS + 60,
    });
    return { error: json(429, { error: "Muitos relatos enviados.", retry_after: BLOCK_SECONDS }, { "retry-after": String(BLOCK_SECONDS) }) };
  }
  return { key, now };
}

function validGitHubRepository(value) {
  return typeof value === "string" && /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(value);
}

async function createIssue(env, request) {
  if (!(await authorized(request, env.CLIENT_TOKEN))) {
    return json(401, { error: "Credencial de cliente inválida." });
  }
  const limited = await rateState(env, request);
  if (limited.error) return limited.error;

  const raw = await request.text();
  if (new TextEncoder().encode(raw).byteLength > MAX_REQUEST_BYTES) {
    return json(413, { error: "Relatório grande demais." });
  }
  let input;
  try {
    input = JSON.parse(raw);
  } catch {
    return json(400, { error: "JSON inválido." });
  }
  const title = typeof input.title === "string" ? input.title.trim() : "";
  const body = typeof input.body === "string" ? input.body.trim() : "";
  if (!title || title.length > 200 || !body) {
    return json(400, { error: "Título ou descrição inválidos." });
  }
  if (new TextEncoder().encode(body).byteLength > MAX_BODY_BYTES) {
    return json(413, { error: "Descrição grande demais." });
  }
  if (!env.GITHUB_TOKEN || !validGitHubRepository(env.GITHUB_REPOSITORY)) {
    return json(503, { error: "Destino do GitHub não configurado." });
  }

  const response = await fetch(`https://api.github.com/repos/${env.GITHUB_REPOSITORY}/issues`, {
    method: "POST",
    headers: {
      accept: "application/vnd.github+json",
      authorization: `Bearer ${env.GITHUB_TOKEN}`,
      "content-type": "application/json",
      "user-agent": "Janjinha-Reporter",
      "x-github-api-version": "2022-11-28",
    },
    body: JSON.stringify({ title, body }),
  });
  const github = await response.json().catch(() => ({}));
  if (!response.ok || typeof github.html_url !== "string") {
    return json(502, { error: `O GitHub recusou a issue (HTTP ${response.status}).` });
  }
  await env.RATE_LIMIT.put(limited.key, JSON.stringify({ last: limited.now }), {
    expirationTtl: REPORT_INTERVAL_SECONDS + 60,
  });
  return json(201, { issue_number: github.number, issue_url: github.html_url });
}

async function blockStatus(env, request) {
  if (!(await authorized(request, env.CLIENT_TOKEN))) {
    return json(401, { error: "Credencial de cliente inválida." });
  }
  if (!env.RATE_LIMIT) return json(503, { error: "Rate limit indisponível." });
  const key = `report:${await digest(clientAddress(request))}`;
  const now = Math.floor(Date.now() / 1000);
  const state = (await env.RATE_LIMIT.get(key, { type: "json" })) || {};
  const retryAfter = Math.max(0, Number(state.blocked_until || 0) - now);
  return json(200, { blocked: retryAfter > 0, retry_after: retryAfter });
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (request.method === "GET" && url.pathname === "/healthz") {
      return json(200, { ok: true });
    }
    if (request.method === "GET" && url.pathname === "/v1/block-status") {
      return blockStatus(env, request);
    }
    if (request.method === "POST" && url.pathname === "/v1/reports") {
      return createIssue(env, request);
    }
    return json(404, { error: "Rota inexistente." });
  },
};
