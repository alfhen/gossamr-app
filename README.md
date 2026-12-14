# Gossamr

A macOS work aide for Jira and GitHub. It keeps a local Inbox of activity on watched tickets and shows native notifications for new things in Needs you. Pip, the assistant, works through tickets with you and starts Claude Code, Codex or Gemini agents on them, with your own logins and setup.

Built with Tauri 2, React, TypeScript and Tailwind CSS v4.

## Requirements

- macOS with Xcode Command Line Tools
- Rust (stable) and Node 22 with pnpm
- [Claude Code](https://code.claude.com) installed and logged in, for Pip and Claude agents
- [GitHub CLI](https://cli.github.com) (`gh`) installed and logged in, to connect GitHub
- Optional, for agents on them: the Codex CLI (`codex`) or the Antigravity CLI (`agy`, for Gemini)

## Connecting Jira

Gossamr signs in with an Atlassian API token that you make:

1. Start the app and enter your Jira site, like `acme.atlassian.net`.
2. Click **Create token**. Atlassian opens with the Jira app, the three scopes (`read:jira-work`, `write:jira-work`, `read:jira-user`) and the longest expiry your organisation allows already filled in. Press **Create** there and copy the token.
3. Paste your email and the token into Gossamr, and check the expiry date. Atlassian doesn't report it, so it starts at a year from today. Gossamr warns you 14 days before.

The token is kept in the macOS Keychain under `dk.alfhen.gossamr`. When it expires or is revoked, a banner offers **Make a new token**. If the page doesn't fill in, **The page didn't fill in** lists the scopes to tick. "Try it with sample data" skips all of this.

To add another Jira account, open Settings › Connections, choose **+ Add**, then **Jira account**. The sheet has the same fields plus a **Name**, shown in lists and on drafts; leave it empty to use the site. The first account stays signed in, and the Inbox and Board show tickets from both. While two or more accounts are on, each card, row, peek sheet and draft shows the account name, and the filter bar has an **Account** menu to narrow to one. The rail adds the site to a project name when two sites share a project key, and a pull request link that could belong to either site says so. In Pip's drawer, a conversation with no ticket open has a **Pip works in** menu to pick the account; with a ticket open, Pip uses that ticket's account. With one account, none of this shows. An account that is already connected is refused: use **Make a new token** on its row. Removing one account leaves the others. Removing the last one returns you to Setup.

## Connecting Claude

Pip runs on a Claude login, and so do agents unless you pick Codex or Gemini for them. You can keep more than one, such as a work and a personal account, each with a config folder of its own. Each login keeps its own settings, history and agents, and Gossamr never switches between them for you. Each agent run belongs to one login and is tracked there until it ends.

To add a login, open Settings › Connections, choose **+ Add**, then **Claude** under Models. Give it a name and a config folder. Gossamr creates the folder if it doesn't exist. **My usual setup** uses the login Claude already has on this Mac. Gossamr does not sign in to Claude for you: the sheet shows the sign-in command, with Copy and Open Terminal. Run it, then choose **I've run it, check again**.

Claude logins appear under Models in Settings, each with its models. Two pickers there set the defaults: **Pip uses** and **New agents use**, each a login and a model. Pip's drawer has its own picker for one conversation. A login that is on and signed in can run agents, and each run stays on its own login.

Codex is in + Add with a **Beta** label. It shows under Models with its models, and a Codex login can run agents. Agents on Codex use your own Codex settings and get no sandbox flag from Gossamr. With a `workspace-write` sandbox, an agent can edit files in its worktree but cannot commit or push; only `danger-full-access` lets it do that. Under `read-only` it can read files but not edit them. What Codex asks permission for comes to Needs you.

Gemini, run by the Antigravity CLI (`agy`), is there too, also with a **Beta** label. It has one login, your usual setup, with no config folder and only its default model. `agy` can't say whether it is signed in, so a run is what finds out. Agents on it use your own `agy` settings, and what `agy` asks permission for comes to Needs you, where Deny ends its turn. Pip always runs on Claude.

## Connecting GitHub

Gossamr signs in through `gh`. It never asks for a GitHub token and never stores one: each time it needs a token, it asks `gh` for the one it holds for that account. A token an earlier version saved stays in the Keychain until that account is connected through `gh`; **Remove** deletes it at once.

1. Install `gh` (`brew install gh`) and run `gh auth login -h github.com` in a terminal.
2. In Gossamr, open Settings › Connections, choose **+ Add**, then **GitHub account**. It lists the accounts `gh` knows. For an account that isn't there yet, **Another account** shows the login command, with Copy and Open Terminal.

The token is only as safe as `gh` keeps it: in the macOS Keychain, or in plain text in `hosts.yml` if you signed in to `gh` with `--insecure-storage`. Gossamr also gets every scope `gh` holds. If `gh` has no login for the account, or isn't installed, the connection shows **Not signed in** or **Not found** with the command to run in its details, and a banner says so. Gossamr never signs out or switches accounts. **Open Terminal** opens Terminal running `gh auth login -h github.com` for you to finish, and signing in a new account makes it `gh`'s active account; `gh auth switch` changes it back. Your agents run with your shell environment and git setup, so they clone and push with whatever credentials git and `gh` find there (git's credential helper or SSH key, an exported `GH_TOKEN`, otherwise `gh`'s active account). That may not be the account a Gossamr connection reads, and when it is the same account, GitHub's audit log can't tell what you approved in Gossamr from what an agent did on its own.

## Connecting a GitHub Project

A GitHub Project (Projects v2) can stand in for a Jira project. Gossamr reads it through `gh` as one login. It changes the project only through drafts you approve: a move to another column, a comment on an item's issue or pull request, a new item, and turning a draft issue into an issue. A new item is a draft issue unless you pick a repository for it; that repository, like the one a draft issue becomes an issue in, must be one that login's GitHub connection watches and can write to. Each draft says which it makes before you approve it. If GitHub's answer to a new item is lost, approving that draft again waits until GitHub has had two minutes to list the item, then takes the item that login made with that title since the draft instead of making a second one. Only a draft whose last approval may have gone through looks for one: two drafts with the same title make two items. It never takes an item another draft made. Until it is approved or skipped, its title and where it goes stay as they were sent, and Pip can't revise it. An item's peek shows the comments on its issue or pull request, read from GitHub when you open it. Agents can still run `gh` themselves with your own setup, without asking in Auto.

You don't need Jira. When `gh` is signed in, the first-run screen offers **Continue with GitHub**: it connects the account `gh` is using and opens the workspace. Until you add a GitHub Project or a Jira account, Tickets says so and Pip asks you to add one.

1. Make sure that login's token has the `read:project` scope to read, or `project` to also approve drafts that change the project. If it doesn't, run `gh auth switch -u <login>`, then `gh auth refresh -s project`, in Terminal. Gossamr never runs either command.
2. In Settings › Connections, choose **+ Add**, then **GitHub Project**. Pick one of the logins `gh` holds, and enter the project as `owner/number` or as its link.

The project's Status field gives the board's columns, plus **No Status** for items with no value. A project without a Status field asks you to pick another single-select field under **Columns**. Each sync reads every item, archived ones included, and slows down when the login's GitHub points run low. An item keeps its place when a draft issue becomes an issue, along with its workstream, Pip's conversation and its drafts.

## The workspace

The app opens in the workspace, with Inbox, Board, List and Work over the local cache, with a rail of projects and saved views, tabs, a command palette (`⌘K`), a peek sheet for one ticket and Pip, the assistant, docked on the right (`⌘J`). `⌘R` (View > Reload) reloads the window; it only redraws the page and restarts nothing in the app. Everything is read from the local cache, so it starts with the last data when offline. The assistant only proposes: dropping a card on a column, a comment written in the peek sheet and Pip's suggestions all become drafts, and Gossamr writes nothing to Jira or GitHub until you approve one.

- **Board:** one section per project with that project's own statuses. Jira only reveals the moves open to a ticket one ticket at a time, so when you pick a card up the app asks Jira where it can go and dims the other columns.
- **Workstreams and agents:** a workstream is the work on one ticket. You or Pip open one, and inside it Pip starts agents, each with a role Pip names (planner, builder, reviewer or anything else). **Work** lists every workstream with its agents, their state, role and last message. Its one filter shows Needs you. Agents report in prose; Pip reads the report on the wake and writes any drafts. There are no automatic drafts or required report headings. Pip can draft a comment or a description rewrite with a collapsed `Gossamr Plan` section. You see a before-and-after diff, and approve, edit, skip or discuss it with Pip. Pull requests open on GitHub. Review drafts keep their diff hunks in Gossamr, name the reviewer and the commit it read; only your approval posts a comment review. See [the product guide](docs/product.md) for the draft rules and safety boundaries.
- **Settings:** your connections (each Jira account, each GitHub account, and the Claude, Codex and Gemini logins under Models), with each one's status, name, last sync and watched projects or repositories, and the **Pip uses** and **New agents use** pickers. Each watched repository also has a setting for who merges a wave's pull requests. Today that is always you: Gossamr merges none by itself yet. How many agents run at once, Claude agents' permissions, the terminal app and clean-up are in **Agent settings**, opened from Work. The switch on a connection turns it off: Gossamr stops syncing it, its items leave your views, Pip can't see it, and its drafts wait until you turn it back on. Agents still clone and push through `gh` and git, and runs already queued still start. What it cached is kept. **Remove** on a connection deletes what Gossamr cached for it and the token it stored, and closes the drafts that target it. Your `gh` login stays as it is.
- **Errors** that don't block anything (a failed sync, a move that couldn't be checked) appear as a toast in the corner.

### Mock mode

`pnpm dev` runs the workspace in a browser on built-in sample data: four projects with different workflows, drafts, and a scripted Pip that answers a few requests and drafts a move or comment. No Jira and no Claude are involved.

### Not yet verified against a live Jira site

The Jira adapter was written against the REST v3 documentation and tested with response bodies shaped like the documented ones. Sign-in with a scoped token, the cloud id lookup and the three scopes have been checked on a real site ([Scope check](docs/real-jira-trial.md#scope-check)), but the writes below have not been tried on real tickets, so these are the places to look first if something misbehaves. [docs/real-jira-trial.md](docs/real-jira-trial.md) is the checklist for trying them on a real site, in a safe order:

- Creating an issue, updating fields, linking issues and creating sub-tasks (`issue/createmeta/{project}/issuetypes`, `issueLink`). Link direction follows Atlassian's own convention (the blocking issue is the inward one).
- Reading a project's statuses (`project/{key}/statuses`) and the project list (`project/search`) for board columns.
- Approving a move: the status id on the card is matched to Jira's transition id at approval time, and Jira may refuse it if the workflow has required fields.
- Reading comments from the API (`issue/{key}/comment`) for the peek sheet, and rendering their formatting; media and some panels show as plain text.
- Rewriting a ticket's title and description (`PUT issue/{key}`) from a draft you approve. The description goes to Jira as ADF built from Markdown, so images, tables, panels and macros in the old one become plain text (the draft says so, and Jira keeps the old text in the issue history). The ticket is read again just before the write, and one edited in Jira since the draft was made is refused. Jira can't make the write conditional, so an edit made in the moment between that read and the write can still be overwritten.
- Pip narrowing the view (`set_view_filter`, sent to the page as a `view` event of Pip's turn).
- Bulk moves offer every status and rely on Jira refusing the ones a ticket can't reach.

## Pip and agents

Press `⌘J` from any screen to open Pip, the drawer on the right (`Esc` closes it). You always talk to Pip, in General or in a workstream's own conversation. Pip sees every workstream and agent run, and drives the work: it opens and closes workstreams, starts, messages and stops agents, answers their questions or passes them to you, and drafts what should go to Jira or GitHub.

Pip runs your installed Claude Code headlessly (`claude -p`), each turn a locked session of its own on the harness, on the Claude login and model chosen in **Pip uses** (or in Pip's drawer), so it uses that subscription. It runs in an empty folder inside the app's data directory. It does not load your CLAUDE.md, memory, skills, hooks, plugins or other MCP servers, and it has no built-in Claude Code tools: it can't read local files, run commands, browse the web or write files. It acts only through Gossamr's own tools, which the harness serves to that one session. It can't change Jira or GitHub either: comments, transitions, subtasks, new tickets, new titles or descriptions and pull request reviews come back as drafts you approve, edit or skip.

**Waves.** Pip can propose a wave: agent-pr-pipeline's wave workflow on plan entries of a repo, up to open pull requests. Only you start one, from Needs you. It runs on the harness's workflow host on this Mac, on the workstream's **New agents use** login, which must be a Claude login with the agent-pr-pipeline plugin, and the repo needs `docs/goals.md` and `.github/pipeline.json` on its default branch first. A first agent reads the plan and the repo and chooses each entry's new branch and the checks; Gossamr turns down a choice it can't check, and shows the rest on the wave before anything is built. Then each of the pipeline's agents works in a worktree of its own, on the login **Settings > Wave roles** gives its role, and shows as an agent of the workstream: its questions come to Needs you. When the app quits, the wave stops and reads interrupted: its agents may still be running, unwatched, until you press **Resume wave**. A step that may have written to GitHub before it stopped is listed on the wave and runs again only on your Resume. One the workflow marks safe to repeat, both when it started and now, isn't listed: Resume runs it again. The wave's card lists each of its agents and steps, with the role, provider and login each runs on, and marks one whose role's tools its provider can't enforce. **Stop wave** ends a wave for good: its host and each of its agents stop, and none starts again. A script step it had already started runs to its end. Stopping its workstream, pausing it yourself, or stopping one of its agents does the same, and so does Gossamr stopping one of its agents for a merge or a push. If Gossamr pauses the workstream itself, the wave is cut, and you resume or stop it. A wave whose workflow fails says why, and Resume wave runs it again from what finished. If a changed workflow no longer asks for a step that started, the wave names it, and Resume goes on without it. Gossamr removes an agent's worktree once its step has ended, or once the wave has ended for good, unless it holds work not pushed. A wave that was cut keeps the worktrees of its unfinished steps until you resume or stop it. While agents run on your server, waves don't start or resume: their host runs on this Mac. Pip can give a wave a base branch, for a repo whose work lands on another branch; then the two files must be on that base instead, and the wave's card names it. agent-pr-pipeline can't build on another branch yet, so Start turns down a wave with a base; it is kept for when it can. Gossamr stops an agent that begins a workflow or another agent CLI without being a wave, and a wave's agent that begins a merge or a push to the default branch, the wave's base, or by force. That guard is a tripwire, not a sandbox: an agent can still start a wave, merge or push by writing a file and running it, with a command worded to hide what it runs, or through a process Gossamr can't see (the wave's workflow runs its own agents). Nothing is watched while the app is closed. Only branch protection on the default branch (and on a wave's base), with a required review and no direct pushes, makes "nothing merges without you" certain. In a repo you set to **merge when all five hold**, once you have merged a wave there yourself, Gossamr merges each pull request a wave made ready after the wave ends, at the head its test agent reported as passing, only while that head is unchanged, its paths pass the gates, CI is green, the review bot you named approved it and the merge-safety agent, in a session of its own, said it is safe. The wave's card says how each landed, and Needs you lists those left to you. A wave that was stopped, failed or cut merges nothing. This setting is off for every repo. Merging a wave yourself means pressing **Merge** on one of its pull requests in Gossamr, on the wave's card or in Needs you: it squash-merges at the head the wave verified, once you confirm that head, in a repo set to either. In a repo you merge in, Gossamr checks each pull request a wave made ready and says which of the five didn't hold, but merges none by itself. A merge on GitHub doesn't count, even by your own account, since agents use `gh` as you. Settings shows, for each repo, whether you have landed a wave there. A wave in a repo with a review bot named counts that bot, in place of agent-pr-pipeline's own two, and its agents are told of it.

Agents are sessions of your own Claude Code (`claude -p`), Codex (`codex app-server`) or `agy` (`agy acp`), with your own setup: for Claude, your settings, CLAUDE.md, skills and MCP servers. The harness runs them: a program beside the app that keeps going when you quit. Gossamr adds only its own four tools (result, ask, read_workstream and read_ticket), a short guard, and a brief: the agent's role, the ticket as data, and to push only its own branch, open draft pull requests and never merge. When an agent asks for a permission, Needs you shows the request with **Allow** and **Deny**. **Open in Terminal** hands a Claude or Codex session over to you there, and **Resume here** takes it back.

What you or Pip send an agent carries a label that says whose words they are. A finished agent's session closes once it has sat idle, and a message starts it again where it stopped. An agent cut in the middle of a turn by a harness restart carries on by itself; a wave waits for **Resume wave**. An agent that hits a usage limit stops and says when the limit resets, and **Carry on** is ready from then.

A Claude agent runs in Claude Code's auto mode by default: Claude decides which steps are safe and runs them without asking you, a push, a force push or `gh` included. Choose **Ask for each step** in Agent settings to allow or deny each step that needs it yourself, in Needs you. A change there reaches agents already running.

Agents work only in Gossamr's own clones, in `~/Gossamr/agents/<owner>/<repo>`, one per repository, each agent in its own worktree and branch, in `<owner>/<repo>+worktrees` beside the clone. Gossamr clones a repository the first time an agent works on it, and fetches when an agent starts, at most once every two minutes per repository. It skips the fetch, and says so in the run's notes, when the clone's own git settings include anything Gossamr didn't write. Your clones in `~/Code` and other folders are not used or changed, so Claude Code, T3 Code and your own work there stay apart. The clones use the same git credentials as the agents' pushes: your credential helper or SSH key, an exported `GH_TOKEN`, otherwise `gh`'s active account. A run an earlier release set up in one of your own clones doesn't start: it says so, and **Ask Pip to start it again** makes a new one in Gossamr's clone.

Git picks your commit address and signing key per folder when `~/.gitconfig` has `includeIf "gitdir:~/Code/acme/"` rules, so a rule for `~/Code` does not reach `~/Gossamr/agents`. Add one for `~/Gossamr/agents/<owner>/` if you want the same address there. Gossamr never edits `~/.gitconfig`. Each run says who it commits as ("Commits as ada@acme.com · gh is signed in as ada"), and Agent settings > Where agents work shows the address git uses inside each owner's clones and warns while such rules don't reach them.

A run's card and sheet say which login and model it uses: "Runs on <login> · <model>" while it is queued, with **Change** to pick another, and "Ran on" once it has started. A workstream's sheet has **New agents use**, which sets the login and model for agents queued there. It follows the Settings default until you pick one.

Claude asks once per folder whether to trust it, because a cloned repository's own hooks, MCP servers and settings run with the agent. Agents run Claude in print mode, which does not ask, and Gossamr never answers the question for you or edits a login's settings. So start agents only on repositories you trust.

A queued run says why it waits: for a free slot, for runs approved before it, for its repository's clone, or for another agent's start or action. One on a login that is signed out waits, with "Waits until <name> is signed in", and starts once Gossamr sees that login signed in. Failure help and the signed-out banner name that login and its sign-in command. For a Codex login that is `codex login`, and a Codex run that can't find `codex` links to Codex's install page. Clean-up removes a finished run's worktree and branch with git alone, never forcing, so unpushed work stays. It works after you remove the login too. The provider's own record of the session stays in that login's folder.

### Agents on your own server

Agents can run on a Linux machine of yours instead of this Mac, so they keep working with the laptop closed. Pip's turns run there too, in a folder of the harness's own. One harness at a time: while a server is chosen, agents started on this Mac wait there until you move back. The server clones each repository itself and uses its own logins: a login with a folder, such as `~/.claude-work`, names that folder on the server (Gossamr still checks the name against its folder rules on this Mac), and Settings shows how each login stands there. Claude keeps a conversation on the machine that ran it, so Pip starts each conversation afresh after a move.

On the server, install the `harness` binary (built in CI for Linux; `cargo build -p harness --release`), sign in once per provider you use (`claude setup-token`, `codex login --device-auth`, `agy acp --login`), then:

```bash
harness token first      # prints a client token once; copy it
harness serve            # prints the socket path, e.g. /home/you/.local/share/gossamr-harness/harness.sock
```

Keep `harness serve` running after you log out, for example as a systemd user service with `loginctl enable-linger`. In Gossamr, open **Settings > Harness > Where agents run**, choose **Use your own server**, and give the SSH host, the socket path and the token. Gossamr keeps the token in the Keychain.

Gossamr reaches the server with `ssh -N -L`, forwarding the harness's Unix socket to one in the local harness's folder. No port is opened. `ssh` runs with `BatchMode=yes`, so the host must take your key or agent without a prompt. Gossamr starts the forward when it needs it and stops it when you move back or quit. Through the forward it speaks TLS 1.3, and both sides prove the token bound to that TLS session (the `tls-exporter` value of RFC 9266), so a program relaying between them can't pass the proof on, and one posing as the harness is refused. The harness's TLS key is new at each start and never pinned: the token alone is what the app trusts, so whoever holds it, or the server's store, can pose as the harness. If the token leaks, on the server make a new one with `harness token new --token-stdin` (given a token it holds), give the new one in Settings, then revoke the old one with `harness token revoke <id> --token-stdin` (`harness token list --token-stdin` shows the ids).

What an agent was given and what it wrote stay in the harness's store on the server until clean-up. The harness holds no Jira or GitHub secret: git and `gh` there use that machine's own credentials. While no Gossamr is connected, a call to one of the app's tools (such as `read_ticket`) fails at once with "the client is away", and the app reads the events it missed when it reconnects. A call an agent waits on fails at once when you move agents from this Mac to your server (once its harness has taken the token) or back to this Mac.

## Development

```bash
pnpm install
pnpm tauri dev
```

`pnpm dev` runs only the web UI in a browser, which is handy for layout work.

### Stop the Keychain prompt after every rebuild

macOS ties Keychain access to the app's code signature. An unsigned dev build gets a new signature on every rebuild, so the "allow access?" prompt comes back each time. Run this once to sign local builds with a stable identity:

```bash
./scripts/dev-signing/setup.sh
```

It creates a throwaway signing certificate in its own keychain (`~/Library/Keychains/gossamr-dev.keychain-db`, empty password, nothing else in it). `cargo run` and `pnpm tauri dev` then sign the binary with it before launching, through the runner in `.cargo/config.toml`. Click **Always Allow** on the first prompt after setting it up and it stays quiet from then on. Without the identity (a fresh clone, CI) the runner just launches the binary unsigned.

To undo it, delete the keychain file.

Checks that CI runs:

```bash
pnpm typecheck && pnpm test && pnpm build
mkdir -p dist && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
cargo check -p gossamr --release && cargo build -p harness --release
pnpm e2e
```

Some tests run the real `claude`, `codex` or `agy` on your own login and are skipped by default. Run them by name, for example:

```bash
cargo build -p harness && cargo test -p gossamr -- --ignored claude_on_harness_real --nocapture
```

[The CLI findings](docs/agents-cli-findings.md#running-the-real-tests) list the rest.
