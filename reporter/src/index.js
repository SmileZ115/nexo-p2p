const MAX_REQUEST_BYTES = 96 * 1024;
const MAX_BODY_BYTES = 60 * 1024;
const REPORT_INTERVAL_SECONDS = 60;
const BLOCK_SECONDS = 5 * 60;
const inFlight = new Set();

function json(status, value, headers = {}) {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json; charset=utf-8", ...headers },
  });
}

async function digest(value) {
  const bytes = new TextEncoder().encode(value);
  const hash = await crypto.subtle.digest("SHA-256", bytes);
  return [...new Uint8Array(hash)].map((part) => part.toString(16).padStart(2, "0")).join("");
}

async function authorized(request, secret) {
  if (!secret) return true;
  const value = request.headers.get("authorization") || "";
  return value.startsWith("Bearer ") && (await digest(value.slice(7))) === (await digest(secret));
}

async function rateKey(request) {
  return "report:" + await digest(request.headers.get("cf-connecting-ip") || "unknown");
}

function throttled(seconds) {
  return json(429, { error: "Muitos relatos enviados.", retry_after: seconds }, { "retry-after": String(seconds) });
}

async function reserve(env, key) {
  if (!env.RATE_LIMIT) return json(503, { error: "Limite de envios indisponível." });
  const now = Math.floor(Date.now() / 1000);
  const state = (await env.RATE_LIMIT.get(key, { type: "json" })) || {};
  if (Number(state.blocked_until || 0) > now) {
    return throttled(Number(state.blocked_until) - now);
  }
  if (Number(state.last || 0) + REPORT_INTERVAL_SECONDS > now) {
    await env.RATE_LIMIT.put(key, JSON.stringify({ last: now, blocked_until: now + BLOCK_SECONDS }), {
      expirationTtl: BLOCK_SECONDS + 60,
    });
    return throttled(BLOCK_SECONDS);
  }
  await env.RATE_LIMIT.put(key, JSON.stringify({ last: now }), {
    expirationTtl: REPORT_INTERVAL_SECONDS + 60,
  });
  return null;
}

async function readReport(request) {
  if (Number(request.headers.get("content-length")) > MAX_REQUEST_BYTES) {
    return json(413, { error: "Relatório grande demais." });
  }
  const reader = request.body?.getReader();
  if (!reader) return json(400, { error: "Corpo do relatório ausente." });
  const decoder = new TextDecoder("utf-8", { fatal: true });
  let bytes = 0;
  let raw = "";
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      bytes += value.byteLength;
      if (bytes > MAX_REQUEST_BYTES) {
        await reader.cancel();
        return json(413, { error: "Relatório grande demais." });
      }
      raw += decoder.decode(value, { stream: true });
    }
    return JSON.parse(raw + decoder.decode());
  } catch {
    return json(400, { error: "JSON inválido." });
  } finally {
    reader.releaseLock();
  }
}

function plain(value) {
  const html = { "&": "&amp;", "<": "&lt;", ">": "&gt;", "@": "&#64;" };
  return value.replace(/[\\\x60*_[\]{}()#+.!|~]/g, "\\$&")
    .replace(/[&<>@]/g, (char) => html[char]);
}

function table(value) {
  return plain(value.replace(/[\r\n]/g, " "));
}

function issueBody(report) {
  // Older releases post a Markdown body instead of individual fields.
  if (typeof report.body === "string" && !("description" in report)) return report.body.trim();
  const meta = report.meta ?? report.system;
  const version = meta?.version ?? report.version;
  if (typeof report.description !== "string" || !report.description.trim()
      || typeof report.log !== "string" || typeof meta?.os !== "string"
      || typeof version !== "string") return "";
  const rows = [["Versão", version], ["Sistema", meta.os]];
  if (typeof meta.logFile === "string") rows.push(["Arquivo local", meta.logFile]);
  if (typeof meta.architecture === "string") rows.push(["Arquitetura", meta.architecture]);
  const environment = meta.environment;
  if (environment && typeof environment === "object" && !Array.isArray(environment)) {
    for (const [area, details] of Object.entries(environment).slice(0, 12)) {
      if (!Array.isArray(details)) continue;
      for (const detail of details.filter((item) => typeof item === "string").slice(0, 3)) {
        rows.push([area.slice(0, 50), detail.slice(0, 500)]);
      }
    }
  }
  const fields = rows.map(([area, detail]) => ["|", table(area), "|", table(detail), "|"].join(" "));
  const body = [
    "## O que aconteceu", "", plain(report.description.trim()), "",
    "## Dados técnicos", "", "| Área | Dados |", "| --- | --- |", ...fields,
  ];
  if (report.log) {
    body.push("", "<details>", "<summary>Eventos recentes sanitizados</summary>", "",
      "\x60\x60\x60text", report.log.replace(/\x60{3,}/g, "…"), "\x60\x60\x60", "</details>");
  }
  return body.join("\n");
}

async function createIssue(env, request) {
  if (!(await authorized(request, env.CLIENT_TOKEN))) {
    return json(401, { error: "Credencial de cliente inválida." });
  }
  if (!env.GITHUB_TOKEN || !/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(env.GITHUB_REPOSITORY)) {
    return json(503, { error: "Destino do GitHub não configurado." });
  }
  const input = await readReport(request);
  if (input instanceof Response) return input;
  if (!input || typeof input !== "object" || Array.isArray(input)) {
    return json(400, { error: "Relatório inválido." });
  }
  if (!env.CLIENT_TOKEN && !("description" in input)) {
    return json(400, { error: "Use o formato estruturado do relatório." });
  }
  const title = (typeof input.title === "string" && input.title.trim())
    || "Relatório do Janjinha";
  const body = issueBody(input);
  if (!title || title.length > 200 || !body) {
    return json(400, { error: "Título ou descrição inválidos." });
  }
  if (new TextEncoder().encode(body).byteLength > MAX_BODY_BYTES) {
    return json(413, { error: "Descrição grande demais." });
  }

  const key = await rateKey(request);
  if (inFlight.has(key)) return throttled(REPORT_INTERVAL_SECONDS);
  inFlight.add(key);
  try {
    const limited = await reserve(env, key);
    if (limited) return limited;
    const response = await fetch("https://api.github.com/repos/" + env.GITHUB_REPOSITORY + "/issues", {
      method: "POST",
      headers: {
        accept: "application/vnd.github+json",
        authorization: "Bearer " + env.GITHUB_TOKEN,
        "content-type": "application/json",
        "user-agent": "Janjinha-Reporter",
        "x-github-api-version": "2022-11-28",
      },
      body: JSON.stringify({ title, body }),
    });
    const github = await response.json().catch(() => ({}));
    if (!response.ok || typeof github.html_url !== "string") {
      return json(502, { error: "O GitHub recusou a issue (HTTP " + response.status + ")." });
    }
    return json(201, { ok: true, issue_number: github.number, issue_url: github.html_url });
  } catch {
    return json(502, { error: "Falha temporária ao registrar a issue." });
  } finally {
    inFlight.delete(key);
  }
}

async function blockStatus(env, request) {
  if (!(await authorized(request, env.CLIENT_TOKEN))) {
    return json(401, { error: "Credencial de cliente inválida." });
  }
  if (!env.RATE_LIMIT) return json(503, { error: "Limite de envios indisponível." });
  const state = (await env.RATE_LIMIT.get(await rateKey(request), { type: "json" })) || {};
  const retryAfter = Math.max(0, Number(state.blocked_until || 0) - Math.floor(Date.now() / 1000));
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
    if (request.method === "POST" && ["/", "/v1/reports"].includes(url.pathname)) {
      return createIssue(env, request);
    }
    return json(404, { error: "Rota inexistente." });
  },
};
