import { expect, mock, test } from 'claude-code/testing'
import type { On } from 'claude-code'

import { BRIDGE_VERSION } from './config'

type Run = { action: string; record: Record<string, unknown> | undefined }

/**
 * Stands for Latch beneath the module: answers its `latch` runs from memory
 * and keeps what each carried. `queued` is what the next `take` hands over.
 */
function latchHost(on: On, queued: unknown[] = [], version = '2.1.292') {
  const runs: Run[] = []

  on('process.run', (_$, e) => {
    const action = String(e.argv[2])
    const stdin = e.init?.stdin ?? ''
    runs.push({ action, record: stdin === '' ? undefined : JSON.parse(stdin) })

    const stdout =
      action === 'take' ? JSON.stringify(queued.splice(0)) : JSON.stringify({ inbox: '/inbox' })

    return {
      value: { exitCode: 0, stdout, stderr: '', isStdoutTruncated: false, isStderrTruncated: false },
    }
  })
  on('fs.list', () => ({
    value: queued.map((_, index) => ({
      name: `${index}.json`,
      kind: 'file' as const,
      size: 1,
      mtimeMs: 0,
      isLink: false,
    })),
  }))
  on('session.version', () => ({ value: { version, builtAt: '' } }))
  on('session.model', () => ({ value: 'claude-test' }))
  on('command.list', () => ({
    value: [
      { name: 'compact', description: 'Compacts the conversation.', source: 'builtin' as const },
    ],
  }))
  on('session.start', (_$, e) => ({ cwd: e.cwd }))
  on('classic.PermissionRequest', () => ({}))
  on('turn.start', (_$, e) => ({ turnId: e.turnId }))
  on('turn.complete', (_$, e) => ({ text: e.answer }))

  const events = () => runs.filter(run => run.action !== 'take').map(run => run.record)

  return { runs, events }
}

const START = { cwd: '/work', surface: 'terminal', isInteractive: true } as const
const DONE = { answer: 'ok', durationMs: 1200, isAborted: false, reason: 'answer' } as const

test('outside a Latch session the bridge runs nothing', async ($, on) => {
  mock.env(on, {})
  const latch = latchHost(on)

  await $.session.start(START)
  await $.turn.start({ text: 'hi', turnId: 't1' })
  await $.turn.complete({ ...DONE, turnId: 't1' })

  expect(latch.runs).toEqual([])
})

test('it greets Latch and reports the main loop turn boundaries', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  mock.clock(on)
  const latch = latchHost(on)

  await $.session.start(START)
  await $.turn.start({ text: 'hi', turnId: 't1' })
  await $.turn.complete({ ...DONE, turnId: 'sub', agentId: 'agent-1' })
  await $.turn.complete({ ...DONE, turnId: 't1', reason: 'aborted', isAborted: true })

  expect(latch.events()).toEqual([
    expect.objectContaining({
      bridge_version: BRIDGE_VERSION,
      claude_version: '2.1.292',
      model: 'claude-test',
      commands: [{ name: 'compact', description: 'Compacts the conversation.', source: 'builtin' }],
    }),
    {
      bridge_event: 'turn.start',
      bridge_version: BRIDGE_VERSION,
      timestamp: '1970-01-01T00:00:00.000Z',
      turn_id: 't1',
    },
    {
      bridge_event: 'turn.complete',
      bridge_version: BRIDGE_VERSION,
      timestamp: '1970-01-01T00:00:00.000Z',
      turn_id: 't1',
      reason: 'aborted',
      duration_ms: 1200,
    },
  ])
})

test('a queued prompt is submitted as the person and acknowledged', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  const clock = mock.clock(on)
  const latch = latchHost(on, [{ id: 'cmd-1', kind: 'submit_prompt', text: 'run the tests' }])
  const entered: unknown[] = []

  on('prompt.submit', (_$, e) => {
    entered.push({ text: e.text, origin: e.origin })

    return { text: e.text, origin: e.origin }
  })

  await $.session.start(START)
  await clock.advance(500)

  // Submitted as the person's own words, so the model reads it unframed.
  expect(entered).toEqual([
    {
      text: 'run the tests',
      origin: { kind: 'plugin', name: 'latch-conversation-bridge', asUser: true },
    },
  ])
  expect(latch.events().at(-1)).toEqual({
    bridge_event: 'command.result',
    bridge_version: BRIDGE_VERSION,
    timestamp: '1970-01-01T00:00:00.500Z',
    command_id: 'cmd-1',
    outcome: 'accepted',
  })
})

/** A Latch session with a turn running, and every prompt that entered it. */
async function busySession($: any, on: On, version = '2.1.346') {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  const clock = mock.clock(on)
  const queued: unknown[] = []
  const latch = latchHost(on, queued, version)
  const entered: string[] = []
  on('prompt.submit', (_$, e) => {
    entered.push(e.text)

    return { text: e.text, origin: e.origin }
  })
  await $.session.start(START)
  await $.turn.start({ text: 'hi', turnId: 't1' })
  let count = 0
  const command = async (fields: Record<string, unknown>) => {
    const id = `cmd-${++count}`
    queued.push({ id, ...fields })
    await clock.advance(500)
    const result = latch.events().find(event => event?.command_id === id)

    return { outcome: result?.outcome, detail: result?.detail }
  }

  return { clock, latch, entered, command }
}

test('a message sent mid-turn is held, can be withdrawn, and goes out when the turn ends', async ($, on) => {
  const { clock, entered, command } = await busySession($, on)

  for (const id of ['a', 'b', 'c']) {
    expect((await command({ kind: 'submit_prompt', prompt_id: id, text: id })).outcome).toEqual('queued')
  }
  // A subagent's turn neither replaces nor ends the one the messages wait for.
  await $.turn.start({ text: 'sub', turnId: 's1', agentId: 'agent-1' })
  await $.turn.complete({ ...DONE, turnId: 's1', agentId: 'agent-1' })
  await clock.advance(5000)
  expect(entered).toEqual([])

  expect((await command({ kind: 'withdraw_prompt', prompt_id: 'a' })).outcome).toEqual('accepted')
  expect((await command({ kind: 'withdraw_prompt', prompt_id: 'a' })).outcome).toEqual('refused')

  await $.turn.complete({ ...DONE, turnId: 't1' })
  await clock.advance(500)
  expect(entered).toEqual(['b'])
  await $.turn.start({ text: 'b', turnId: 't2' })
  await clock.advance(5000)
  expect(entered).toEqual(['b'])
  await $.turn.complete({ ...DONE, turnId: 't2' })
  await clock.advance(500)
  expect(entered).toEqual(['b', 'c'])
})

test('a completed handoff leaves the next held message eligible when idle', async ($, on) => {
  const { clock, entered, command } = await busySession($, on)
  await command({ kind: 'submit_prompt', prompt_id: 'a', text: 'a' })
  await command({ kind: 'submit_prompt', prompt_id: 'b', text: 'b' })
  await $.turn.complete({ ...DONE, turnId: 't1' })
  await clock.advance(2500)
  expect(entered).toEqual(['a', 'b'])
})

test('a withdrawal wins after Stop while the queue waits for renewed input', async ($, on) => {
  const { clock, entered, command } = await busySession($, on)
  await command({ kind: 'submit_prompt', prompt_id: 'a', text: 'a', queue_lifecycle: true })
  await command({ kind: 'submit_prompt', prompt_id: 'b', text: 'b', queue_lifecycle: true })
  await $.turn.complete({ ...DONE, turnId: 'stale' })
  await clock.advance(500)
  expect(entered).toEqual([])

  await $.turn.complete({ ...DONE, turnId: 't1', reason: 'aborted', isAborted: true })
  expect((await command({ kind: 'withdraw_prompt', prompt_id: 'a' })).outcome).toEqual('accepted')
  await clock.advance(2500)
  expect(entered).toEqual([])

  await $.turn.start({ text: 'resume from the terminal', turnId: 't2' })
  await clock.advance(500)
  expect(entered).toEqual([])
  await $.turn.complete({ ...DONE, turnId: 't2' })
  await clock.advance(500)
  expect(entered).toEqual(['b'])
  expect((await command({ kind: 'withdraw_prompt', prompt_id: 'b' })).outcome).toEqual('refused')
})

test('a delayed drop updates only the claimed ID and does not replay its text', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  const clock = mock.clock(on)
  const commands: unknown[] = []
  const latch = latchHost(on, commands)
  const entered: string[] = []
  let finishDrop: () => void = () => undefined
  const dropGate = new Promise<void>(resolve => { finishDrop = resolve })
  on('prompt.submit', async (_$, e) => {
    entered.push(e.text)
    if (entered.length === 1) {
      await dropGate
      return { drop: 'synthetic drop' }
    }
    return { text: e.text, origin: e.origin }
  })
  await $.session.start(START)
  await $.turn.start({ text: 'hi', turnId: 't1' })
  for (const id of ['a', 'b']) {
    commands.push({
      id, kind: 'submit_prompt', prompt_id: id, text: 'same', queue_lifecycle: true,
    })
  }
  await clock.advance(500)
  await $.turn.complete({ ...DONE, turnId: 't1' })
  await clock.advance(3000)
  expect(entered).toEqual(['same'])
  finishDrop()
  await clock.advance(2000)
  expect(entered).toEqual(['same', 'same'])
  const phases = (id: string) => latch.events()
    .filter(event => event?.bridge_event === 'queue.update' && event.prompt_id === id)
    .map(event => event?.phase)
  expect(phases('a')).toEqual(['held', 'handoff_pending', 'uncertain', 'refused'])
  expect(phases('b')).toEqual(['held', 'handoff_pending', 'uncertain'])
})

test('steering enters the running turn at once, and only the turn named', async ($, on) => {
  const { latch, entered, command } = await busySession($, on)
  expect(latch.events()[0]?.capabilities).toContain('steer_prompt')
  await command({ kind: 'submit_prompt', prompt_id: 'a', text: 'a' })
  await command({ kind: 'submit_prompt', prompt_id: 'b', text: 'b' })

  const steer = (turn_id: string, prompt_id?: string) =>
    command({ kind: 'steer_prompt', turn_id, prompt_id, text: 'new words' })
  expect((await steer('t0', 'b')).outcome).toEqual('refused')
  expect(entered).toEqual([])
  expect((await steer('t1', 'b')).outcome).toEqual('accepted')
  expect((await steer('t1', 'b')).outcome).toEqual('refused')
  expect((await steer('t1')).outcome).toEqual('accepted')
  expect(entered).toEqual(['b', 'new words'])
})

test('an engine that cannot steer does not offer it', async ($, on) => {
  const { latch } = await busySession($, on, '2.1.332')
  expect(latch.events()[0]?.capabilities).toContain('withdraw_prompt')
  expect(latch.events()[0]?.capabilities).not.toContain('steer_prompt')
})

test('stopping with no running turn is refused, and a running one is aborted', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  const clock = mock.clock(on)
  const queued: unknown[] = [{ id: 'cmd-1', kind: 'abort_turn' }]
  const latch = latchHost(on, queued)
  const aborted: string[] = []

  on('turn.abort', (_$, e) => {
    aborted.push(e.turnId)

    return { value: undefined }
  })

  await $.session.start(START)
  await clock.advance(500)
  expect(latch.events().at(-1)).toEqual(
    expect.objectContaining({ command_id: 'cmd-1', outcome: 'refused', detail: 'no turn is running' }),
  )

  await $.turn.start({ text: 'hi', turnId: 't7' })
  queued.push({ id: 'cmd-2', kind: 'abort_turn' }, { id: 'cmd-3', kind: 'reticulate' })
  await clock.advance(500)

  expect(aborted).toEqual(['t7'])
  expect(latch.events().slice(-2)).toEqual([
    expect.objectContaining({ command_id: 'cmd-2', outcome: 'accepted' }),
    expect.objectContaining({ command_id: 'cmd-3', outcome: 'refused' }),
  ])
})

test('a turn Latch stopped says who asked, and the next stop does not', async ($, on) => {
  on('turn.abort', () => ({ value: undefined }))
  const { latch, command } = await busySession($, on)
  const closes = () => latch.events().filter(event => event?.bridge_event === 'turn.complete')
  const stopped = { ...DONE, reason: 'aborted', isAborted: true } as const

  await command({ kind: 'abort_turn', requester: 'phone' })
  await $.turn.complete({ ...stopped, turnId: 't1' })
  expect(closes().at(-1)).toEqual(expect.objectContaining({ turn_id: 't1', stopped_by: 'phone' }))

  await $.turn.start({ text: 'again', turnId: 't2' })
  await $.turn.complete({ ...stopped, turnId: 't2' })
  expect(closes().at(-1)?.stopped_by).toEqual(undefined)

  // Finished on its own before the abort reached it: nobody stopped it.
  await $.turn.start({ text: 'again', turnId: 't3' })
  await command({ kind: 'abort_turn', requester: 'phone' })
  await $.turn.complete({ ...DONE, turnId: 't3' })
  expect(closes().at(-1)?.stopped_by).toEqual(undefined)
})

/**
 * A running turn whose Bash call ends as the engine ends one it moved to the
 * background, with the tasks `TaskStop` was asked to end.
 */
async function leftCommand($: any, on: On, stop: () => any) {
  let started: (finish: (flags: Record<string, unknown>) => void) => void
  const running = new Promise<(flags: Record<string, unknown>) => void>(resolve => {
    started = resolve
  })
  const stopped: unknown[] = []
  on('turn.abort', () => ({ value: undefined }))
  on('tool.call', { tool: 'Bash' }, () =>
    new Promise<any>(resolve => {
      started(flags => resolve({ result: { stdout: '', stderr: '', interrupted: false, backgroundTaskId: 'b1', ...flags } }))
    }))
  on('tool.call', { tool: 'TaskStop' }, (_$, e) => {
    stopped.push(e.task_id)

    return stop()
  })
  const session = await busySession($, on)
  const call = $.tool.call({ tool: 'Bash', command: 'sleep 30', tool_use_id: 'toolu_1' })
  const left = () => session.latch.events().filter(event => event?.bridge_event === 'command.left_running')

  const finish = async (flags: Record<string, unknown>) => {
    const end = await running
    end(flags)
    await call
  }

  return { ...session, stopped, left, finish }
}

const TASK_STOPPED = { result: { message: 'stopped', task_id: 'b1', task_type: 'local_bash' } }
const ABORTED = { ...DONE, turnId: 't1', reason: 'aborted', isAborted: true } as const

test('a command a Latch stop moved to the background is ended once the turn closes', async ($, on) => {
  const { clock, command, stopped, left, finish } = await leftCommand($, on, () => TASK_STOPPED)

  await command({ kind: 'abort_turn', requester: 'phone' })
  await finish({ backgroundedByTurnAbort: true })
  // The engine refuses a tool call while the stopped turn is still closing.
  await clock.advance(500)
  expect(stopped).toEqual([])

  await $.turn.complete(ABORTED)
  await clock.advance(500)
  expect(stopped).toEqual(['b1'])

  await clock.advance(6000)
  expect(stopped).toEqual(['b1'])
  expect(left()).toEqual([])
})

test('a left command that cannot be ended is reported running', async ($, on) => {
  const { clock, command, left, finish } = await leftCommand($, on, () => ({ deny: 'not allowed' }))

  await command({ kind: 'abort_turn' })
  await finish({ backgroundedByTurnAbort: true })
  await $.turn.complete(ABORTED)
  await clock.advance(500)

  expect(left()).toEqual([expect.objectContaining({ task_id: 'b1', turn_id: 't1' })])
})

test('a left command whose ending never answers is reported running', async ($, on) => {
  const { clock, command, left, finish } = await leftCommand($, on, () => new Promise(() => undefined))

  await command({ kind: 'abort_turn' })
  await finish({ backgroundedByTurnAbort: true })
  await $.turn.complete(ABORTED)
  await clock.advance(500)
  expect(left()).toEqual([])
  await clock.advance(5000)

  expect(left().length).toEqual(1)
})

test('a command the person put in the background outlives a Latch stop', async ($, on) => {
  const { clock, command, stopped, left, finish } = await leftCommand($, on, () => TASK_STOPPED)

  await finish({ backgroundedByUser: true })
  await command({ kind: 'abort_turn' })
  await $.turn.complete(ABORTED)
  await clock.advance(1000)

  expect(stopped).toEqual([])
  expect(left()).toEqual([])
})

test('a command another plugin stopped is not Latch\'s to end', async ($, on) => {
  const { clock, stopped, finish } = await leftCommand($, on, () => TASK_STOPPED)

  await finish({ backgroundedByTurnAbort: true })
  await $.turn.complete(ABORTED)
  await clock.advance(1000)

  expect(stopped).toEqual([])
})

const QUESTION = {
  question: 'Which color?',
  header: 'Color',
  options: [
    { label: 'Red', description: 'Warm.' },
    { label: 'Blue', description: 'Cool.' },
  ],
  multiSelect: false,
}

test('a pending question prevents release while the main turn closes', async ($, on) => {
  on('tool.call', { tool: 'AskUserQuestion' }, (_$, _e, next) =>
    new Promise((_resolve, reject) => {
      next.signal.addEventListener('abort', () => reject(new Error('abandoned')))
    }),
  )
  const { clock, entered, command } = await busySession($, on)
  const question = $.tool.call({ tool: 'AskUserQuestion', tool_use_id: 'toolu_q', questions: [QUESTION] })
  await command({ kind: 'submit_prompt', prompt_id: 'a', text: 'a', queue_lifecycle: true })
  expect((await command({ kind: 'steer_prompt', prompt_id: 'a', turn_id: 't1' })).outcome).toEqual('refused')
  await $.turn.complete({ ...DONE, turnId: 't1' })
  await clock.advance(1000)
  expect(entered).toEqual([])
  expect((await command({
    kind: 'answer_question', tool_use_id: 'toolu_q', answers: { 'Which color?': 'Red' },
  })).outcome).toEqual('accepted')
  await question
  await clock.advance(500)
  expect(entered).toEqual(['a'])
})

test('an answer from Latch settles the open question and ends the dialog', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  const clock = mock.clock(on)
  const queued: unknown[] = []
  const latch = latchHost(on, queued)
  let isDialogAbandoned = false

  // The terminal's dialog: open until someone answers, here nobody does.
  on('tool.call', { tool: 'AskUserQuestion' }, (_$, _e, next) =>
    new Promise((_resolve, reject) => {
      next.signal.addEventListener('abort', () => {
        isDialogAbandoned = true
        reject(new Error('abandoned'))
      })
    }),
  )

  await $.session.start(START)
  const call = $.tool.call({ tool: 'AskUserQuestion', tool_use_id: 'toolu_q', questions: [QUESTION] })

  queued.push(
    { id: 'cmd-1', kind: 'answer_question', tool_use_id: 'toolu_other', answers: { 'Which color?': 'Red' } },
    { id: 'cmd-2', kind: 'answer_question', tool_use_id: 'toolu_q', answers: { 'Which size?': 'Big' } },
    { id: 'cmd-3', kind: 'answer_question', tool_use_id: 'toolu_q', answers: { 'Which color?': 'Chartreuse' } },
  )
  await clock.advance(500)

  expect((await call).result).toEqual(
    expect.objectContaining({ answers: { 'Which color?': 'Chartreuse' } }),
  )
  expect(isDialogAbandoned).toBe(true)
  expect(latch.events().slice(1)).toEqual([
    expect.objectContaining({
      bridge_event: 'question.open',
      tool_use_id: 'toolu_q',
      questions: [
        {
          question: 'Which color?',
          header: 'Color',
          multi_select: false,
          options: [
            { label: 'Red', description: 'Warm.' },
            { label: 'Blue', description: 'Cool.' },
          ],
        },
      ],
    }),
    expect.objectContaining({ command_id: 'cmd-1', outcome: 'refused', detail: 'the question is no longer open' }),
    expect.objectContaining({ command_id: 'cmd-2', outcome: 'refused' }),
    expect.objectContaining({ command_id: 'cmd-3', outcome: 'accepted' }),
    expect.objectContaining({ bridge_event: 'question.closed', tool_use_id: 'toolu_q', answered_by: 'latch' }),
  ])
})

test('an answer at the terminal still settles the question', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  const clock = mock.clock(on)
  const queued: unknown[] = []
  const latch = latchHost(on, queued)

  on('tool.call', { tool: 'AskUserQuestion' }, (_$, e) => ({
    result: { questions: e.questions, answers: { 'Which color?': 'Blue' } },
  }))

  await $.session.start(START)
  const answered = await $.tool.call({
    tool: 'AskUserQuestion',
    tool_use_id: 'toolu_q',
    questions: [QUESTION],
  })

  expect(answered.result).toEqual(expect.objectContaining({ answers: { 'Which color?': 'Blue' } }))
  expect(latch.events().at(-1)).toEqual(
    expect.objectContaining({ bridge_event: 'question.closed', answered_by: 'terminal' }),
  )

  queued.push({ id: 'late', kind: 'answer_question', tool_use_id: 'toolu_q', answers: { 'Which color?': 'Red' } })
  await clock.advance(500)
  expect(latch.events().at(-1)).toEqual(
    expect.objectContaining({ command_id: 'late', outcome: 'refused' }),
  )
})

const BASH = { tool: 'Bash', command: 'touch marker', description: 'Create the marker file' } as const
const DIALOG = { tool_name: 'Bash', tool_input: { command: 'touch marker', description: 'Create the marker file' } }

test('a permission the person allows in Latch is re-run and the dialog is abandoned', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  const clock = mock.clock(on)
  const queued: unknown[] = []
  const latch = latchHost(on, queued)
  const calls: { id: string | undefined; command: string }[] = []
  let isDialogAbandoned = false

  on('tool.check', () => ({ decision: 'ask', reason: 'needs the person' }))
  on('tool.call', { tool: 'Bash' }, (_$, e, next) => {
    calls.push({ id: e.tool_use_id, command: e.command })

    if (calls.length === 1) {
      // The engine's dialog: open until it is abandoned.
      return new Promise((_resolve, reject) => {
        next.signal.addEventListener('abort', () => {
          isDialogAbandoned = true
          reject(new Error('abandoned'))
        })
      }) as never
    }

    return { result: { stdout: 'ran', stderr: '', interrupted: false } }
  })

  await $.session.start(START)
  const call = $.tool.call({ ...BASH, tool_use_id: 'toolu_bash' })
  await clock.advance(1)
  // The hook is held for the phone until the call ends or Latch answers.
  void $.classic.PermissionRequest(DIALOG)
  await clock.advance(1)

  queued.push(
    { id: 'cmd-1', kind: 'answer_permission', tool_use_id: 'toolu_other', decision: 'allow' },
    { id: 'cmd-2', kind: 'answer_permission', tool_use_id: 'toolu_bash', decision: 'maybe' },
    { id: 'cmd-3', kind: 'answer_permission', tool_use_id: 'toolu_bash', decision: 'allow' },
  )
  await clock.advance(500)

  expect((await call).result).toEqual({ stdout: 'ran', stderr: '', interrupted: false })
  expect(calls.map(made => made.command)).toEqual(['touch marker', 'touch marker'])
  expect(calls[0]?.id).not.toBe(calls[1]?.id)
  expect(isDialogAbandoned).toBe(true)
  // The approval is the re-run's alone: the model's own next identical call
  // is the engine's to decide.
  expect(await $.tool.check({ tool: 'Bash', input: { command: 'touch marker' } })).toEqual(
    expect.objectContaining({ decision: 'ask' }),
  )
  expect(latch.events().slice(1)).toEqual([
    expect.objectContaining({
      bridge_event: 'permission.open',
      tool_use_id: 'toolu_bash',
      tool: 'Bash',
      input: { command: 'touch marker', description: 'Create the marker file' },
    }),
    expect.objectContaining({ command_id: 'cmd-1', outcome: 'refused' }),
    expect.objectContaining({ command_id: 'cmd-2', outcome: 'refused' }),
    expect.objectContaining({ command_id: 'cmd-3', outcome: 'accepted' }),
    expect.objectContaining({
      bridge_event: 'permission.closed',
      tool_use_id: 'toolu_bash',
      answered_by: 'latch',
      decision: 'allow',
    }),
  ])
})

test('a deny from Latch ends the call while the dialog is still open', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  const clock = mock.clock(on)
  const queued: unknown[] = []
  const latch = latchHost(on, queued)
  const calls: string[] = []

  on('tool.call', { tool: 'Bash' }, (_$, e, next) => {
    calls.push(e.command)

    return new Promise((_resolve, reject) => {
      next.signal.addEventListener('abort', () => reject(new Error('abandoned')))
    }) as never
  })

  await $.session.start(START)
  const call = $.tool.call({ ...BASH, tool_use_id: 'toolu_bash' })
  await clock.advance(1)
  // The hook is held for the phone until the call ends or Latch answers.
  void $.classic.PermissionRequest(DIALOG)
  await clock.advance(1)
  queued.push({ id: 'cmd-1', kind: 'answer_permission', tool_use_id: 'toolu_bash', decision: 'deny' })
  await clock.advance(500)

  expect((await call).deny).toBe('The person denied this call in Latch.')
  expect(calls).toEqual(['touch marker'])
  expect(latch.events().slice(1)).toEqual([
    expect.objectContaining({ bridge_event: 'permission.open', tool_use_id: 'toolu_bash' }),
    expect.objectContaining({ command_id: 'cmd-1', outcome: 'accepted' }),
    expect.objectContaining({ bridge_event: 'permission.closed', answered_by: 'latch', decision: 'deny' }),
  ])
})

test('an answer at the terminal still settles the permission, and a late one is refused', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  const clock = mock.clock(on)
  const queued: unknown[] = []
  const latch = latchHost(on, queued)
  let release: ((value: unknown) => void) | undefined

  on('tool.call', { tool: 'Bash' }, () =>
    new Promise(resolve => {
      release = resolve
    }) as never,
  )

  await $.session.start(START)
  const call = $.tool.call({ ...BASH, tool_use_id: 'toolu_bash' })
  await clock.advance(1)
  // The hook is held for the phone until the call ends or Latch answers.
  void $.classic.PermissionRequest(DIALOG)
  await clock.advance(1)
  release?.({ result: { stdout: 'ran', stderr: '', interrupted: false } })

  expect((await call).result).toEqual({ stdout: 'ran', stderr: '', interrupted: false })
  expect(latch.events().at(-1)).toEqual(
    expect.objectContaining({ bridge_event: 'permission.closed', answered_by: 'terminal' }),
  )

  queued.push({ id: 'late', kind: 'answer_permission', tool_use_id: 'toolu_bash', decision: 'allow' })
  await clock.advance(500)
  expect(latch.events().at(-1)).toEqual(
    expect.objectContaining({ command_id: 'late', outcome: 'refused' }),
  )
})

test('a call that opens no dialog, and a dialog for no call of the model, announce nothing', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  mock.clock(on)
  const latch = latchHost(on)

  on('tool.call', { tool: 'Bash' }, () => ({ result: { stdout: 'ran', stderr: '', interrupted: false } }))

  await $.session.start(START)
  await $.tool.call({ ...BASH, tool_use_id: 'toolu_bash' })
  await $.classic.PermissionRequest({ tool_name: 'Bash', tool_input: { command: 'rm -rf build' } })

  expect(latch.events().slice(1)).toEqual([])
})

test('a parallel batch announces every dialog under its own call id, answered in any order', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  const clock = mock.clock(on)
  const queued: unknown[] = []
  const latch = latchHost(on, queued)
  const release = new Map<string, (value: unknown) => void>()

  // Each engine path stays open on its dialog until the terminal answers it
  // or the module abandons it.
  on('tool.call', { tool: 'Bash' }, (_$, e, next) =>
    new Promise((resolve, reject) => {
      release.set(e.command, resolve)
      next.signal.addEventListener('abort', () => reject(new Error('abandoned')))
    }) as never,
  )

  await $.session.start(START)
  const batch = ['a', 'b', 'c'].map(marker =>
    $.tool.call({
      tool: 'Bash',
      command: `touch ${marker}`,
      description: `Create marker ${marker}`,
      tool_use_id: `toolu_${marker}`,
    }),
  )
  await clock.advance(1)
  // The engine raises the hook for every queued dialog at once, while it
  // paints only the first.
  for (const marker of ['a', 'b', 'c']) {
    void $.classic.PermissionRequest({
      tool_name: 'Bash',
      tool_input: { command: `touch ${marker}`, description: `Create marker ${marker}` },
    })
  }
  await clock.advance(1)

  // Latch denies the second, the terminal answers the first, Latch denies
  // the third.
  queued.push({ id: 'cmd-b', kind: 'answer_permission', tool_use_id: 'toolu_b', decision: 'deny' })
  await clock.advance(500)
  release.get('touch a')?.({ result: { stdout: 'ran', stderr: '', interrupted: false } })
  queued.push({ id: 'cmd-c', kind: 'answer_permission', tool_use_id: 'toolu_c', decision: 'deny' })
  await clock.advance(500)

  const [a, b, c] = await Promise.all(batch)
  expect(a?.result).toEqual({ stdout: 'ran', stderr: '', interrupted: false })
  expect(b?.deny).toBe('The person denied this call in Latch.')
  expect(c?.deny).toBe('The person denied this call in Latch.')
  expect(latch.events().slice(1)).toEqual([
    expect.objectContaining({
      bridge_event: 'permission.open',
      tool_use_id: 'toolu_a',
      input: { command: 'touch a', description: 'Create marker a' },
    }),
    expect.objectContaining({
      bridge_event: 'permission.open',
      tool_use_id: 'toolu_b',
      input: { command: 'touch b', description: 'Create marker b' },
    }),
    expect.objectContaining({
      bridge_event: 'permission.open',
      tool_use_id: 'toolu_c',
      input: { command: 'touch c', description: 'Create marker c' },
    }),
    expect.objectContaining({ command_id: 'cmd-b', outcome: 'accepted' }),
    expect.objectContaining({ bridge_event: 'permission.closed', tool_use_id: 'toolu_b', answered_by: 'latch' }),
    expect.objectContaining({ bridge_event: 'permission.closed', tool_use_id: 'toolu_a', answered_by: 'terminal' }),
    expect.objectContaining({ command_id: 'cmd-c', outcome: 'accepted' }),
    expect.objectContaining({ bridge_event: 'permission.closed', tool_use_id: 'toolu_c', answered_by: 'latch' }),
  ])
})

test('a call inside a Code Mode script is answered through its permission hook', async ($, on) => {
  mock.env(on, { LATCH_SESSION_ID: 'ses_1' })
  const clock = mock.clock(on)
  const queued: unknown[] = []
  const latch = latchHost(on, queued)
  const calls: string[] = []
  const release = new Map<string, (value: unknown) => void>()

  // The engine's path for each in-script call: open on its dialog until the
  // permission hook's answer settles it.
  on('tool.call', { tool: 'Bash' }, (_$, e) => {
    calls.push(e.command)

    return new Promise(resolve => {
      release.set(e.command, resolve)
    }) as never
  })

  await $.session.start(START)
  const denied = $.tool.call({ tool: 'Bash', command: 'touch a', tool_use_id: 'toolu_cc_a' })
  const allowed = $.tool.call({ tool: 'Bash', command: 'touch b', tool_use_id: 'toolu_cc_b' })
  await clock.advance(1)
  const deniedDialog = $.classic.PermissionRequest({ tool_name: 'Bash', tool_input: { command: 'touch a' } })
  const allowedDialog = $.classic.PermissionRequest({ tool_name: 'Bash', tool_input: { command: 'touch b' } })
  await clock.advance(1)

  queued.push(
    { id: 'cmd-a', kind: 'answer_permission', tool_use_id: 'toolu_cc_a', decision: 'deny' },
    { id: 'cmd-b', kind: 'answer_permission', tool_use_id: 'toolu_cc_b', decision: 'allow' },
  )
  await clock.advance(500)

  // A deny carries a message, so the engine refuses this call alone and the
  // script goes on; nothing is ended or run again from `tool.call`.
  expect(await deniedDialog).toEqual({
    decision: { behavior: 'deny', message: 'The person denied this call in Latch.' },
  })
  expect(await allowedDialog).toEqual({ decision: { behavior: 'allow' } })
  release.get('touch a')?.({ deny: 'Permission denied for Bash: The person denied this call in Latch.' })
  release.get('touch b')?.({ result: { stdout: '', stderr: '', interrupted: false } })

  expect((await allowed).result).toEqual({ stdout: '', stderr: '', interrupted: false })
  expect((await denied).deny).toBe('Permission denied for Bash: The person denied this call in Latch.')
  expect(calls).toEqual(['touch a', 'touch b'])
  expect(latch.events().slice(1)).toEqual([
    expect.objectContaining({ bridge_event: 'permission.open', tool_use_id: 'toolu_cc_a', in_script: true }),
    expect.objectContaining({ bridge_event: 'permission.open', tool_use_id: 'toolu_cc_b', in_script: true }),
    expect.objectContaining({ command_id: 'cmd-a', outcome: 'accepted' }),
    expect.objectContaining({ command_id: 'cmd-b', outcome: 'accepted' }),
    expect.objectContaining({ bridge_event: 'permission.closed', tool_use_id: 'toolu_cc_a', answered_by: 'latch', decision: 'deny' }),
    expect.objectContaining({ bridge_event: 'permission.closed', tool_use_id: 'toolu_cc_b', answered_by: 'latch', decision: 'allow' }),
  ])
})
