// Opt-in field fixture. Uses an empty directory, a private gateway, and a
// signed-in native CLI. Makes two short model requests.
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { randomBytes, randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { relative, resolve } from 'node:path';
import { homedir } from 'node:os';
import { setTimeout as sleep } from 'node:timers/promises';
import * as zlib from 'node:zlib';

const [agent, binary, scratch, launcher = 'mobile', storage = 'plain'] = process.argv.slice(2);
assert(['claude', 'codex'].includes(agent) && binary && scratch && ['mobile', 'desktop', 'overlord'].includes(launcher) &&
  (storage === 'plain' || (agent === 'codex' && storage === 'compressed')),
  'Usage: node scripts/verify-saved-chat-resume.mjs claude|codex /path/to/latch /path/to/scratch [mobile|desktop|overlord] [plain|compressed]');
const compressed = storage === 'compressed';
assert(!compressed || typeof zlib.zstdCompressSync === 'function', 'Compressed fixture requires Node with zstd support');
const root = realpathSync(mkdtempSync(resolve(scratch, 'saved-chat-')));
const cwd = resolve(root, 'work');
mkdirSync(cwd);
const env = { ...process.env, LATCH_HOME: resolve(root, 'latch') };
for (const key of ['LATCH_SESSION_ID', 'CLAUDECODE', 'OVERLORD_MISSION_ID', 'OVERLORD_OBJECTIVE_ID', 'OVERLORD_EXECUTION_REQUEST_ID']) {
  delete env[key];
}
execFileSync('git', ['init', '-q', cwd]);
const latch = resolve(binary);
const sessionIDs = new Set();
const tmux = ['-f', '/dev/null', '-L', 'latch-resume-fixture-' + process.pid];
const oldReply = 'LATCH_OLD_' + randomUUID().slice(0, 8);
const newReply = 'LATCH_NEW_' + randomUUID().slice(0, 8);
const tokenFile = resolve(root, 'token');
const readyFile = resolve(root, 'ready');
writeFileSync(tokenFile, randomBytes(32).toString('hex') + '\n', { mode: 0o600 });
let gateway;
let origin;
let token;

function local(...args) {
  return JSON.parse(execFileSync(latch, args, { env, cwd, encoding: 'utf8' }));
}

function launchGateway() {
  rmSync(readyFile, { force: true });
  gateway = spawn(latch, ['serve', '--bind', '127.0.0.1:0', '--token-file', tokenFile, '--ready-file', readyFile],
    { env, cwd, stdio: ['ignore', 'ignore', 'inherit'] });
}
async function awaitGateway() {
  await until(() => {
    if (gateway.exitCode !== null || gateway.signalCode !== null) {
      throw Error('Gateway exited before readiness: ' + (gateway.exitCode ?? gateway.signalCode));
    }
    return existsSync(readyFile);
  }, 'gateway readiness');
  const readiness = JSON.parse(readFileSync(readyFile));
  origin = readiness.gatewayUrl ?? readiness.url ?? ('http://' + readiness.bind);
  token = readFileSync(tokenFile, 'utf8').trim();
}
async function stopGateway() {
  if (!gateway || gateway.exitCode !== null || gateway.signalCode !== null) return;
  const stopped = new Promise(resolve => gateway.once('exit', resolve));
  gateway.kill('SIGINT');
  await stopped;
}
async function request(path, { body, status = 200, device = 'fixture-phone', grant = 'control' } = {}) {
  const headers = {
    Authorization: 'Bearer ' + token,
    'x-latch-device-grant': grant,
    'Content-Type': 'application/json'
  };
  if (device) headers['x-latch-device-id'] = device;
  const response = await fetch(origin + path, {
    method: body ? 'POST' : 'GET', headers, body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(15_000)
  });
  const result = await response.json();
  assert.equal(response.status, status, path + ' ' + (result.reason ?? ''));
  return result;
}
async function until(fn, label, seconds = 45) {
  const deadline = Date.now() + seconds * 1000;
  while (Date.now() < deadline) {
    const value = await fn();
    if (value) return value;
    await sleep(250);
  }
  throw Error('Timed out waiting for ' + label);
}
async function trustEmptyWorkspace(session) {
  const pane = 'fixture';
  const attachError = resolve(root, 'attach-error');
  const command = 'env LATCH_HOME=' + quote(env.LATCH_HOME) + ' ' + quote(latch) +
    ' attach ' + session + ' 2>' + quote(attachError);
  execFileSync('tmux', [
    ...tmux, 'new-session', '-d', '-s', pane, '-c', cwd, '-x', '100', '-y', '25', command,
    ';', 'set-option', '-w', 'remain-on-exit', 'on'
  ]);
  const screen = () => execFileSync('tmux', [...tmux, 'capture-pane', '-p', '-t', pane], { encoding: 'utf8' });
  const trustState = () => {
    const output = screen();
    if (output.includes("Claude Code didn't start because this folder isn't trusted.")) {
      throw Error('Claude Code rejected the scratch workspace trust confirmation.');
    }
    if (output.includes('Quick safety check') && output.includes('No, exit')) {
      return /❯\s*Yes, I trust this folder/.test(output) ? 'claude-confirm' : 'claude-select';
    }
    if (output.includes('Do you trust')) return 'codex';
    if (output.includes('Ask Codex') || output.includes('Claude Code v')) return 'ready';
    return null;
  };
  const press = (key) => execFileSync('tmux', [...tmux, 'send-keys', '-t', pane, key]);
  try {
    let trust = await until(trustState, 'native startup');
    for (let confirmation = 0; confirmation < 3 && trust !== 'ready'; confirmation++) {
      if (trust === 'claude-select') {
        press('Down');
        await until(() => trustState() === 'claude-confirm', 'selected scratch workspace trust', 5);
      }
      if (trust.startsWith('claude-')) {
        await sleep(250);
        assert.equal(trustState(), 'claude-confirm', 'Claude workspace trust selection changed before confirmation');
      }
      press('Enter');
      // Let the TUI repaint before treating another selection as a new prompt.
      await sleep(350);
      trust = await until(() => {
        const next = trustState();
        return next === 'ready' || (trust.startsWith('claude-') && next === 'claude-select') ? next : null;
      }, 'accepted scratch workspace');
    }
    assert.equal(trust, 'ready', 'The scratch workspace trust prompt kept reopening.');
  } catch (error) {
    if (existsSync(attachError)) console.error(readFileSync(attachError, 'utf8'));
    try {
      console.error(screen());
    } catch {}
    throw error;
  } finally {
    try { execFileSync('tmux', [...tmux, 'kill-server'], { stdio: 'ignore' }); } catch {}
  }
}
function quote(value) {
  return "'" + value.replaceAll("'", "'\"'\"'") + "'";
}
function connect(session) {
  const socket = new WebSocket(origin.replace('http:', 'ws:') + '/v2/sessions/' + session + '/conversation', 'latch.v2.' + token);
  let epoch;
  let writable;
  let state;
  const items = new Map();
  const operationResults = new Map();
  socket.addEventListener('message', event => {
    const frame = JSON.parse(event.data);
    if (frame.type === 'snapshot') {
      epoch = frame.operationEpoch;
      writable = frame.state?.sendMessage?.enabled;
      items.clear();
    }
    if (frame.type === 'operation_result') operationResults.set(frame.operationId, frame);
    if (frame.state) state = frame.state;
    if (frame.type === 'state_changed') writable = frame.state?.sendMessage?.enabled;
    for (const item of frame.items ?? []) items.set(item.id, item.kind);
    for (const id of frame.itemIds ?? []) items.delete(id);
  });
  return {
    async reply(marker) {
      try {
        await until(() => epoch && writable, 'writable Hub snapshot', 65);
      } catch (error) {
        const binding = existsSync(resolve(env.LATCH_HOME, 'sessions', session, 'conversation-source-binding.json'));
        console.error('Last Hub phase ' + (state?.phase ?? 'unknown') + '; native binding ' + binding);
        throw error;
      }
      const operationId = randomUUID();
      socket.send(JSON.stringify({ type: 'send_message', operationEpoch: epoch, operationId,
        text: 'Reply with exactly ' + marker + ' and do not use any tools.' }));
      const operation = await until(() => operationResults.get(operationId), 'Hub operation result');
      assert.ok(['accepted', 'queued'].includes(operation.status), operation.reason ?? operation.status);
      await until(() => this.sawReply(marker), 'Hub assistant response ' + marker, 70);
    },
    sawReply(marker) {
      return this.sawMessage('assistant', marker);
    },
    sawMessage(role, text) {
      return [...items.values()].some(item => item.type === 'message' && item.role === role && item.text.includes(text));
    },
    close() { socket.close(); }
  };
}

try {
  if (agent === 'codex') {
    const auth = resolve(env.CODEX_HOME ?? resolve(homedir(), '.codex'), 'auth.json');
    env.CODEX_HOME = resolve(root, 'codex');
    mkdirSync(env.CODEX_HOME, { mode: 0o700 });
    if (existsSync(auth)) {
      writeFileSync(resolve(env.CODEX_HOME, 'auth.json'), readFileSync(auth), { mode: 0o600 });
    }
  }
  launchGateway();
  await awaitGateway();
  console.error('Gateway started for ' + agent);
  let chatId = randomUUID();
  const catalog = '/v2/saved-chats';
  const original = launcher === 'mobile'
    ? (await request('/v2/sessions', { body: { requestId: chatId, cwd, agent } })).session.id
    : JSON.parse(execFileSync(latch, ['create', '--manifest-file', '-', '--json'], {
        env, cwd, encoding: 'utf8',
        input: JSON.stringify({
          format_version: 1,
          launch: { argv: [agent], cwd, agent, size: { cols: 80, rows: 24 } },
          display: { source: { kind: launcher, external_run_id: randomUUID() } }
        })
      })).session.id;
  sessionIDs.add(original);
  await trustEmptyWorkspace(original);
  const first = connect(original);
  try {
    await first.reply(oldReply);
  } finally { first.close(); }
  console.error('Original response observed through the Hub');
  const observationPath = resolve(env.LATCH_HOME, 'saved-chats', 'observations', original + '.json');
  const originalBinding = await until(() => {
    return existsSync(observationPath) && JSON.parse(readFileSync(observationPath)).Bound;
  }, 'original native ID');
  const expectedTarget = { nativeId: originalBinding.native_id, cwd, agent };
  assert.deepEqual((await request(catalog)).chats, []);
  if (launcher === 'mobile') {
    const activePath = '/v2/saved-chats/' + chatId + '/resume';
    const originalState = await request(activePath);
    assert.deepEqual(originalState.target, expectedTarget);
    assert.equal(originalState.canResume, false);
    assert.deepEqual(await request(activePath, { device: 'another-phone' }), originalState);
    await request(activePath, { body: { requestId: randomUUID() }, status: 409 });
  }
  await request('/v2/sessions/' + original + '/stop', { body: {} });
  execFileSync(latch, ['remove', original], { env, cwd });
  await stopGateway();
  launchGateway();
  await awaitGateway();
  console.error('Closed terminal removed and gateway restarted');
  const [saved] = (await request(catalog)).chats;
  if (launcher === 'mobile') assert.equal(saved.chatId, chatId);
  chatId = saved.chatId;
  const path = '/v2/saved-chats/' + chatId + '/resume';
  await request(path, { grant: 'interact', status: 403 });
  await request(path, { device: null, status: 404 });
  await request(path, { body: { requestId: randomUUID() }, device: 'another-phone', grant: 'interact', status: 403 });
  const ended = await request(path);
  assert.equal(ended.canResume, true, ended.reason);
  assert.deepEqual(ended.target, expectedTarget);
  assert.equal(saved.sessionId, original);
  assert.equal(saved.canResume, true);
  assert.equal(saved.nativeId, undefined);
  assert.deepEqual(local('saved-chats', '--json').chats, [saved]);
  assert.deepEqual((await request(catalog, { device: 'another-phone' })).chats, [saved]);
  await request(catalog, { grant: 'interact', status: 403 });
  await request(catalog, { device: null, status: 404 });
  // Rename only the freshly created fixture's transcript. Restore it even
  // if the assertion fails, so the host's native store stays consistent.
  const history = originalBinding.history;
  const archive = history + '.zst';
  const compressFixtureHistory = () => {
    const bytes = zlib.zstdCompressSync(readFileSync(history));
    writeFileSync(archive, bytes, { flag: 'wx', mode: 0o600 });
    rmSync(history);
    return bytes;
  };
  if (compressed) {
    const fixturePath = relative(realpathSync(env.CODEX_HOME), realpathSync(history));
    assert.ok(fixturePath.startsWith('sessions/'),
      'Compress only a rollout inside the fixture Codex home');
  }
  const hiddenHistory = history + '.fixture-hidden';
  renameSync(history, hiddenHistory);
  try {
    assert.equal((await request(path)).canResume, false);
    assert.equal((await request(catalog)).chats[0].canResume, false);
    await request(path, { body: { requestId: randomUUID() }, status: 409 });
  } finally {
    renameSync(hiddenHistory, history);
  }
  if (compressed) {
    const bytes = compressFixtureHistory();
    assert.equal((await request(path)).canResume, true, 'Compressed history should be eligible');
    assert.equal(existsSync(history), false, 'Latch preflight must leave history compressed');
    assert.deepEqual(readFileSync(archive), bytes, 'Latch preflight must leave the archive unchanged');
  }
  const workMoved = cwd + '-moved';
  renameSync(cwd, workMoved);
  assert.equal((await request(path)).canResume, false);
  mkdirSync(cwd);
  assert.equal((await request(path)).canResume, true, 'A recreated directory at the original path can resume');
  const operation = randomUUID();
  const replies = await Promise.all([
    request(path, { body: { requestId: operation }, device: 'another-phone' }),
    request(path, { body: { requestId: operation }, device: 'another-phone' })
  ]);
  const resumed = replies[0].session.id;
  sessionIDs.add(resumed);
  console.error('Replacement terminal opened for ' + storage + ' history');
  assert.equal(replies[1].session.id, resumed);
  assert.notEqual(resumed, original);
  assert.deepEqual(replies.map(reply => reply.reused).sort(), [false, true]);
  assert.deepEqual((await request(catalog)).chats, []);
  const replacement = local('list', '--json').sessions.find(session => session.id === resumed);
  assert.equal(replacement.source.kind, launcher === 'mobile' ? 'mobile' : 'saved-chat-resume');
  assert.equal(replacement.source.externalRunId, operation);
  await request(path, { body: { requestId: randomUUID() }, status: 409 });
  const resumedState = await until(async () => {
    const state = await request(path);
    return state.sessionId === resumed && state.verified && state;
  }, 'resumed native ID');
  assert.deepEqual(resumedState.target, expectedTarget);
  console.error('Replacement terminal verified the original native ID');
  const replay = local('resume', chatId, '--request-id', operation, '--json');
  assert.equal(replay.session.id, resumed);
  assert.equal(replay.reused, true);
  const resumedBinding = JSON.parse(readFileSync(resolve(env.LATCH_HOME, 'saved-chats', 'observations', resumed + '.json'))).Bound;
  const nativeHistory = compressed ? {
    reportedOriginalPath: resumedBinding.history === history,
    reportedArchivePath: resumedBinding.history === archive,
    plainBeforeFollowUp: existsSync(history),
    archiveBeforeFollowUp: existsSync(archive)
  } : undefined;
  const next = connect(resumed);
  try {
    await until(() => next.sawReply(oldReply), 'restored Hub assistant message');
    if (agent === 'codex') {
      await until(() => next.sawMessage('user', oldReply), 'restored Hub user message');
    }
    await next.reply(newReply);
  } finally { next.close(); }
  if (nativeHistory) {
    nativeHistory.plainAfterFollowUp = existsSync(history);
    nativeHistory.archiveAfterFollowUp = existsSync(archive);
  }
  // Launch from the CLI after removing a second generation, then recover
  // the same operation over a different control-grant pairing.
  await request('/v2/sessions/' + resumed + '/stop', { body: {} });
  execFileSync(latch, ['remove', resumed], { env, cwd });
  if (compressed) compressFixtureHistory();
  assert.equal(local('saved-chats', '--json').chats[0].sessionId, resumed);
  const localOperation = randomUUID();
  const restored = local('resume', chatId, '--request-id', localOperation, '--json');
  assert.equal(restored.reused, false);
  sessionIDs.add(restored.session.id);
  assert.notEqual(restored.session.id, resumed);
  const remoteReplay = await request(path, { body: { requestId: localOperation }, device: 'another-phone' });
  assert.equal(remoteReplay.session.id, restored.session.id);
  assert.equal(remoteReplay.reused, true);
  assert.deepEqual((await request(path)).target, expectedTarget);
  const display = execFileSync(agent === 'claude' ? 'claude' : 'codex', ['--version'], { encoding: 'utf8', env });
  const version = display.match(/\b\d+\.\d+\.\d+\b/)[0];
  console.log(JSON.stringify({
    fixtureVersion: 1, kind: 'saved-chat-resume', adapter: agent, version, launcher, storage, nativeHistory,
    original: { terminal: 'original-terminal', nativeId: 'native-id', hubMessages: ['original-assistant'] },
    resumed: { terminal: 'resumed-terminal', nativeId: 'native-id', hubMessages: ['original-assistant', 'follow-up-assistant'] },
    gatewayRestarted: true, directoryRecreated: true, resumedBySecondPairing: true, followUp: 'follow-up-assistant'
  }, null, 2));
} finally {
  await stopGateway();
  try {
    for (const session of local('list', '--json').sessions) sessionIDs.add(session.id);
  } catch {}
  for (const session of sessionIDs) {
    try { execFileSync(latch, ['stop', session, '--force'], { env, cwd, stdio: 'ignore' }); } catch {}
  }
  rmSync(root, { recursive: true, force: true });
}
