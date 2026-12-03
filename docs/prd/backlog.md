# PRD: Backlog: tasks that agents implement

- **Status:** Draft
- **Created:** 2026-12-02
- **Updated:** 2026-12-03. Moved the Backlog to the left sidebar, added the task and review tabs, added external-tracker sync, and moved runs to a local store. v1, v2 and v3 are implemented; §11 notes where v3 departs from this draft.
- **Working name:** Backlog. The name "Tasks" is already taken by the agent's live checklist (`update_tasks`, `AgentTasks.tsx`), and using it twice would confuse users.

## 1. Summary

Add a project-level backlog to Aditor: a list of work items that each live as a
markdown file in the repo. Any item can be handed to a coding agent in one step.
Aditor creates a worktree, starts a session with the task as its brief, follows
the session's progress, and collects the result for review. Tasks can come from
the user, from a planning session that writes the spec with the user, from the
agent itself (follow-ups), and from external trackers (GitHub Issues, Linear,
Jira, Plane), which link to Aditor tasks rather than being mirrored.

The value is in the handoff and the feedback loop, not in the task tracking:
**task → session → worktree → diff → review → done**. Aditor already has every
step of that loop except the first and the last.

## 2. Problem

- Today a session starts with a blank prompt. The context a feature needs
  (goal, constraints, relevant files, how to verify it) gets retyped or pasted
  every time, and is lost when the session ends.
- With several sessions and worktrees running, nothing records *which piece
  of work* each one is doing, what is done, and what is still waiting.
- Things the agent notices but doesn't do ("this test is flaky", "this needs a
  migration") show up once in the terminal and then disappear.
- Teams that track work in Jira, Linear or GitHub Issues copy tickets into prompts by hand.

## 3. Goals

1. Capture a task with enough detail for an agent to implement it unattended.
2. Start a task in an isolated worktree session in one action.
3. Show every task's live state, driven by signals Aditor already has rather
   than manual updates.
4. Make the agent a participant: it can read its task, update it, leave notes,
   and file follow-up tasks.
5. Keep the store local, plain text and git-friendly, with no account or server required.
6. Bring issues in from external trackers and report progress back, without
   building a sync engine.

## 4. Non-goals

- A general project management tool: no sprints, story points, assignees,
  custom fields, dependency graphs or reporting.
- Full two-way sync with external trackers. Imported issues are *linked*
  (§10), not mirrored. Aditor never edits a ticket's title or description.
- A kanban board in v1. A grouped list covers the need. A board can come later.
- Parity for agents other than Claude Code in v1 (see §12).

## 5. Users and core scenarios

**Solo developer with a side project.** Writes down six ideas over a week,
expands two into specs with the planning flow, starts both before lunch, and
reviews two diffs in the afternoon.

**Developer on a team using Linear or Jira.** A saved query brings in the
issues assigned to them that are labelled `aditor`. They start one, and the
agent works from the ticket's description plus the acceptance criteria the
Plan flow added. When the work is approved, Aditor moves the ticket to "In
review" and posts the summary and PR link as a comment.

**Agent mid-session.** While fixing a bug it finds an unrelated race condition.
It calls `create_task`, the user confirms in a dialog, and the issue lands in
the backlog instead of the scrollback.

## 6. Concepts

| Term | Meaning |
|---|---|
| **Task** | One unit of work: a markdown file with frontmatter, in the repo. |
| **Backlog** | All tasks in the open project, shown in the left sidebar. |
| **Run** | One attempt at a task: a worktree, a branch and an agent session. A task may have several runs (retries, alternatives). Runs are local to the machine (§7.4). |
| **Spec** | The body of the task file: the brief the agent receives. |
| **Source** | Where the task came from: `local`, `agent`, `github`, `linear`, `jira`, `plane`. |
| **Linked task** | A task imported from an external tracker. It remembers the ticket, and its `## Upstream` section follows the ticket (§10). |

## 7. Storage

There are two stores. **What is worth sharing** goes in the repo. **What is
specific to the machine** (session ids, worktree paths, cost) stays in the
home folder. If machine-specific details were committed, they would leak into
git history and cause merge conflicts between teammates.

### 7.1 Task files (shared)

`<project>/.aditor/tasks/<name>.md`, one file per task.

- Git versions it, teammates get it when they pull, and it shows in diffs.
- Agents can read and edit it with their ordinary file tools. The MCP tools
  are a convenience, not the only way in.
- No database and no migration story.

File names:

- Local tasks: a slug of the title (`dark-mode-diff-viewer.md`). Renaming the
  task can rename the file. Links always use `id`, never the file name.
- Linked tasks: `<provider>-<ref>.md` (`gh-142.md`, `linear-ENG-412.md`). The
  name is deterministic, so two teammates importing the same issue produce the
  same file instead of duplicates.

Users who want a private backlog gitignore `.aditor/tasks/`. A project setting
can instead store tasks under `~/.aditor/projects/<hash>/tasks/`. **Open
question Q1:** which one is the default.

### 7.2 Task file format

```markdown
---
id: t_7f3k2q            # stable, never reused
title: Dark mode for the diff viewer
status: todo            # see 7.3
priority: normal        # low | normal | high
labels: [ui]
created: 2026-12-02T10:14:00Z
updated: 2026-12-02T10:14:00Z
source: local           # local | agent | github | linear | jira | plane
verify: test            # optional: a run configuration name (as list_runs gives it)
---

## Goal
What should be true when this is done, in one or two sentences.

## Context
Why, plus anything the agent can't infer: decisions already made, links.

## Acceptance criteria
- [ ] Diff viewer follows the app theme
- [ ] No hard-coded colours remain in DiffViewer.tsx

## Relevant files
- src/components/DiffViewer.tsx
- src/theme.css

## Out of scope
- Syntax highlighting themes

## Notes
<!-- Appended by the agent via add_task_note, newest last. -->
```

A linked task adds an `external` block and an `## Upstream` section (§10.3):

```markdown
---
id: t_9qk2
title: Retry rate-limited feed fetches      # follows the ticket
status: in_progress
source: linear
external:
  provider: linear
  ref: ENG-412
  url: https://linear.app/acme/issue/ENG-412
  state: In Progress                        # the tracker's own state, as last pulled
  synced: 2026-12-03T09:10:00Z
---

## Upstream
<!-- Replaced on every refresh from Linear. Edit the ticket, not this section. -->
Feeds that return 429 fail the whole refresh…

## Acceptance criteria
- [ ] Back off on 429, honouring Retry-After
```

Only `id`, `title` and `status` are required. The body sections are a
convention that the planning flow and template use. Parsing never depends on
them, except that `## Upstream` is replaced as a whole on refresh.

### 7.3 Status

`todo` → `in_progress` → `needs_you` ⇄ `in_progress` → `review` → `done`, plus
`abandoned` from any state.

The status shown is computed from the task's latest run while a run is live
(§9.4). Otherwise it is whatever the file says. The user can always override
it by hand.

### 7.4 Run store (local)

`~/.aditor/projects/<hash>/runs.json`, keyed by task id:

```json
{
  "t_7f3k2q": [
    {
      "session": "cbff751a-17a4-496c-970a-b21039d0cd30",
      "agent": "claude",
      "branch": "task/dark-mode-diff-viewer",
      "base": "master",
      "worktree": "/Users/me/.aditor/worktrees/aditor/dark-mode-diff-viewer",
      "started": "2026-12-02T11:02:00Z",
      "ended": "2026-12-02T11:40:00Z",
      "outcome": "review",
      "costUsd": 1.84
    }
  ]
}
```

`outcome`: `running | needs_you | review | merged | abandoned`. A task whose
id is no longer in `.aditor/tasks/` keeps its runs until they are cleaned up,
so deleting a file by mistake and restoring it from git loses nothing.

## 8. User experience

### 8.1 Where things go

```
┌──┬──────────────────────────┬─────────────────────────────────────┬────────────────┬──┐
│F │ BACKLOG          +  ⌕    │ C Claude Code × │ ◐ dark-mode × │ + │ CLAUDE CODE ·  │ i│
│G │                          │                                     │ TASKS          │ ☰│
│B2│ NEEDS YOU · 1            │                                     │                │ ⑂│
│  │ ● Rate-limit retries     │                                     │ ┌────────────┐ │  │
│  │                          │      (the selected session's        │ │ ▣ Dark mode│ │  │
│  │ IN PROGRESS · 1          │         terminal, unchanged)        │ │ diff viewer│ │  │
│  │ ◐ Dark mode diff viewer  │                                     │ │ 1/2 · $0.92│ │  │
│  │                          │                                     │ └────────────┘ │  │
│  │ IN REVIEW · 1            │                                     │ ◐ Swap colours │  │
│  │ ◇ --unread flag  Review  │                                     │ ○ Run tests    │  │
│  │                          │                                     │                │  │
│  │ TO DO · 3                │                                     │                │  │
│  │ ○ Export to OPML  #142   │                                     │                │  │
│  │ ○ Feed folders           │                                     │                │  │
│  │ ○ Fix flaky test   agent │                                     │                │  │
│  │                          │                                     │                │  │
│  │ ▸ DONE · 12              │                                     │                │  │
└──┴──────────────────────────┴─────────────────────────────────────┴────────────────┴──┘
 F = Files  G = Git  B = Backlog (badge = tasks needing you)
```

| Place | What it shows | Why there |
|---|---|---|
| **Left sidebar, third icon** (after Files, Git) | The Backlog list (§8.2) | The backlog belongs to the project, like Files and Git, so it stays put when you switch sessions. The right panel follows the active session, so it would be the wrong home. |
| **Centre tab strip** | A task (§8.3) or a review (§8.7), as tabs next to sessions, files and terminals | Tasks are documents you read and act on, like files. |
| **Session tabs** | Task runs named after the task, with its status glyph (§8.6) | Shows which tabs are task runs and which need you, without opening the backlog. |
| **Right panel › Tasks** | A card linking the current session to its task (§8.6) | Connects the agent's live checklist to the task behind it. |
| **Centred popup** | Quick capture (§8.4) and import (§10.2) | Same pattern as the prompt-template picker. |

### 8.2 Backlog list (left sidebar)

- Grouped by status: *Needs you*, *In progress*, *In review*, *To do*, then a
  collapsed *Done*.
- Each row shows the title and labels. Depending on the task, it may also show:
  - a provider badge with the ticket ref (`#142`, `ENG-412`), which opens the ticket in the browser;
  - `agent` if the agent filed it;
  - ⟳ while it syncs;
  - cost so far, once it has runs.
- Hovering or selecting a row shows one button for its next step: **Start**,
  **Review** or **Open session**. Everything else goes in a right-click menu
  using the existing `ContextMenu`: Plan, Start in background, Open, Mark
  done, Abandon, Refresh from tracker, Open in tracker, Move to Trash.
- Header: **+** (menu: New task, Import from GitHub / Linear / Jira / Plane…)
  and a filter box (title, label, ref).
- The sidebar icon's badge counts tasks *needing you*, the same way the Git
  icon shows its change count.
- Keyboard: a shortcut focuses the Backlog, ↑/↓ move between rows, Enter opens
  a task, and Delete/Backspace moves it to the Trash after a confirmation,
  like the file tree.

### 8.3 Task tab (centre)

```
 C Claude Code × │ ◐ dark-mode × │ ▣ Dark mode for the diff viewer × │ +
┌──────────────────────────────────────────────────────────────────────┐
│ Dark mode for the diff viewer                                        │
│ ○ To do   ui   normal              [ Plan ]  [ Start ▾ ]  [ Edit ]   │
├──────────────────────────────────────────────────────────────────────┤
│ Goal                                                                 │
│ The diff viewer follows the app theme in light and dark.             │
│                                                                      │
│ Acceptance criteria                                                  │
│ ☐ Diff viewer follows the app theme                                  │
│ ☐ No hard-coded colours remain in DiffViewer.tsx                     │
│                                                                      │
│ Relevant files                                                       │
│ src/components/DiffViewer.tsx   src/theme.css                        │
├──────────────────────────────────────────────────────────────────────┤
│ RUNS                                                                 │
│ #1  task/dark-mode   ◐ running  18m  $0.92        [ Open session ]   │
└──────────────────────────────────────────────────────────────────────┘
```

- **Header:** title, status (click to change), labels, priority, and the provider
  badge for linked tasks, plus the actions for the task's state.
- **Body:** the existing `MarkdownViewer`. Relevant files are clickable. Ticking
  a criterion writes the file. **Edit** switches to the normal editor on the
  `.md` file. For a linked task, `## Upstream` is read-only, with a note to
  edit the ticket.
- **Footer:** the runs from §7.4, each with Open session (or Resume, if the
  session has exited), Review, and Discard.
- **Start ▾** menu: Start, Start in background, Start from branch…, Start
  alongside (a second run of the same task).

### 8.4 Quick capture

```
            ┌───────────────────────────────────────────┐
            │ New task                                  │
            │ ┌───────────────────────────────────────┐ │
            │ │ Export feeds to OPML▌                 │ │
            │ └───────────────────────────────────────┘ │
            │   optional detail…                        │
            │                    ⏎ Add   ⌘⏎ Add & Plan  │
            └───────────────────────────────────────────┘
```

Built like the template picker (⌘⇧P), on a shortcut of its own. It creates a
`todo` task with a minimal body, and dictation (`voice.rs`) works here as it
does everywhere else.

### 8.5 Plan and Start

**Plan** starts a Claude Code session in the main worktree (read-only intent,
no branch). Its initial prompt asks the agent to:

1. read the task and explore the relevant code,
2. ask the user what it can't work out, through `ask_user`,
3. fill in the sections from §7.2, with concrete acceptance criteria and a
   `verify` run config if one fits. For a linked task, it leaves `## Upstream`
   untouched and adds the other sections below it,
4. optionally propose splitting the task into several, each created with
   `create_task` (which the user confirms).

The session ends when the spec is written. The task stays `todo`.

**Start** on a task:

1. Creates a worktree on branch `task/<name>` using `worktree_create`. If the
   branch already exists from an earlier run, Aditor asks whether to reuse the
   worktree or start fresh with a suffix (`-2`).
2. Generates a session UUID and spawns Claude Code in that worktree with
   `--session-id <uuid>`, so the run is linked before the agent prints anything,
   and with the handoff prompt (§8.8) as its first message.
3. Adds the run to the run store (§7.4) and sets the task to `in_progress`.
   For a linked task with status push enabled, it moves the ticket too (§10.4).
4. Focuses the new session tab, unless the user chose "Start in background".

A setting limits how many task runs can be live at once (default 3). A Start
beyond that limit is queued, shown as `queued` in the row, and begins when a
slot frees.

### 8.6 Session tabs and the right panel

```
 C Claude Code × │ ◐ dark-mode × │ ● rate-limit × │ +
                   ▲ task run      ▲ waiting on you
```

- A task run's session tab is labelled with the task's name and uses the task
  status glyph in place of the agent icon. Its tooltip shows the full title.
- In the right panel's Tasks tab (`AgentTasks.tsx`), a session that belongs to
  a task gets a card above the checklist: task title, criteria done/total, and
  cost so far. Clicking it opens the task tab. Sessions without a task look
  the same as today.

### 8.7 Review tab (centre)

```
 ... │ ◇ Review: --unread flag × │
┌───────────────────────────────────────────────┬──────────────────────┐
│ src/format.ts                         +7 −1   │ ACCEPTANCE CRITERIA  │
│  17   const when = age(...)                   │ ☑ --unread hides read│
│  20 + export function formatList(...)         │ ☑ Tests in test/     │
│  ...  (existing DiffViewer, unified/split)    │                      │
│                                               │ VERIFY  npm test  ✓  │
│ test/format.test.ts                  +24      │                      │
│  ...                                          │ AGENT NOTES          │
│                                               │ · Kept original item │
│                                               │   numbers so `read 3`│
│                                               │   still works        │
│                                               │                      │
│                                               │ 2 files · $1.84      │
├───────────────────────────────────────────────┴──────────────────────┤
│ [ Approve & merge ]  [ Approve & push ]   [ Send back… ]   Discard   │
└──────────────────────────────────────────────────────────────────────┘
```

When a run reaches `review`, the task's row shows **Review**, which opens this
tab. The left side is the run's diff against its base branch in the existing
`DiffViewer`. The right side shows the criteria, the `verify` result, the
agent's notes, and the change size and cost. Actions:

- **Approve & merge:** merge the branch into the base branch (fast-forward or
  merge commit, per a setting), remove the worktree, and set the task to
  `done`. For a linked task, also push `done` and post the summary (§10.4).
- **Approve & push:** push the branch (and, in v2, open a PR). The task stays
  in `review` with the branch or PR link, which is posted to a linked ticket.
- **Send back…:** type feedback. It goes to the run's session (resuming it if
  it has exited), and the task returns to `in_progress`.
- **Discard:** remove the worktree and branch after a confirmation. The task
  returns to `todo`, and the run is recorded as `abandoned`.

### 8.8 Handoff prompt

A built-in prompt template, which the user can override, filled with new
placeholders:

| Placeholder | Value |
|---|---|
| `{{task}}` | The full task file body (including `## Upstream`) |
| `{{task.title}}` | Title |
| `{{task.id}}` | id |
| `{{task.criteria}}` | The Acceptance criteria section, if present |
| `{{task.verify}}` | The verify run config name, if set |
| `{{task.url}}` | The ticket URL, for linked tasks |

Default template, roughly:

> You are implementing task `{{task.id}}`: **{{task.title}}**. The full brief
> is below. You're on your own branch in a worktree. Keep the task's
> acceptance criteria checked off with `update_task`, add notes for anything a
> reviewer should know with `add_task_note`, and file unrelated problems you
> notice with `create_task` instead of fixing them. When done, run
> `{{task.verify}}` with `start_run`, then call `request_review`.
>
> {{task}}

## 9. Technical design

### 9.1 Backend: `src-tauri/src/tasks.rs` (new)

- Parse and serialize frontmatter (`serde_yaml` or a small hand-written parser,
  depending on what's already in the dependency tree). Write the body back
  unchanged, byte for byte, when only the frontmatter changes.
- Run store: read and write `~/.aditor/projects/<hash>/runs.json` (§7.4) using
  the same hashing as other per-project state.
- Commands, all `async` and run with `off_thread` (see the freeze history with
  commands on the UI thread):
  - tasks: `tasks_list(root)`, `task_get(root, id)`, `task_create(root, draft)`,
    `task_update(root, id, patch)`, `task_delete(root, id)` (to the Trash, like the file tree);
  - runs: `task_start(root, id, opts)`, `task_runs(root, id)`, `task_run_update(root, id, run)`.
- Watch `.aditor/tasks/` with the existing watcher setup and emit `tasks://changed`,
  so edits made by hand, by an agent or by `git pull` appear live.
- Writes go through one place that checks the file's modification time first,
  to avoid overwriting a concurrent agent edit. When the check fails, re-read,
  re-apply the patch and write.

### 9.2 Spawning with a task

`pty_spawn` (`src-tauri/src/pty.rs`) gains two optional parameters:

- `session_id: Option<String>`, passed as `--session-id <uuid>` (checked with
  `is_session_id`, like `resume`).
- `prompt: Option<String>`, the first message, passed as `claude`'s positional
  prompt argument.

In `agent_args`, the positional prompt must come **before** `--mcp-config`,
because that flag is variadic and would swallow it. Passing the prompt as an
argument rather than typing it into the PTY avoids timing problems with the
TUI's startup and with bracketed paste. Confirm that `--session-id` exists in
the Claude Code version Aditor supports before relying on it.

`task_start` is a thin coordinator: `worktree_create` → add the run to the
store → return `{ cwd, sessionId, prompt }`, which the frontend passes to the
same spawn path a session tab already uses. Spawning stays in the frontend's
session model, and `tasks.rs` doesn't learn about PTYs.

### 9.3 MCP tools (`src-tauri/src/mcp.rs`)

The PTY id already tells the server which pane a call came from. A new map,
PTY id → (project root, task id), is filled when a task run spawns, so the
tools below need no arguments to find "my task".

| Tool | Args | Behaviour |
|---|---|---|
| `get_task` | `id?` | The current task (or `id`) as markdown. |
| `update_task` | `criteria?: {index, done}[]`, `status?` | Ticks acceptance criteria and sets `needs_you` / `review` explicitly. Can't set `done`; only the user can. |
| `add_task_note` | `text` | Appends a timestamped line under `## Notes`. |
| `create_task` | `title`, `body?`, `labels?` | Shows a confirmation with the drafted task (same mechanism as `ask_user`). If confirmed, creates it with `source: agent` and a back-reference to the current task. |
| `list_tasks` | `status?` | Ids, titles and statuses, so a planning session can avoid duplicates. |

The tools are offered to every Claude Code session, not just task runs:
`create_task` and `list_tasks` are useful anywhere. `TASKS_NUDGE`
in `pty.rs` gets one extra sentence about `create_task` for follow-ups.

### 9.4 Automatic status

Rules, evaluated per run and applied to the task only when a run is live:

| Signal (already exists) | Run outcome / task status |
|---|---|
| Session spawned for the task | `running` / `in_progress` |
| Agent waiting on the user (`status.rs` attention, `ask_user` pending) | `needs_you` |
| Attention cleared | back to `in_progress` |
| `request_review` called, or `update_task status=review` | `review` |
| Session exits with the branch ahead of base and no review | `review` (work exists, so look at it) |
| Session exits with no commits or changes | `todo`, run `abandoned` |
| Branch merged (detected on refresh) | `merged` / `done` |

Cost per run comes from the per-session usage `agents.rs` already reads. It's
written to the run store when the session ends and shown summed per task.

### 9.5 Frontend

| Area | Change |
|---|---|
| Left sidebar | Add `"backlog"` to `RailTab` in `src/settings/schema.ts`, and a third icon (with the needs-you badge) next to Files and Git in `ProjectView.tsx`. |
| Backlog list | `src/components/Backlog.tsx`, with a `useBacklog(root)` hook in `src/tasks/api.ts` (invoke wrappers and the `tasks://changed` listener). |
| Task and review tabs | A new kind of centre tab next to `FileTab` in `SessionTabs.tsx`, so tasks and reviews take part in tab reordering and ⌘1–9 like other tabs. Rendered by `src/components/TaskView.tsx` (wrapping `MarkdownViewer`) and `src/components/TaskReview.tsx` (wrapping `DiffViewer`). |
| Session tabs | An optional `task` on `SessionTab` (name and status), used for the label and glyph. |
| Right panel | A linked-task card at the top of `AgentTasks.tsx`. |
| Quick capture and import | `src/components/TaskCapture.tsx` and `src/components/TrackerImport.tsx`, built like `TemplatePicker`. |
| Settings | Settings › Integrations (§10.6). |
| Templates | A `task` context group in `src/templates/placeholders.ts`. The existing rule that unknown `{{…}}` is left alone still holds outside task contexts. |
| Shortcuts | Registered in the Settings › Shortcuts registry, with the Ctrl+Shift variants on Windows and Linux. |

## 10. External trackers

### 10.1 Model: linked tasks, not mirroring

An imported issue becomes an ordinary task file that remembers its ticket.
Aditor pulls the ticket's title, description and state, and pushes back only
its own status changes and comments. There is no sync engine, no merging of
edits, and no conflict UI. Ownership is split per field:

| Field | Owner | Direction |
|---|---|---|
| Title, description (`## Upstream`), tracker state (`external.state`) | Tracker | Pulled into Aditor |
| Acceptance criteria, relevant files, notes, labels, priority | Aditor | Local only |
| Aditor's own status changes (started, in review, done) | Aditor | Pushed to the tracker, opt-in per provider |
| Review summary, branch or PR link | Aditor | Posted as a comment |
| Runs, sessions, cost | Aditor | Local to the machine (§7.4) |

Nothing written locally is ever overwritten by a pull, and nothing half-edited
is ever pushed.

### 10.2 Getting issues in

1. **Import by hand.** Backlog **+** › "Import from <provider>…" opens a search
   picker. Choosing issues creates their task files (§7.1 names). Importing
   an issue that already has a file opens that file instead.
2. **Saved queries.** Per project, in Settings › Integrations, for example
   "Linear: assigned to me, label `aditor`" or "GitHub: label `agent-ready`".
   On a refresh (§10.5), new matches become tasks, and matches that closed
   upstream are marked `done` locally (unless a run is live, in which case the
   row shows a "closed upstream" warning instead).

### 10.3 Pulling (refresh)

- `title` and `external.state` are updated from the ticket.
- `## Upstream` is replaced as a whole. If the section is missing (the user
  deleted it), it is added again at the top.
- If the ticket was deleted or access was lost, the task keeps its last
  content and the row shows a warning. Nothing is deleted.
- A ticket's comments are not pulled in v1. Whether they should be is Q7.

### 10.4 Pushing

Opt-in per provider. Each push is triggered by an Aditor transition and is
fire-and-forget: if it fails, it is retried on the next refresh and the row
shows ⚠ until it succeeds.

| Aditor transition | Default push |
|---|---|
| Run started → `in_progress` | Move the ticket to the mapped "in progress" state |
| Approve & push / PR opened → `review` | Move to "in review", and comment with the branch or PR link |
| Approve & merge → `done` | Move to "done", and comment with the summary (criteria, agent notes, commit) |
| Run discarded | Nothing |

### 10.5 When to refresh

A desktop app can't receive webhooks, so Aditor polls:

- when the window gets focus, at most once a minute;
- every N minutes while open (default 5, configurable, 0 to turn off);
- by hand, from Refresh on a row or in the panel header.

Each poll asks only for issues updated since the last sync (GitHub `since`,
Linear `updatedAt` filter, Jira JQL `updated >=`, Plane `updated_at`), so
polling is cheap.

### 10.6 Status mapping, settings and credentials

**Settings › Integrations** has one section per provider: connect or
disconnect, push on/off, saved queries, and the state mapping. Defaults:

```
Aditor        GitHub              Linear        Jira / Plane
in_progress → label in-progress   In Progress   In Progress
review      → PR linked           In Review     In Review
done        → close issue         Done          Done
```

Jira and Plane workflows vary, so their mapping is chosen from the project's
real states, which are fetched when the user connects.

Credentials:

- GitHub reuses `gh auth token` when `gh` is installed and logged in, so there is no new login.
- Linear, Jira and Plane use API tokens stored in the OS keychain, never in
  `settings.json` and never in the repo.
- Requests come from Rust, never from the webview.

### 10.7 Adapter interface

```ts
interface TrackerAdapter {
  id: "github" | "linear" | "jira" | "plane";
  search(query: string): Promise<ExternalIssue[]>;            // import picker, saved queries
  get(ref: string): Promise<ExternalIssue>;                    // title, body, url, state
  changedSince(query: string, since: string): Promise<ExternalIssue[]>;
  states(): Promise<string[]>;                                 // for the mapping UI
  setState(ref: string, state: string): Promise<void>;
  comment(ref: string, markdown: string): Promise<void>;
}
```

Implemented in Rust, with one module per provider under `src-tauri/src/trackers/`.
The frontend only sees `tracker_search`, `tracker_import`, `tracker_refresh`
and `tracker_push`. Order: GitHub Issues → Linear → Jira → Plane.

### 10.8 Cheaper experiment first

Linear, Jira and GitHub all have MCP servers. Before writing adapters, try a
linked task that stores only `external.url`, with the agent reading the ticket
through the provider's MCP server. If that's enough for the read side, adapters
only need to handle pushes (Q4).

## 11. Phasing

### v1: Local backlog and handoff
- Task store, run store, watcher and commands (§7, §9.1)
- Backlog in the left sidebar, quick capture, task tab (§8.2–8.4)
- Start in worktree with `--session-id` and the handoff prompt (§8.5, §8.8, §9.2)
- Session tab glyphs and the right-panel card (§8.6)
- MCP: `get_task`, `update_task`, `add_task_note`, `create_task`, `list_tasks`
- Automatic status (§9.4)
- Review tab: diff, approve & merge, send back, discard (§8.7)

**Done when:** a task written by hand can be started, worked on unattended,
reviewed and merged without the user typing a prompt or a git command, and its
status was correct at every step without being set by hand.

### v2: Better specs and parallel work
- Plan flow, including splitting into subtasks (§8.5)
- Concurrency limit and queue
- Cost per task, run history and resume from the task
- Approve & push, and PR creation (§13.2)
- `verify` run executed and its result shown in the review tab

### v3: External trackers
- The MCP-only experiment (§10.8), to settle Q4
- Adapter interface and GitHub Issues: manual import, refresh, push (§10)
- Settings › Integrations, state mapping, keychain credentials
- Saved queries and background refresh
- Linear, then Jira and Plane

**As built** (`src-tauri/src/trackers/`, `src/trackers/api.ts`,
`TrackerImport.tsx`, `settings/IntegrationsTab.tsx`):

- **Q4 settled without the experiment:** adapters handle the read side too.
  Import, saved queries and the Backlog's titles must work with no agent
  session open, and the agent still reads the ticket, as `## Upstream` in
  its brief. A tracker's MCP server remains an option for agents that want
  the comments (Q7).
- **Adapters** are a Rust trait (`Tracker`), one module per provider, in the
  shape of §10.7 plus `whoami` (the connect check), `get_many` and
  `updated(refs, since)`. Linear asks for every linked ticket in one GraphQL
  request; GitHub and Jira poll linked tickets with one search each; Plane
  reads each project's recently updated issues.
- **Polling:** focus (at most once a minute per project, across tabs and
  windows), every N minutes (default 5), and by hand. Automatic polls ask only
  for what changed since the last one. A manual refresh asks for every ticket,
  so a deleted one is noticed.
- **Pushes** are queued in `~/.aditor/projects/<hash>/trackers.json` when a
  run starts, when Approve & push first pushes (or opens the PR), and on merge
  (by Approve & merge or detected on refresh). They are sent right away when
  the tracker is connected and pushing is on, and dropped otherwise, so a later
  connection never replays old moves. A failed push keeps its error for the
  row's ⚠, blocks the task's later pushes, and is retried on the next refresh.
  "Dismiss sync warning" drops it.
- **Mapping:** GitHub has no workflow states, so its mapping uses actions:
  `close`, `open`, or `label:<name>`. Moving to a label removes the other mapped
  labels. The default is `label:in-progress`, nothing on review (the comment
  links the PR), and `close` on done. Plane has no "In Review" by default, so
  that one starts empty too. On connect, a default the tracker has no state
  for is cleared.
- **Closed upstream** marks *any* linked task done, not only saved-query
  matches, unless a run is live (then the row warns instead).
- **`external.synced`** moves only when a pull changed something, so polling
  doesn't churn the file in git.
- **Saved queries** are per project in `settings.json` (`trackerQueries`).
  They belong to the user, not the repo ("assigned to me" means you).
  Query syntax: GitHub search qualifiers; Linear and Plane take
  `key:value` filters plus words; Jira takes JQL or words.
- **Credentials:** the OS keychain via the `keyring` crate (service `Aditor`,
  account `tracker:<provider>`). GitHub uses `gh auth token` unless a token is
  saved.

## 12. Agent support

All of v1 depends on Claude Code: MCP tools, `--session-id`, resume and usage.
For opencode, Start still works (worktree plus the prompt passed on spawn) and
the task shows `in_progress` until the session exits, then `review` if the branch has
changes. Notes, criteria ticking and `create_task` are unavailable, and the Backlog panel
says so, as `AgentTasks.tsx` already does for the Tasks tab. Tracker sync
doesn't depend on the agent.

## 13. Related features (later)

1. **Parallel runs view:** every live task run in one grid with its state,
   last line of output and cost. Click to focus the tab.
2. **PR from task:** open a PR whose title and description come from the task,
   the agent's notes and the criteria. Link it into the run and, for linked
   tasks, the ticket.
3. **Alternative runs:** start the same task twice (for example, different models or
   prompts) and choose the better diff in review.
4. **Unattended mode:** start a queue of tasks before leaving and get notified (existing
   notifications) only for `needs_you` and `review`.
5. **Retrospective stats:** cost and time per task and per label, and how often a
   task needed "send back".
6. **Board view:** the same Backlog as columns, in a centre tab, if the list
   turns out not to be enough.

## 14. Risks

| Risk | Mitigation |
|---|---|
| Scope creep into a project management tool | Non-goals in §4. Judge each addition by whether it improves the handoff or the review. |
| Concurrent writes to a task file (user, agent, Aditor, refresh) | Write through one path with a modification-time check (§9.1). Refresh only touches `title`, `external` and `## Upstream`. |
| Machine-specific data leaking into git | Runs live in the home folder (§7.4). Task files hold no paths or session ids. |
| Teammates importing the same ticket | Deterministic file names for linked tasks (§7.1). |
| Worktrees and branches pile up | Merge and discard clean up. A "clean finished runs" action in the panel. |
| Unattended runs with broad permissions | Runs use the user's normal Claude Code permission mode. No new auto-approval. Make the mode visible on Start. |
| Spawn-time prompt length / shell quoting | Arguments are passed as an argv array, not a shell line, so quoting isn't an issue. Check Windows command-line length limits and fall back to a prompt file the agent is told to read. |
| Tracker APIs and workflows vary | Push-only for status, user-mapped states, no field-level sync. |
| Leaking tracker credentials | Keychain only. Requests from Rust only. Never written to settings or the repo. |
| Rate limits and failures on tracker APIs | Incremental `changedSince` polls, back off on 429, failures shown per row and never blocking. |

## 15. Open questions

- **Q1.** Default store: in the repo (`.aditor/tasks/`, shared) or in the
  home folder (private)? The leaning is in the repo, with a one-click "keep private" that adds
  a gitignore entry.
- **Q2.** Should `done` tasks be archived (moved to `.aditor/tasks/done/`) to keep
  the folder scannable, or stay put with the status filtering them out?
- **Q3.** Merge strategy on approve: fast-forward only, merge commit, or squash. Make it a
  per-project setting?
- **Q4.** ~~Can external MCP servers (Linear, Jira, GitHub) plus a stored URL
  replace adapters for the *read* side, leaving Aditor to handle only pushes?~~
  No: import, saved queries and refresh need the read side without a session.
  See §11, v3.
- **Q5.** Should a task's runs be allowed to start from a base other than the
  current HEAD, for example a chosen branch?
- **Q6.** Final name: Backlog, Work or Issues.
- **Q7.** Should ticket comments be pulled into the task (read-only), so that
  review feedback given in the tracker reaches the agent?
- **Q8.** When the repo is shared and a ticket closes upstream, should every
  teammate's Aditor mark it done, or only the one that ran it? *As built:*
  every teammate whose tracker is connected marks it done. Each makes the
  same edit to the same file, so the commits don't conflict.
