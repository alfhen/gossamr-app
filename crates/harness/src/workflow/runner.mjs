// The workflow host's runner: runs one workflow script with `args`, `agent()`, `parallel()`, `log()`, `script()` and
// agent-pr-pipeline's `agentPrPipelineScript()`.
// Each agent() and script() call goes to the harness as one JSON line on stdout, and its answer comes back on stdin.
// The harness keeps the journal, so the runner holds nothing a restart needs.
import { AsyncLocalStorage } from 'node:async_hooks'
import { readFileSync } from 'node:fs'
import { createInterface } from 'node:readline'

const write = process.stdout.write.bind(process.stdout)
// The harness's nonce marks each line as the runner's: a program the script starts may write to the same stdout.
let nonce
const line = value => write(JSON.stringify({ ...value, nonce }) + '\n')
// Only the runner writes to stdout: what the script prints goes to stderr.
process.stdout.write = process.stderr.write.bind(process.stderr)

const waiting = new Map()
let calls = 0
let started
const begun = new Promise(resolve => { started = resolve })
const input = createInterface({ input: process.stdin })
input.on('line', text => {
  const message = JSON.parse(text)
  if ('args' in message) {
    nonce = message.nonce
    return started(message.args)
  }
  const call = waiting.get(message.reply)
  if (!call) return
  waiting.delete(message.reply)
  if ('error' in message) call.reject(new Error(message.error))
  else call.resolve(message.value)
})
// The harness closes stdin when it is done with the runner, or is gone. A write to a pipe can still be queued, so the
// runner exits once what it wrote before has gone out.
input.on('close', () => {
  const code = waiting.size ? 1 : 0
  process.stderr.write('', () => process.exit(code))
})

// Which branch of each parallel() a call is made in. The journal keys a call by it, so two branches that ask the same
// each get back their own answer, whichever asked first.
const branch = new AsyncLocalStorage()
const ask = request => new Promise((resolve, reject) => {
  const id = ++calls
  waiting.set(id, { resolve, reject })
  line({ call: id, ...request, branch: branch.getStore() || [] })
})
const agent = (prompt, opts = {}) => ask({ kind: 'agent', prompt: String(prompt), opts })
const script = (path, args = [], opts = {}) => ask({ kind: 'script', path: String(path), args: args.map(String), opts })
// agent-pr-pipeline's hook: one io.sh command line, and the file its brief step writes first. It answers what the
// command printed, or null when it could not run.
const agentPrPipelineScript = ({ command, label, phase, write } = {}) => ask({
  kind: 'pipeline',
  command: String(command),
  write: write ? { path: String(write.path), text: String(write.text) } : null,
  opts: { label, phase },
})
const parallel = thunks => Promise.all(thunks.map((thunk, n) =>
  branch.run([...(branch.getStore() || []), n], () => Promise.resolve().then(thunk)).catch(() => null)))
const log = message => line({ log: String(message) })

// A replay matches each call to what the journal holds, so a script must ask the same on every run. What differs
// between runs is refused, as Claude Code's Workflow runtime refuses it.
const forbidden = what => () => { throw new Error(`${what} is forbidden in a workflow`) }
const RealDate = globalThis.Date
Math.random = forbidden('Math.random')
globalThis.Date = class extends RealDate {
  constructor(...a) { if (!a.length) throw new Error('argless new Date is forbidden in a workflow'); super(...a) }
}
globalThis.Date.now = forbidden('Date.now')

const source = readFileSync(process.argv[2], 'utf8').replace(/^export const meta\b/m, 'const meta')
const AsyncFunction = (async () => {}).constructor
const given = await begun
try {
  const run = new AsyncFunction('args', 'agent', 'parallel', 'log', 'script', 'agentPrPipelineScript', source)
  const value = await run(given, agent, parallel, log, script, agentPrPipelineScript)
  line({ done: value === undefined ? null : value })
} catch (e) {
  line({ failed: String((e && e.stack) || e) })
}
