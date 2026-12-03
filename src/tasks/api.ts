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
  costUsd?: number;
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
  /** Absolute path of the task file. */
  file: string;
  body: string;
  criteria: Criterion[];
  runs: Run[];
}

interface Listing {
  tasks: Task[];
  /** Task id -> the session running it now. */
  live: Record<string, string>;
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
export const taskStart = (root: string, id: string, mode: "auto" | "reuse" | "fresh") =>
  invoke<Started>("task_start", { root, id, mode });
export const taskReview = (root: string, id: string) => invoke<Review>("task_review", { root, id });
export const taskMerge = (root: string, id: string) => invoke<string>("task_merge", { root, id });
export const taskCleanup = (root: string, id: string, discard: boolean) =>
  invoke<string>("task_cleanup", { root, id, discard });
/** "answered", "typed", or "exited" -- then it is the caller's to resume. */
export const taskSendBack = (root: string, id: string, feedback: string) =>
  invoke<"answered" | "typed" | "exited">("task_send_back", { root, id, feedback });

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

export function taskContext(t: Task): TaskContext {
  return {
    task: `# ${t.title}\n\n${t.body.trim()}`,
    "task.title": t.title,
    "task.id": t.id,
    "task.criteria": section(t.body, "acceptance criteria"),
    "task.verify": t.verify ?? "none",
    "task.url": t.url ?? "",
  };
}

export const taskPrompt = (template: string | null, t: Task) =>
  fillTask(template ?? DEFAULT_TASK_PROMPT, taskContext(t));

/**
 * The project's backlog, kept current: re-read when Aditor changes a task or a
 * run (`tasks://changed`), and when the task files change on disk -- an edit by
 * hand, by an agent, or a `git pull` (`fs://changed`).
 */
export function useBacklog(root: string | null) {
  const [tasks, setTasks] = useState<Task[]>([]);
  const [live, setLive] = useState<Record<string, string>>({});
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
  return { tasks, byId, live, error, refresh, version: token };
}
