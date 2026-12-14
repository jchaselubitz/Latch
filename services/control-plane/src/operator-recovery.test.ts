import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { after, it } from 'node:test';
import { enrollPair, OPERATOR_SECRET, startHarness } from './test-harness.ts';

it('recovers a host independently, with operator authentication and shared-phone isolation', async () => {
  const h = await startHarness();
  after(() => h.close());
  const { host, client, accountToken, accountId } = await enrollPair(h);
  await h.store.getOrCreateRemoteLink(accountId, host.deviceId, client.deviceId, 'room_test');
  const enrollment = await h.request('POST', '/v1/enrollments', { token: host.token, body: {} });
  assert.equal(enrollment.status, 201);
  const other = await h.request('POST', '/v1/devices', {
    token: accountToken, body: { name: 'Other host', platform: 'macos', role: 'host', publicKey: 'ef'.repeat(32) },
  });
  await h.request('POST', '/v1/pairings', { token: other.body.deviceToken, body: { clientDeviceId: client.deviceId, permission: 'control' } });
  const path = `/v1/operator/hosts/${host.deviceId}/revoke`;
  assert.equal((await h.request('POST', path, { token: client.token, body: {} })).status, 401);
  assert.equal((await h.request('POST', path, { token: 'bad', body: {} })).status, 401);
  assert.equal((await h.request('POST', `/v1/operator/hosts/${client.deviceId}/revoke`, { token: OPERATOR_SECRET, body: {} })).status, 404);
  assert.equal((await h.request('POST', path, { token: OPERATOR_SECRET, body: { extra: true } })).status, 400);
  const run = () => new Promise<{ code: number | null; output: string }>((resolve, reject) => {
    const child = spawn(process.execPath, ['recover-host.mjs', h.baseUrl, host.deviceId], { cwd: process.cwd(), stdio: 'pipe' });
    let output = '';
    child.stdout.on('data', chunk => { output += chunk; });
    child.stderr.on('data', chunk => { output += chunk; });
    child.on('error', reject);
    child.on('close', code => resolve({ code, output }));
    child.stdin.end(OPERATOR_SECRET);
  });
  for (let i = 0; i < 2; i++) {
    const result = await run();
    assert.equal(result.code, 0, result.output);
    assert.equal(result.output.includes(OPERATOR_SECRET), false);
  }
  assert.equal((await h.request('GET', '/v1/pairings', { token: host.token })).status, 401);
  assert.equal((await h.request('POST', `/v1/enrollments/${enrollment.body.enrollmentId}/claim`, {
    body: { admissionCode: enrollment.body.admissionCode, name: 'Late phone', platform: 'ios', publicKey: 'aa'.repeat(32) },
  })).status, 409);
  const pairs = await h.request('GET', '/v1/pairings', { token: client.token });
  assert.equal(pairs.status, 200);
  assert.deepEqual(pairs.body.pairings.map((p: { hostDeviceId: string }) => p.hostDeviceId), [other.body.deviceId]);
  assert.equal((await h.request('GET', '/v1/pairings', { token: other.body.deviceToken })).status, 200);
  assert.equal((await h.store.listPendingRelayRevocations(10)).length >= 2, true);
});
