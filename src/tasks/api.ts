import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { FileDiff } from "../git/api";
import type { FsChanged } from "../fs/api";
import type { WorktreeInfo } from "../worktree/api";
import { fillTask, section, type TaskContext } from "../templates/placeholders";

/** Where a task stands; see the PRD's §7.3. */
export type TaskStatus = "todo" | "in_progress" | "needs_you" | "review" | "done" | "abandoned";

export type Priority = "low" | "normal" | "high";

/** One attempt at a task: a worktree, a branch and a Claude Code session. */
export interface Run {
  session: string;
  agent: string;
  branch: string;
  base: string;
  baseCommit?: string;
  worktree: string;
  started: string;
  ended?: string;
  outcome: "running" | "needs_you" | "review" | "merged" | "abandoned";
  /** What it has cost: recorded when it ended, or so far while it runs. */
  costUsd?: number;
  verify?: Verify;
  /** `<remote>/<branch>`, once pushed. */
  pushed?: string;
  prUrl?: string;
  /** Its session is open in Aditor now. */
  live: boolean;
  /** Its worktree is still on disk: it can be resumed and reviewed. */
  present: boolean;
}

/** The task's verify configuration, run against a run's worktree. */
export interface Verify {
  name: string;
  state: "running" | "passed" | "failed" | "error";
  exitCode?: number;
  started: string;
  ended?: string;
  /** The worktree's HEAD when it started. */
  head?: string;
  output: string;
}

export interface Criterion {
  text: string;
  done: boolean;
  /** Its place among all the body's checkboxes: what a tick sends. */
  at: number;
}

/** A task file in `.aditor/tasks/`, with this machine's runs of it. */
export interface Task {
  id: string;
  title: string;
  status: TaskStatus;
  priority: Priority;
  labels: string[];
  created: string | null;
  updated: string | null;
  source: string;
  verify: string | null;
  parent: string | null;
  url: string | null;
  externalRef: string | null;
  /** github | linear | jira | plane, for a task linked to a ticket. */
  provider: string | null;
  /** The tracker's own state, as last pulled. */
  externalState: string | null;
  synced: string | null;
  /** Absolute path of the task file. */
  file: string;
  body: string;
  criteria: Criterion[];
  runs: Run[];
}

/** A start waiting for a slot. */
export interface Queued {
  id: string;
  mode: string;
  queued: string;
}

/** A linked task's sync with its ticket, when there is something to say. */
export interface SyncView {
  /** Transitions waiting to be pushed. */
  pending: number;
  /** Some have not been tried yet. */
  fresh: boolean;
  /** Why the last push failed. */
  error: string | null;
  /** The ticket is gone, or closed upstream while a run is going. */
  warning: string | null;
  /** A refresh is pulling it now. */
  syncing: boolean;
}

interface Listing {
  tasks: Task[];
  sync: Record<string, SyncView>;
  /** A refresh from the trackers is going. */
  refreshing: boolean;
  /** Task id -> the session running it now. */
  live: Record<string, string>;
  /** Starts waiting for a slot, oldest first. */
  queued: Queued[];
  /** Tasks a planning session is open on. */
  planning: string[];
}

export interface Draft {
  title: string;
  body?: string;
  labels?: string[];
  priority?: Priority;
}

export interface Patch {
  title?: string;
  status?: TaskStatus;
  priority?: Priority;
  labels?: string[];
  verify?: string;
  /** Tick or untick the `at`th checkbox of the body. */
  check?: { at: number; done: boolean };
}

export interface Started {
  worktree: WorktreeInfo;
  sessionId: string;
  task: Task;
}

/** What a Start came to: a run to spawn, or a place in the queue. */
export interface StartOutcome {
  started: Started | null;
  queued: number | null;
}

export interface Pushed {
  message: string;
  prUrl: string | null;
  /** Where to open a pull request by hand, when Aditor could not. */
  compareUrl: string | null;
}

/** One configuration of a verify chain, as a shell line. */
export interface VerifyStep {
  name: string;
  script: string;
  cwd: string;
  env: Record<string, string>;
}

export interface ReviewFile {
  path: string;
  status: "added" | "modified" | "deleted" | "renamed";
  added: number;
  removed: number;
  diff: FileDiff;
}

export interface Review {
  run: Run;
  files: ReviewFile[];
  commits: number;
  uncommitted: boolean;
  truncated: boolean;
  live: boolean;
  /** The worktree's HEAD now. */
  head: string | null;
}

/** `tasks://changed`: a project's tasks or runs moved. */
const TASKS_CHANGED = "tasks://changed";

/** What `taskStart` rejects with when the task's branch is left from a run. */
export const BRANCH_EXISTS = "BRANCH_EXISTS:";

export const tasksList = (root: string) => invoke<Listing>("tasks_list", { root });
export const taskCreate = (root: string, draft: Draft) => invoke<Task>("task_create", { root, draft });
export const taskUpdate = (root: string, id: string, patch: Patch) =>
  invoke<Task>("task_update", { root, id, patch });
export const taskDelete = (root: string, id: string) => invoke<void>("task_delete", { root, id });
/** Starts now, or queues behind `limit` runs at work already (0: no limit). */
export const taskStart = (root: string, id: string, mode: "auto" | "reuse" | "fresh", limit: number) =>
  invoke<StartOutcome>("task_start", { root, id, mode, limit });
/** The queue's next start, if a slot is free. */
export const taskStartNext = (root: string, limit: number) =>
  invoke<Started | null>("task_start_next", { root, limit });
export const taskUnqueue = (root: string, id: string) => invoke<void>("task_unqueue", { root, id });

// A run is picked by its session; none is the latest.
export const taskReview = (root: string, id: string, session: string | null) =>
  invoke<Review>("task_review", { root, id, session });
export const taskMerge = (root: string, id: string, session: string | null) =>
  invoke<string>("task_merge", { root, id, session });
export const taskCleanup = (root: string, id: string, session: string | null, discard: boolean) =>
  invoke<string>("task_cleanup", { root, id, session, discard });
/** "answered", "typed", or "exited" -- then it is the caller's to resume. */
export const taskSendBack = (root: string, id: string, session: string | null, feedback: string) =>
  invoke<"answered" | "typed" | "exited">("task_send_back", { root, id, session, feedback });
export const taskPush = (root: string, id: string, session: string | null, pr: boolean) =>
  invoke<Pushed>("task_push", { root, id, session, pr });
export const taskVerify = (root: string, id: string, session: string | null, name: string, steps: VerifyStep[]) =>
  invoke<void>("task_verify", { root, id, session, name, steps });
export const taskVerifyStop = (root: string, id: string, session: string | null) =>
  invoke<void>("task_verify_stop", { root, id, session });

export const STATUS_GLYPH: Record<TaskStatus, string> = {
  todo: "○",
  in_progress: "◐",
  needs_you: "●",
  review: "◇",
  done: "✓",
  abandoned: "⊘",
};

export const STATUS_LABEL: Record<TaskStatus, string> = {
  todo: "To do",
  in_progress: "In progress",
  needs_you: "Needs you",
  review: "In review",
  done: "Done",
  abandoned: "Abandoned",
};

/** The Backlog's groups, in the order it shows them. */
export const GROUPS: TaskStatus[] = ["needs_you", "in_progress", "review", "todo", "done", "abandoned"];

export const latestRun = (t: Task): Run | null => t.runs[t.runs.length - 1] ?? null;

/** Run `session` of `t`, else its latest. */
export const runOf = (t: Task, session: string | null | undefined): Run | null =>
  (session ? t.runs.find((r) => r.session === session) : null) ?? latestRun(t);

/** A run that is done with: merged or discarded. */
export const settled = (r: Run) => r.outcome === "merged" || r.outcome === "abandoned";

/** Everything the task's runs have cost so far, when any recorded one. */
export function costOf(t: Task): number | null {
  const costs = t.runs.map((r) => r.costUsd).filter((c): c is number => typeof c === "number");
  return costs.length ? costs.reduce((a, b) => a + b, 0) : null;
}

export const formatCost = (usd: number) => `$${usd < 10 ? usd.toFixed(2) : usd.toFixed(1)}`;

/** A task's tab in the centre strip, beside sessions and files. */
export const TASK_TAB = "aditor-task:";
export const REVIEW_TAB = "aditor-review:";
export const isTaskTab = (p: string | null | undefined): boolean =>
  !!p && (p.startsWith(TASK_TAB) || p.startsWith(REVIEW_TAB));

/** The prompt a task's run starts with, unless the user wrote their own. */
export const DEFAULT_TASK_PROMPT = `You are implementing task {{task.id}}: **{{task.title}}**. The full brief is below.

You are on a branch of your own, in a git worktree. Work through the brief without stopping to check in; ask with \`ask_user\` only if you are truly blocked.

- Tick off the acceptance criteria with the aditor \`update_task\` tool as you meet them.
- Leave anything a reviewer should know with \`add_task_note\`.
- File unrelated problems you notice with \`create_task\` instead of fixing them.
- When you are done, verify the change: run the task's verify configuration ({{task.verify}}) with \`start_run\`, or the tests that cover it if that is none. Commit your work on this branch, then call \`request_review\` with a short summary.

{{task}}`;

/** The prompt a planning session starts with: write the spec, not the code. */
export const DEFAULT_PLAN_PROMPT = `You are planning backlog task {{task.id}}: **{{task.title}}**, so that a coding agent can later implement it on its own without asking anything. Do not implement it, and do not change any file but the task's.

The task file is {{task.file}}; it reads as below.

1. Read the task, then explore the code it touches until you know what the change involves.
2. Ask the user with \`ask_user\` about anything the code cannot tell you: one question at a time, with concrete options.
3. Rewrite the task file's body in place, with these sections: ## Goal (what is true when it is done, in one or two sentences), ## Context (why, decisions already made, links), ## Acceptance criteria (concrete, checkable \`- [ ]\` items), ## Relevant files (one path per item), ## Out of scope. Leave the frontmatter and ## Notes as they are. If the file has an ## Upstream section, it belongs to the ticket: leave it untouched and write yours below it.
4. If a run configuration checks this work (\`list_runs\` lists them), set it as the task's verify configuration with \`update_task\`.
5. If the task is too big for one run, propose a split with \`ask_user\`. File each piece the user accepts with \`create_task\`, with a full body in the same sections, and say in this task's Context what went where.
6. Stop once the spec is written, and tell the user it is ready. Leave the task's status as it is.

{{task}}`;

export function taskContext(t: Task): TaskContext {
  return {
    task: `# ${t.title}\n\n${t.body.trim()}`,
    "task.title": t.title,
    "task.id": t.id,
    "task.criteria": section(t.body, "acceptance criteria"),
    "task.verify": t.verify ?? "none",
    "task.url": t.url ?? "",
    "task.file": t.file,
  };
}

export const taskPrompt = (template: string | null, t: Task) =>
  fillTask(template ?? DEFAULT_TASK_PROMPT, taskContext(t));

export const planPrompt = (template: string | null, t: Task) =>
  fillTask(template ?? DEFAULT_PLAN_PROMPT, taskContext(t));

/**
 * The project's backlog, kept current: re-read when Aditor changes a task or a
 * run (`tasks://changed`), and when the task files change on disk -- an edit by
 * hand, by an agent, or a `git pull` (`fs://changed`).
 */
export function useBacklog(root: string | null) {
  const [tasks, setTasks] = useState<Task[]>([]);
  const [live, setLive] = useState<Record<string, string>>({});
  const [queued, setQueued] = useState<Queued[]>([]);
  const [planning, setPlanning] = useState<string[]>([]);
  const [sync, setSync] = useState<Record<string, SyncView>>({});
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [token, setToken] = useState(0);
  const refresh = useCallback(() => setToken((t) => t + 1), []);

  useEffect(() => {
    if (!root) return;
    let stale = false;
    tasksList(root)
      .then((l) => {
        if (stale) return;
        setTasks(l.tasks);
        setLive(l.live);
        setQueued(l.queued);
        setPlanning(l.planning);
        setSync(l.sync);
        setRefreshing(l.refreshing);
        setError(null);
      })
      .catch((e) => !stale && setError(String(e)));
    return () => {
      stale = true;
    };
  }, [root, token]);

  useEffect(() => {
    if (!root) return;
    const dir = `${root}/.aditor/tasks`;
    let timer: number | undefined;
    const bump = () => {
      window.clearTimeout(timer);
      timer = window.setTimeout(refresh, 120);
    };
    const unTasks = listen<{ root: string }>(TASKS_CHANGED, ({ payload }) => {
      if (payload.root === root) bump();
    });
    const unFs = listen<FsChanged>("fs://changed", ({ payload }) => {
      if (payload.paths.some((p) => p === dir || p.startsWith(`${dir}/`))) bump();
    });
    return () => {
      window.clearTimeout(timer);
      void unTasks.then((u) => u());
      void unFs.then((u) => u());
    };
  }, [root, refresh]);

  const byId = useMemo(() => new Map(tasks.map((t) => [t.id, t])), [tasks]);
  return { tasks, byId, live, queued, planning, sync, refreshing, error, refresh, version: token };
}
