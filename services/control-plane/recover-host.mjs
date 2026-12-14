#!/usr/bin/env node
// Run independently of the uninstalled host. The operator secret comes from stdin.

const [address, hostId, ...extra] = process.argv.slice(2);
try {
  if (!address || !/^dev_[0-9a-f]{32}$/.test(hostId ?? '') || extra.length) throw new Error('usage: node recover-host.mjs <control-plane-origin> <host-device-id> < <operator-secret-file>');
  const origin = new URL(address);
  if (origin.username || origin.password || origin.search || origin.hash || origin.pathname !== '/' ||
      (origin.protocol !== 'https:' && !(origin.protocol === 'http:' && ['127.0.0.1', 'localhost', '[::1]'].includes(origin.hostname)))) {
    throw new Error('use an HTTPS control-plane origin (HTTP is allowed only for loopback tests)');
  }
  let input = '';
  process.stdin.setEncoding('utf8');
  for await (const chunk of process.stdin) {
    input += chunk;
    if (input.length > 4096) throw new Error('invalid operator secret on stdin');
  }
  const secret = input.trim();
  if (!secret || /[\r\n]/.test(secret) || secret.length > 4096) throw new Error('invalid operator secret on stdin');
  const response = await fetch(new URL(`/v1/operator/hosts/${hostId}/revoke`, origin), {
    method: 'POST', headers: { authorization: `Bearer ${secret}`, 'content-type': 'application/json' },
    body: '{}', redirect: 'error', signal: AbortSignal.timeout(15000),
  });
  if (!response.ok) throw new Error(`recovery was not confirmed (HTTP ${response.status}); check the host ID, operator authorization and service, then retry`);
  const result = await response.json();
  if (result.deviceId !== hostId || result.revoked !== true) throw new Error('unexpected response; revocation was not confirmed');
  process.stdout.write(`Host ${hostId} revoked. Existing relay rooms are invalidated asynchronously.\n`);
} catch (error) {
  process.stderr.write(`${error instanceof Error ? error.message : 'recovery failed'}\n`);
  process.exitCode = 1;
}
