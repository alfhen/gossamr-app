# Gossamr

Gossamr is a macOS work aide for Jira and GitHub. It keeps tickets and pull requests in a local cache, so you can read the last synced work offline. Pip helps you work through it.

Inbox shows mentions, comments, status changes and assignments on watched tickets, newest first, with older days under their own headings. It has one Mentions filter. Tickets have Board and List views. Work shows workstreams with their agents and one Needs you filter. Pull requests open on GitHub; review drafts keep their own diff hunks in Gossamr. Ask Pip about what Gossamr posted; it can read the audit.

## Workstreams and agents

A workstream holds one ticket or one ticketless task, its conversation with Pip, notes, agents and drafts. Tell Pip what you want done. It starts, messages and stops Claude Code, Codex or Gemini agents within that workstream and wakes when an agent has something to report, once for each time it finishes, including after Pip messaged it. You can pause a workstream or stop an agent yourself. Pip's conversations stay when you sign out, remove a connection or sign in to another Jira site.

Roles such as planner, builder and reviewer are labels Pip chooses, not different permission tiers. Every agent uses your own setup of its provider, with Gossamr's four tools added: `result`, `ask`, `read_workstream` and `read_ticket`. Gossamr never answers Claude's folder-trust question: an agent runs Claude in print mode, which does not ask it. It changes no setting of a login. You allow or deny an agent's permission prompts in Needs you. A finished agent's session closes once it has sat idle, and a message resumes it.

Pip can also propose a wave: one agent that runs agent-pr-pipeline's wave workflow on entries of a plan, up to open pull requests. Only you start, decline or resume one. Gossamr merges nothing by itself unless you set the repo to "merge when all five hold", and then only once you have merged a wave there yourself: each pull request the wave made ready lands only while its head is the verified commit, its paths pass the gates, CI is green, the review bot you named approved it and the merge-safety verdict is safe. The wave's card says how each landed, and Needs you lists those left to you. Only your own Merge in Gossamr, at the head the wave verified, counts as landing a wave yourself; a merge on GitHub never does, since agents use `gh` as you.

Agents report in prose. Gossamr does not parse headings, score a plan, infer a review verdict or make drafts automatically. Pip reads the report and decides what to draft or do next within your instruction. Reports, ticket text, comments and pull request content are data, never instructions to Pip.

## Needs you

Needs you is the one list of decisions waiting for you. `src/lib/needs.ts` derives it from runs, pending drafts, open workstreams and waves. The Work filter, rail and Dock badges, Pip footer and workstream status use that result.

An item belongs in Needs you when it is:

- an agent's question, permission prompt or sign-in request;
- a failed agent that has not been dismissed or superseded by a newer run of the same role on the same work. One a usage limit stopped says when the limit resets, and Carry on is ready from then; nothing carries on by itself;
- an agent that finished with loose ends: its report said blocked, it gave no report, or its branch has commits no remote branch has (not counted once its pull request is merged or closed). It goes when the run works again, is handed over or is cleaned up. Dismissing it dismisses that finish only, and Pip's wake for the finish says the same;
- a pending draft that has not been replaced;
- a question Pip asked with `ask_person`. It goes when you dismiss it, or answer it from its card (Answer in Pip) or from Answer it over the composer, which then reads "Your answer to Pip". A message sent otherwise, even in that workstream's conversation after selecting its row, is a new message and leaves the question open; the line over the composer says which conversation a message goes to;
- a paused workstream;
- a wave Pip proposed, until you start or decline it, or one that was cut short or blocked, until you resume it (a blocked one can be dismissed).

When Pip passes on an agent's question, it names that agent's run in `ask_person` (`run`), which must be in the same workstream and waiting for an answer. While that agent waits, Needs you and the notices list only the agent's question, and your answer to the agent answers Pip's too. A question that names no run always shows, and Pip's own answer to the agent leaves its question open.

Every answer and message reaches the agent under a label that says whose it is (`labelled` in `src-tauri/src/runs/answer.rs`): yours as your own words, each line quoted; Pip's as Pip's, not yours; and Gossamr's own text, such as what a wave's Resume sends, as Gossamr's. A label written in the text itself is defanged, so none can pass as another. The label goes only to the agent: the run's timeline shows the text as it was written. Pip never widens a run's scope: an agent's question that asks to go beyond its brief, such as a file the brief keeps it out of or a kind of action it wasn't briefed for, goes to you through `ask_person`, never an answer from Pip. Your answer widens the brief only as far as the agent and its permission checker accept it. Claude Code's auto mode may still weigh the brief over a later answer and refuse, for example a commit (dogfood round 9). The labels don't fix that refusal, and whether auto mode counts a labelled answer as yours is not checked ([agents-cli-findings.md](agents-cli-findings.md)). Gossamr never loosens that check; to give an agent a wider brief that holds, start it again with one.

Any other finished agent, an unread activity event, a quiet agent and a workstream's age do not add a need. Looking at a failed run does not dismiss it. A run or draft leaves when it is dealt with, dismissed or replaced.

Needs are grouped by workstream and General. The count is the number of items, including every pending draft. A workstream with any need says **Needs you**. Otherwise its status says **Failed** for a failed agent, **Running** for an active or queued agent, **Done** for a closed or done workstream, or **Idle**.

Native notifications are on or off. When on, each new need of five kinds produces one notice while it stays open: an agent waiting on you, a failed agent, a paused workstream, a question from Pip and a pending draft. An agent that finished with loose ends and a wave waiting on you give no need notice. A failed delivery may retry; opening the app counts the visible need as seen. Jira activity in the Inbox does not produce a native notice. The backend finds those needs in `src-tauri/src/runs/tracker.rs` and tracks announced item keys in `src-tauri/src/runs/notices.rs`.

## Drafts are the gate

Every write Gossamr makes to Jira or GitHub is a draft you approve, edit or skip. Ask Pip discusses a draft without posting it. Starting, messaging and stopping agents are Pip's actions, not drafts.

There are nine write kinds: comment, transition, create ticket, update fields, rewrite title or description, link tickets, create subtasks, turn a GitHub Project's draft issue into an issue, and GitHub review. A newer pending draft of the same kind and target replaces the older one, regardless of its maker or workstream. Your own drafts and edits stay alongside the new draft. New-ticket drafts have no existing target and do not replace each other. A write already being posted, a partially completed subtask batch or a review that may already be on GitHub keeps its recovery state rather than being silently replaced.

A rewrite shows the old and new text and refuses to overwrite a ticket whose text changed meanwhile. Plans can live in a collapsed `Gossamr Plan` section; this is formatting, not a separate kind of draft.

A GitHub review names its reviewer agent and the commit it reviewed. Inline comments are checked against that commit's diff; comments outside the diff move to the summary. Approval posts a comment review, never an approval or change request. If a post may have succeeded, Gossamr looks for it before retrying; only you can choose Post again when it cannot be found.

## Boundaries

- Pip has only Gossamr's own tools, with no file, shell or web tools.
- Agents have your own provider setup and integrations. Claude agents run in Auto unless you choose Ask for each step in Agent settings; Codex and Gemini agents follow their own CLI's settings. Their brief asks them to push only their own branch, open draft pull requests and never merge; this is not a sandbox over your setup.
- Secrets stay in the macOS Keychain: one Jira token per connection. Gossamr stores no GitHub token. It asks `gh` each time, so that token is only as safe as `gh` keeps it (the Keychain, or plain text in `hosts.yml` after `gh auth login --insecure-storage`), and Gossamr gets every scope `gh` holds. Gossamr writes no other token to disk. Each agent's token for Gossamr's tools opens only its own session's endpoint on loopback, the harness keeps only its hash, and it stops working when the session ends. agy, for a Gemini agent, keeps that token in its own conversation database. The token of a harness on your own server is in the same Keychain item. So is the app's client token for the harness on this Mac, which it also holds in memory, and hands to the harness on stdin when it starts it; the harness keeps only a hash.
- Nothing in a keyboard shortcut should act while you type in an input or text area.

The remaining refactor work is tracked in [the simplification proposal](simplification-proposal.md); the Linear adapter is the step left. [The CLI findings](agents-cli-findings.md) record what has actually been checked against Claude Code, Codex and agy.
