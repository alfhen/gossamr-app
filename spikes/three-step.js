// H21's acceptance on real logins: write, verify from a clean clone, and review, each on a different provider.
// Run it in a clone of a scratch repo, with the harness serving and signed in to all three, giving this file's path in
// the Gossamr checkout:
//   harness workflow run <gossamr checkout>/spikes/three-step.js --args '{"branch": "three-step-1"}' --permissions auto --token-stdin
// The run's journal (`<data>/workflows/<run>/journal.jsonl`) then names three sessions, and `harness sessions` shows
// them on three providers.
export const meta = { name: 'three-step', description: 'Write, verify from a clean clone, review: one provider each' }

const given = args || {}
const providers = given.providers || ['claude', 'codex', 'gemini']
if (providers.length !== 3 || new Set(providers).size !== 3) throw new Error('give three different providers')
const [writer, verifier, reviewer] = providers
const branch = given.branch
if (!branch) throw new Error('give a branch name in args')

const wrote = await agent(
  `Make a branch named ${branch} from the default branch. Add a file docs/three-step.md that says in one sentence what this spike checks. Commit it, push the branch, and call result with the branch and the commit you pushed.`,
  { label: 'write', provider: writer, schema: { type: 'object', properties: { branch: { type: 'string' }, head: { type: 'string' } }, required: ['branch', 'head'] } },
)
log(`write: ${JSON.stringify(wrote)}`)
if (!wrote) throw new Error('the writer gave no result')

const verified = await agent(
  `Clone this repository's origin into a new temporary folder, check out ${wrote.branch}, and check that its head is ${wrote.head} and that docs/three-step.md exists and holds one sentence. Change nothing and push nothing. Delete the temporary folder, then call result with pass true or false and what you saw.`,
  { label: 'verify', provider: verifier, schema: { type: 'object', properties: { pass: { type: 'boolean' }, saw: { type: 'string' } }, required: ['pass', 'saw'] } },
)
log(`verify: ${JSON.stringify(verified)}`)

const reviewed = await agent(
  `Review the change on the remote branch ${wrote.branch} against the default branch: read the diff only. Change nothing and push nothing. Call result with a verdict of ok or change, and one line of why.`,
  { label: 'review', provider: reviewer, schema: { type: 'object', properties: { verdict: { enum: ['ok', 'change'] }, why: { type: 'string' } }, required: ['verdict', 'why'] } },
)
log(`review: ${JSON.stringify(reviewed)}`)
if (!verified || !reviewed) throw new Error(`no result from the ${verified ? 'reviewer' : 'verifier'}`)

return { wrote, verified, reviewed }
