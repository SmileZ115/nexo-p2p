import assert from "node:assert/strict";
import test from "node:test";

import worker from "./src/index.js";

class MemoryKv {
  values = new Map();
  async get(key, options) {
    const value = this.values.get(key);
    return options?.type === "json" && value ? JSON.parse(value) : value ?? null;
  }
  async put(key, value) {
    this.values.set(key, value);
  }
}

function environment() {
  return {
    CLIENT_TOKEN: "client-token-with-enough-bytes",
    GITHUB_TOKEN: "github-secret",
    GITHUB_REPOSITORY: "SmileZ115/nexo-p2p",
    RATE_LIMIT: new MemoryKv(),
  };
}

function report(token = "client-token-with-enough-bytes") {
  return new Request("https://report.example/v1/reports", {
    method: "POST",
    headers: {
      authorization: `Bearer ${token}`,
      "cf-connecting-ip": "203.0.113.7",
    },
    body: JSON.stringify({ title: "Relatório do Janjinha", body: "| Área | Dados |" }),
  });
}

test("rejects a client without the intake token", async () => {
  const response = await worker.fetch(report("wrong-token-which-is-long"), environment());
  assert.equal(response.status, 401);
});

test("creates an issue without exposing the GitHub token to the client", async () => {
  const previous = globalThis.fetch;
  let authorization = "";
  globalThis.fetch = async (_url, options) => {
    authorization = options.headers.authorization;
    return new Response(JSON.stringify({ number: 42, html_url: "https://github.com/SmileZ115/nexo-p2p/issues/42" }), {
      status: 201,
      headers: { "content-type": "application/json" },
    });
  };
  try {
    const response = await worker.fetch(report(), environment());
    assert.equal(response.status, 201);
    assert.equal(authorization, "Bearer github-secret");
    assert.deepEqual(await response.json(), {
      issue_number: 42,
      issue_url: "https://github.com/SmileZ115/nexo-p2p/issues/42",
    });
  } finally {
    globalThis.fetch = previous;
  }
});

test("blocks a burst from the same address", async () => {
  const env = environment();
  const previous = globalThis.fetch;
  globalThis.fetch = async () => new Response(JSON.stringify({
    number: 1,
    html_url: "https://github.com/SmileZ115/nexo-p2p/issues/1",
  }), { status: 201, headers: { "content-type": "application/json" } });
  try {
    assert.equal((await worker.fetch(report(), env)).status, 201);
    const repeated = await worker.fetch(report(), env);
    assert.equal(repeated.status, 429);
    assert.equal(repeated.headers.get("retry-after"), "300");
  } finally {
    globalThis.fetch = previous;
  }
});

test("accepts structured reports without a client token on a public intake", async () => {
  const env = environment();
  delete env.CLIENT_TOKEN;
  const request = new Request("https://report.example/v1/reports", {
    method: "POST",
    headers: { "cf-connecting-ip": "203.0.113.5" },
    body: JSON.stringify({
      title: "Relatório do Janjinha",
      description: "A tela ficou preta. @user",
      version: "0.19.2",
      system: { os: "linux", architecture: "x86_64", environment: { GPU: ["A | B"] } },
      log: "WARN [webrtc] estado=failed",
    }),
  });
  const previous = globalThis.fetch;
  let body;
  globalThis.fetch = async (_, options) => {
    body = JSON.parse(options.body).body;
    return new Response(JSON.stringify({
      number: 43, html_url: "https://github.com/SmileZ115/nexo-p2p/issues/43",
    }), { status: 201, headers: { "content-type": "application/json" } });
  };
  try {
    assert.equal((await worker.fetch(request, env)).status, 201);
    assert.ok(body.includes("&#64;user"));
    assert.ok(body.includes("| Sistema | linux |"));
    assert.ok(body.includes("| GPU | A \\| B |"));
    assert.ok(body.includes("WARN [webrtc] estado=failed"));
  } finally {
    globalThis.fetch = previous;
  }
});
