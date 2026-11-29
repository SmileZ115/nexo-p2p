import { DatabaseSync } from 'node:sqlite';
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import worker from './worker.mjs';

function fixture() {
  const db = new DatabaseSync(':memory:');
  db.exec(readFileSync(new URL('./schema.sql', import.meta.url), 'utf8'));
  const env = { DB: {
    prepare(sql) {
      const statement = db.prepare(sql);
      return { bind: (...args) => ({ first: async () => statement.get(...args), run: async () => statement.run(...args) }) };
    },
  } };
  const http = (path, value) => worker.fetch(new Request('https://directory.example' + path,
    value === undefined ? {} : { method: 'POST', body: JSON.stringify(value) }), env);
  return { db, env, http };
}

async function claim(username, keys, timestamp = Date.now()) {
  const publicKey = Buffer.from(await crypto.subtle.exportKey('raw', keys.publicKey)).toString('hex');
  const message = Buffer.from(`register_user:${username}:${publicKey}:${timestamp}`);
  const signature = Buffer.from(await crypto.subtle.sign('Ed25519', keys.privateKey, message)).toString('hex');
  return { username, publicKey, timestamp, signature, endpointHint: null };
}

test('exposes identity lookup and reserves usernames by a valid Ed25519 signature', async () => {
  const { http } = fixture();
  const owner = await crypto.subtle.generateKey('Ed25519', true, ['sign', 'verify']);
  const other = await crypto.subtle.generateKey('Ed25519', true, ['sign', 'verify']);
  const route = '/v1/users/register';
  const signed = await claim('0.bia_1', owner);
  assert.equal((await http(route, { ...signed, signature: '0'.repeat(128) })).status, 401);
  assert.equal((await http(route, await claim('0.bia_1', owner, Date.now() - 301_000))).status, 401);
  assert.equal((await http(route, signed)).status, 200);
  assert.equal((await http(route, await claim('0.bia_1', other))).status, 409);
  const located = await (await http('/v1/users/lookup?username=0.bia_1')).json();
  assert.equal(located.publicKey, signed.publicKey);
  assert.equal(located.username, signed.username);
  assert.equal(located.endpointHint, null);
});

test('validates invite TTL, returns encrypted payload and expires it', async () => {
  const { http, db, env } = fixture();
  const value = { keyword: 'keyword-test', roomTag: 'test', encryptedInvite: 'encrypted', ttlSeconds: 60 };
  const route = '/v1/invites';
  assert.equal((await http(route, { ...value, ttlSeconds: 59 })).status, 400);
  const created = await http(route, value);
  assert.equal(created.status, 201);
  assert.deepEqual(await created.json(), { ok: true, keyword: value.keyword, ttlSeconds: 60 });
  assert.equal((await http(route, value)).status, 409);
  const located = await (await http('/v1/invites/lookup?keyword=keyword-test')).json();
  assert.equal(located.encryptedInvite, value.encryptedInvite);
  db.exec('UPDATE directory_invites SET expiresAt = 1');
  assert.equal((await http('/v1/invites/lookup?keyword=keyword-test')).status, 404);
  await worker.scheduled(null, env);
  assert.equal(db.prepare('SELECT COUNT(*) AS size FROM directory_invites').get().size, 0);
});
