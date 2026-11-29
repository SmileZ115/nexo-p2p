import { DatabaseSync } from 'node:sqlite';
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import worker from './worker.mjs';

const encode = value => Buffer.from(value).toString('base64url');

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

async function claim(username, keys) {
  const account = { username, nick: 'Bia', key: encode(await crypto.subtle.exportKey('raw', keys.publicKey)),
    issued: Math.floor(Date.now() / 1000) };
  const payload = Buffer.from(JSON.stringify(account));
  const signature = await crypto.subtle.sign('Ed25519', keys.privateKey, Buffer.concat([Buffer.from('janjinha/account/v1\n'), payload]));
  return { payload: encode(payload), signature: encode(signature) };
}

test('reserves usernames for a verified Ed25519 key', async () => {
  const { http } = fixture();
  const owner = await crypto.subtle.generateKey('Ed25519', true, ['sign', 'verify']);
  const other = await crypto.subtle.generateKey('Ed25519', true, ['sign', 'verify']);
  const signed = await claim('bia', owner);
  assert.equal((await http('/accounts', { ...signed, signature: encode(new Uint8Array(64)) })).status, 400);
  assert.equal((await http('/accounts', signed)).status, 201);
  assert.equal((await http('/accounts', await claim('bia', other))).status, 409);
  assert.equal((await http('/accounts', await claim('terceira', owner))).status, 409);
  assert.deepEqual(await (await http('/accounts/bia')).json(), signed);
});

test('stores only opaque invitations and expires them', async () => {
  const { http, db, env } = fixture();
  const value = { token: encode(crypto.getRandomValues(new Uint8Array(32))),
    ciphertext: encode(crypto.getRandomValues(new Uint8Array(50))) };
  const created = await http('/rooms', value);
  assert.equal(created.status, 201);
  assert.ok((await created.json()).expires > Date.now() / 1000 + 890);
  assert.equal((await http('/rooms', value)).status, 409);
  assert.deepEqual(await (await http('/rooms/' + value.token)).json(), value);
  db.exec('UPDATE rooms SET expires = 1');
  assert.equal((await http('/rooms/' + value.token)).status, 404);
  await worker.scheduled(null, env);
  assert.equal(db.prepare('SELECT COUNT(*) AS size FROM rooms').get().size, 0);
});
