/**
 * The alert-only forwarding credential (option B in
 * docs/DECISION_HEADLESS_ATTENTION_FORWARDER.md): minted, rotated and
 * revoked by the host with its device token, stored as a digest only,
 * accepted by `POST /v1/attention` and refused everywhere else.
 */

import assert from 'node:assert/strict';
import { after, describe, it } from 'node:test';

import { createRouter } from './api.ts';
import { digestOf } from './credentials.ts';
import { FakeApns, OPERATOR_SECRET, RELAY_SERVICE_TOKEN, enrollPair, startHarness } from './test-harness.ts';
import type { Harness } from './test-harness.ts';

const PUSH = 'ab'.repeat(32);
const TOKEN_SHAPE = /^afc_[0-9a-f]{32}\.[0-9a-f]{64}$/;
let sequence = 0;
/** A fresh opaque event id per call. */
const eventId = (): string => (sequence += 1).toString(16).padStart(32, '0');

async function enrolled(harness: Harness) {
  const pair = await enrollPair(harness);
  await harness.request('PUT', '/v1/push-registrations', { token: pair.client.token, body: { pushToken: PUSH } });
  return pair;
}

async function mint(harness: Harness, hostToken: string): Promise<string> {
  const minted = await harness.request('POST', '/v1/attention-credentials', { token: hostToken, body: {} });
  assert.equal(minted.status, 201);
  return minted.body.token as string;
}

async function notify(harness: Harness, token: string, clientDeviceId: string) {
  return harness.request('POST', '/v1/attention', {
    token, body: { clientDeviceId, eventId: eventId() },
  });
}

describe('forwarding credential lifecycle', () => {
  it('is minted once by the host device token and stored only as a digest', async () => {
    const apns = new FakeApns();
    const harness = await startHarness({}, { apns });
    after(() => harness.close());
    const { host, client, accountToken } = await enrolled(harness);

    const minted = await harness.request('POST', '/v1/attention-credentials', { token: host.token, body: {} });
    assert.equal(minted.status, 201);
    assert.deepEqual(
      Object.keys(minted.body).sort(),
      ['createdAt', 'credentialId', 'hostDeviceId', 'scope', 'token', 'version'],
    );
    assert.equal(minted.body.version, 1);
    assert.equal(minted.body.scope, 'attention');
    assert.equal(minted.body.hostDeviceId, host.deviceId);
    const token = minted.body.token as string;
    assert.match(token, TOKEN_SHAPE);
    assert.equal(token.startsWith(`${minted.body.credentialId}.`), true);

    // Hash-only storage: neither the token nor its secret half is kept.
    const dump = JSON.stringify(harness.store.snapshot());
    assert.equal(dump.includes(token), false);
    assert.equal(dump.includes(token.split('.').at(-1)!), false);
    assert.equal(dump.includes(digestOf('attention-forwarder', token)), true);
    // Domain separation: it is not a device-token digest.
    assert.equal(dump.includes(digestOf('device', token)), false);

    // Only a host's device token may mint.
    for (const [caller, status] of [[client.token, 403], [accountToken, 401], [token, 401]] as const) {
      const refused = await harness.request('POST', '/v1/attention-credentials', { token: caller, body: {} });
      assert.equal(refused.status, status);
    }
    // The body carries nothing.
    const smuggled = await harness.request('POST', '/v1/attention-credentials', {
      token: host.token, body: { sessionName: 'secret' },
    });
    assert.equal(smuggled.status, 400);

    // It sends exactly one alert, like the host token.
    const sent = await notify(harness, token, client.deviceId);
    assert.equal(sent.status, 202);
    assert.equal(sent.body.delivered, true);
    assert.equal(apns.deliveries.length, 1);
    assert.deepEqual(Object.keys(apns.deliveries[0]!).sort(), ['collapseId', 'expiresAt', 'token']);
  });

  it('rotates by minting again: the previous credential stops at once', async () => {
    const harness = await startHarness({}, { apns: new FakeApns() });
    after(() => harness.close());
    const { host, client } = await enrolled(harness);
    const first = await mint(harness, host.token);
    assert.equal((await notify(harness, first, client.deviceId)).status, 202);
    const second = await mint(harness, host.token);
    assert.notEqual(first, second);
    assert.equal((await notify(harness, first, client.deviceId)).status, 401);
    assert.equal((await notify(harness, second, client.deviceId)).status, 202);
    const stored = harness.store.snapshot().attentionCredentials as unknown[];
    assert.equal(stored.length, 1, 'one credential per host');
  });

  it('is revoked by the host; revoking again is harmless', async () => {
    const harness = await startHarness({}, { apns: new FakeApns() });
    after(() => harness.close());
    const { host, client } = await enrolled(harness);
    const token = await mint(harness, host.token);
    const revoked = await harness.request('DELETE', '/v1/attention-credentials/current', { token: host.token });
    assert.equal(revoked.status, 200);
    assert.deepEqual(revoked.body, { revoked: true });
    assert.equal((await notify(harness, token, client.deviceId)).status, 401);
    const again = await harness.request('DELETE', '/v1/attention-credentials/current', { token: host.token });
    assert.deepEqual(again.body, { revoked: false });
    assert.equal((harness.store.snapshot().attentionCredentials as unknown[]).length, 0);
    // A client has none to revoke.
    const refused = await harness.request('DELETE', '/v1/attention-credentials/current', { token: client.token });
    assert.equal(refused.status, 403);
  });

  it('dies with the host: account revoke, operator revoke, and key rotation', async () => {
    for (const how of ['account', 'operator', 'self', 'rotate'] as const) {
      const harness = await startHarness({}, { apns: new FakeApns() });
      after(() => harness.close());
      const { host, client, accountToken } = await enrolled(harness);
      const token = await mint(harness, host.token);
      assert.equal((await notify(harness, token, client.deviceId)).status, 202);
      if (how === 'account') {
        assert.equal((await harness.request('POST', `/v1/devices/${host.deviceId}/revoke`, {
          token: accountToken, body: {},
        })).status, 200);
      } else if (how === 'operator') {
        assert.equal((await harness.request('POST', `/v1/operator/hosts/${host.deviceId}/revoke`, {
          token: OPERATOR_SECRET, body: {},
        })).status, 200);
      } else if (how === 'self') {
        assert.equal((await harness.request('POST', `/v1/devices/${host.deviceId}/revoke`, {
          token: host.token, body: {},
        })).status, 200);
      } else {
        assert.equal((await harness.request('POST', `/v1/devices/${host.deviceId}/rotate-key`, {
          token: host.token, body: { publicKey: 'ef'.repeat(32) },
        })).status, 200);
      }
      assert.equal((await notify(harness, token, client.deviceId)).status, 401, how);
      assert.equal((harness.store.snapshot().attentionCredentials as unknown[]).length, 0, how);
    }
  });

  it('is bound to the key generation it was minted under, even if a row survived', async () => {
    const harness = await startHarness({}, { apns: new FakeApns() });
    after(() => harness.close());
    const { host } = await enrolled(harness);
    const token = await mint(harness, host.token);
    const [stored] = harness.store.snapshot().attentionCredentials as Array<Record<string, unknown>>;
    assert.equal(stored!.keyGeneration, 1);
    await harness.store.rotateDeviceKey(host.deviceId, 'ef'.repeat(32));
    // Put the old row back, as a store that missed the delete would hold it.
    await harness.store.replaceAttentionCredential(stored as never);
    const subject = token.split('.')[0]!;
    assert.equal(await harness.store.hostByAttentionCredential(subject, digestOf('attention-forwarder', token)), null);
  });

  it('stops reaching a phone the host unpaired', async () => {
    const harness = await startHarness({}, { apns: new FakeApns() });
    after(() => harness.close());
    const { host, client } = await enrolled(harness);
    const token = await mint(harness, host.token);
    assert.equal((await harness.request('DELETE', `/v1/pairings/${client.deviceId}`, { token: host.token })).status, 200);
    assert.equal((await notify(harness, token, client.deviceId)).status, 403);
  });
});

describe('forwarding credential rate limits', () => {
  it('shares ATTENTION_RATE_PER_HOST with the host device token', async () => {
    const harness = await startHarness({ ATTENTION_RATE_PER_HOST: '4' }, { apns: new FakeApns() });
    after(() => harness.close());
    const { host, client } = await enrolled(harness);
    const token = await mint(harness, host.token);
    for (const caller of [host.token, token, host.token, token]) {
      assert.equal((await notify(harness, caller, client.deviceId)).status, 202);
    }
    const limited = await notify(harness, token, client.deviceId);
    assert.equal(limited.status, 429);
    assert.equal(limited.body.error, 'attention_limited');
    assert.equal((await notify(harness, host.token, client.deviceId)).status, 429);
    harness.advance(61);
    assert.equal((await notify(harness, token, client.deviceId)).status, 202);
  });

  it('shares the per-device request budget with the host device token', async () => {
    const harness = await startHarness(
      { RATE_LIMIT_PER_MINUTE: '10', ATTENTION_RATE_PER_HOST: '1000' },
      { apns: new FakeApns() },
    );
    after(() => harness.close());
    const { host, client } = await enrolled(harness);
    harness.advance(61);
    const token = await mint(harness, host.token); // 1 of 10 for the host
    let accepted = 1;
    for (;;) {
      const sent = await notify(harness, token, client.deviceId);
      if (sent.status !== 202) {
        assert.equal(sent.status, 429);
        assert.equal(sent.body.error, 'rate_limited');
        break;
      }
      accepted += 1;
    }
    assert.equal(accepted, 10);
    assert.equal((await harness.request('GET', '/v1/pairings', { token: host.token })).status, 429);
  });
});

describe('forwarding credential scope', () => {
  /** Routes that authenticate nobody: the credential must add nothing there. */
  const PUBLIC = new Set([
    'GET /health/live',
    'GET /health/ready',
    'GET /health',
    'POST /v1/accounts/claim',
    'POST /v1/enrollments/:enrollmentId/claim',
  ]);

  it('is refused by every route but POST /v1/attention, enumerated from the router', async () => {
    const harness = await startHarness({}, { apns: new FakeApns() });
    after(() => harness.close());
    const { host, client } = await enrolled(harness);
    const token = await mint(harness, host.token);
    const routes = createRouter({
      config: harness.config,
      store: harness.store,
      now: () => Date.now(),
      readiness: async () => ({ migrations: [] }),
    }).routes();
    const names = routes.map((route) => `${route.method} ${route.pattern}`);
    assert.equal(names.includes('POST /v1/attention'), true);
    assert.equal(names.includes('POST /v1/attention-credentials'), true);
    assert.equal(names.includes('DELETE /v1/attention-credentials/current'), true);
    assert.equal(new Set(names).size, names.length);

    const fill = (pattern: string): string => pattern
      .replace(':deviceId', host.deviceId)
      .replace(':peerDeviceId', client.deviceId)
      .replace(':enrollmentId', `enr_${'0'.repeat(32)}`)
      .replace(':leaseId', `lease_${'0'.repeat(32)}`);
    const anonymousRefusals = new Set<string>();
    let checked = 0;
    for (const route of routes) {
      const name = `${route.method} ${route.pattern}`;
      if (name === 'POST /v1/attention') continue;
      const path = fill(route.pattern);
      assert.equal(path.includes(':'), false, `unfilled parameter in ${name}`);
      const body = route.method === 'GET' || route.method === 'DELETE' ? undefined : {};
      const anonymous = await harness.request(route.method, path, { body });
      const withCredential = await harness.request(route.method, path, { token, body });
      if (anonymous.status === 401) anonymousRefusals.add(name);
      assert.equal(withCredential.status, anonymous.status, `${name}: the credential changed the answer`);
      if (!PUBLIC.has(name)) {
        assert.equal(withCredential.status, 401, `${name} accepted the forwarding credential`);
      }
      checked += 1;
    }
    assert.equal(checked, routes.length - 1);
    // A new route that authenticates nobody must be added to PUBLIC on
    // purpose; it cannot slip past this test.
    const publicByBehaviour = names.filter((name) => name !== 'POST /v1/attention' && !anonymousRefusals.has(name));
    assert.deepEqual(new Set(publicByBehaviour), PUBLIC);

    // Nothing changed: the host, the pairing and the credential stand.
    assert.equal((await harness.store.getDevice(host.deviceId))?.revokedAt, null);
    assert.notEqual(await harness.store.getPairing(host.deviceId, client.deviceId), null);
    assert.equal((await harness.store.getDevice(host.deviceId))?.keyGeneration, 1);
    assert.equal((await notify(harness, token, client.deviceId)).status, 202);
  });

  it('is not a relay service token or an operator secret', async () => {
    const harness = await startHarness({}, { apns: new FakeApns() });
    after(() => harness.close());
    const { host } = await enrolled(harness);
    const token = await mint(harness, host.token);
    assert.notEqual(token, RELAY_SERVICE_TOKEN);
    assert.equal((await harness.request('POST', '/private/v1/relay/redemptions', {
      token, body: { ticketId: `adm_${'0'.repeat(32)}`, attemptId: 'a'.repeat(16) },
    })).status, 401);
    assert.equal((await harness.request('POST', '/v1/operator/owner-invitations', { token, body: {} })).status, 401);
  });

  it('never reaches a log line or an audit event', async () => {
    const harness = await startHarness({}, { apns: new FakeApns() });
    after(() => harness.close());
    const { host, client, accountToken } = await enrolled(harness);
    const token = await mint(harness, host.token);
    await notify(harness, token, client.deviceId);
    await harness.request('DELETE', '/v1/attention-credentials/current', { token: host.token });
    await notify(harness, token, client.deviceId);
    const logs = JSON.stringify(harness.logs);
    assert.equal(logs.includes(token), false);
    assert.equal(logs.includes(token.split('.')[0]!), false, 'not even the credential id');
    for (const entry of harness.logs) {
      assert.deepEqual(Object.keys(entry).sort(), ['durationMs', 'method', 'path', 'status']);
    }
    const events = await harness.request('GET', '/v1/account/events', { token: accountToken });
    const actions = (events.body.events as Array<{ action: string }>).map((event) => event.action);
    assert.equal(actions.includes('attention_credential.mint'), true);
    assert.equal(actions.includes('attention_credential.revoke'), true);
    assert.equal(JSON.stringify(events.body).includes(token.split('.')[0]!), false);
  });
});
