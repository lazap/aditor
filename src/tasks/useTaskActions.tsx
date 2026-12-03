import { useCallback } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import type { DialogResult, DialogSpec } from "../components/Modal";
import type { AgentInfo } from "../pty/api";
import { settings } from "../settings/store";
import type { WorktreeInfo } from "../worktree/api";
import {
  BRANCH_EXISTS,
  planPrompt,
  runOf,
  taskCleanup,
  taskCreate,
  taskDelete,
  taskMerge,
  taskPrompt,
  taskPush,
  taskSendBack,
  taskStart,
  taskStartNext,
  taskUnqueue,
  taskUpdate,
  taskVerify,
  taskVerifyStop,
  type Patch,
  type StartOutcome,
  type Started,
  type Task,
  type VerifyStep,
} from "./api";

/** A session to start or show for a task's run. */
export interface TaskSeed {
  /** `plan`: a planning session, writing the spec rather than the code. */
  task: { root: string; id: string; plan?: boolean };
  /** The task's title, for the session tab. */
  title: string;
  /** A new session's id, fixed before it spawns so the run is linked from the start... */
  sessionId?: string;
  /** ...or the session to continue. */
  resume?: string;
  /** Its first message: the handoff prompt, or feedback sent back. */
  prompt?: string;
}

/** What only the window, not one project, can do for a task's run. */
export interface TaskHost {
  /** Open a run's worktree as a project tab with its session, or hand the
   *  session to the tab already open on it. */
  runInWorktree(info: WorktreeInfo, seed: TaskSeed, background: boolean): void;
  /** Show a run's session, reopening its worktree to resume it if need be.
   *  False when the worktree is gone. */
  showRun(worktree: string, seed: TaskSeed): Promise<boolean>;
  /** Close a project tab without asking; its agents stop. */
  closeQuietly(root: string): Promise<void>;
  /** Start a session in a project's own checkout, opening its tab if need be. */
  runInProject(root: string, seed: TaskSeed): void;
}

interface Args {
  /** The project whose backlog this is: a worktree's main checkout. */
  taskRoot: string;
  byId: Map<string, Task>;
  claude: AgentInfo | null;
  host: TaskHost;
  ask(spec: DialogSpec): Promise<DialogResult | null>;
  showToast(text: string, tone?: "info" | "error"): void;
}

const message = (e: unknown) => String(e).replace(/^Error:\s*/, "");

/**
 * The backlog's actions, from the list, a task's tab and its review: the
 * handoff to an agent, and what comes back from it. A run is named by its
 * session; none means the task's latest.
 */
export function useTaskActions({ taskRoot, byId, claude, host, ask, showToast }: Args) {
  const fail = useCallback((e: unknown) => showToast(message(e), "error"), [showToast]);

  const create = useCallback(
    async (title: string, detail: string): Promise<Task> => taskCreate(taskRoot, { title, body: detail }),
    [taskRoot],
  );

  const update = useCallback(
    (id: string, patch: Patch) => void taskUpdate(taskRoot, id, patch).catch(fail),
    [taskRoot, fail],
  );

  /** Spawn a run `task_start` made ready. */
  const launch = useCallback(
    (started: Started, background: boolean) =>
      host.runInWorktree(
        started.worktree,
        {
          task: { root: taskRoot, id: started.task.id },
          title: started.task.title,
          sessionId: started.sessionId,
          prompt: taskPrompt(settings().taskPrompt, started.task),
        },
        background,
      ),
    [taskRoot, host],
  );

  const start = useCallback(
    async (id: string, { background, fresh }: { background: boolean; fresh: boolean }) => {
      if (!claude) {
        showToast("Tasks run in Claude Code, which is not installed.", "error");
        return;
      }
      const limit = settings().taskConcurrency;
      let outcome: StartOutcome;
      try {
        outcome = await taskStart(taskRoot, id, fresh ? "fresh" : "auto", limit);
      } catch (e) {
        const text = message(e);
        if (!text.startsWith(BRANCH_EXISTS)) return fail(e);
        const branch = text.slice(BRANCH_EXISTS.length);
        const r = await ask({
          title: "Start Task",
          body: (
            <>
              Branch <code>{branch}</code> is left from an earlier run of this task.
            </>
          ),
          choices: [
            { id: "reuse", label: "Continue on it", hint: "in its worktree, with the work so far" },
            { id: "fresh", label: "Start fresh", hint: "on a new branch beside it" },
          ],
          initialChoice: "reuse",
          confirm: "Start",
        });
        if (!r) return;
        try {
          outcome = await taskStart(taskRoot, id, r.choice === "fresh" ? "fresh" : "reuse", limit);
        } catch (e2) {
          return fail(e2);
        }
      }
      if (outcome.started) {
        launch(outcome.started, background);
        return;
      }
      showToast(
        `Queued as #${outcome.queued}: ${limit} task run${limit === 1 ? " is" : "s are"} at work already. ` +
          "It starts when a slot frees.",
      );
    },
    [taskRoot, claude, ask, showToast, fail, launch],
  );

  /** The queue's next start, if a slot has freed. */
  const startNext = useCallback(async () => {
    if (!claude) return;
    try {
      const started = await taskStartNext(taskRoot, settings().taskConcurrency);
      if (!started) return;
      // Its turn came while you were doing something else: no focus stolen.
      launch(started, true);
      showToast(`Started “${started.task.title}” from the queue.`);
    } catch (e) {
      fail(e);
    }
  }, [taskRoot, claude, launch, showToast, fail]);

  const unqueue = useCallback((id: string) => void taskUnqueue(taskRoot, id).catch(fail), [taskRoot, fail]);

  /** A planning session on the task, in the project's own checkout. */
  const plan = useCallback(
    (t: Task) => {
      if (!claude) {
        showToast("Planning runs in Claude Code, which is not installed.", "error");
        return;
      }
      host.runInProject(taskRoot, {
        task: { root: taskRoot, id: t.id, plan: true },
        title: `Plan: ${t.title}`,
        sessionId: crypto.randomUUID(),
        prompt: planPrompt(settings().planPrompt, t),
      });
    },
    [taskRoot, claude, host, showToast],
  );

  /** A run's session: its tab, or resumed in its worktree. */
  const openSession = useCallback(
    async (id: string, session?: string | null, prompt?: string) => {
      const t = byId.get(id);
      const run = t && runOf(t, session);
      if (!t || !run) {
        showToast("This task has not been started.", "error");
        return false;
      }
      const ok = await host.showRun(run.worktree, {
        task: { root: taskRoot, id },
        title: t.title,
        resume: run.session,
        prompt,
      });
      if (!ok) showToast(`The run's worktree is gone: ${run.worktree}`, "error");
      return ok;
    },
    [byId, host, taskRoot, showToast],
  );

  /** Approve & merge. Rejects with git's own words when it cannot. */
  const merge = useCallback(
    async (id: string, session: string | null) => {
      const t = byId.get(id);
      const run = t && runOf(t, session);
      const said = await taskMerge(taskRoot, id, run?.session ?? null);
      // The worktree's tab goes first: its agent must not be working in a
      // folder that is about to be removed.
      if (run) await host.closeQuietly(run.worktree);
      const left = await taskCleanup(taskRoot, id, run?.session ?? null, false).catch((e) => message(e));
      showToast(left ? `${said} ${left}` : `${said} The worktree and branch are removed.`);
    },
    [byId, taskRoot, host, showToast],
  );

  /** Approve & push, opening a pull request when `pr`. The worktree stays, for
   *  follow-ups the review asks for. */
  const push = useCallback(
    async (id: string, session: string | null, pr: boolean) => {
      const out = await taskPush(taskRoot, id, session, pr);
      showToast(out.message);
      if (out.prUrl && pr) void openUrl(out.prUrl);
      else if (out.compareUrl) void openUrl(out.compareUrl);
    },
    [taskRoot, showToast],
  );

  const sendBack = useCallback(
    async (id: string, session: string | null, feedback: string) => {
      const how = await taskSendBack(taskRoot, id, session, feedback);
      if (how === "exited") {
        if (!(await openSession(id, session, feedback))) throw new Error("The run's worktree is gone.");
        return;
      }
      showToast("Sent back to the agent.");
    },
    [taskRoot, openSession, showToast],
  );

  const discard = useCallback(
    async (id: string, session: string | null) => {
      const t = byId.get(id);
      const run = t && runOf(t, session);
      if (!t || !run) return;
      const r = await ask({
        title: "Discard Run",
        body: (
          <>
            Remove the worktree and delete <code>{run.branch}</code>, with everything the run did?
            {t.runs.length > 1 ? " The task's other runs are kept." : " The task goes back to To do."}
          </>
        ),
        confirm: "Discard",
        danger: true,
      });
      if (!r) return;
      await host.closeQuietly(run.worktree);
      const left = await taskCleanup(taskRoot, id, run.session, true);
      showToast(left || "Discarded the run.");
    },
    [byId, taskRoot, host, ask, showToast],
  );

  const verify = useCallback(
    (id: string, session: string | null, name: string, steps: VerifyStep[]) =>
      taskVerify(taskRoot, id, session, name, steps),
    [taskRoot],
  );

  const stopVerify = useCallback(
    (id: string, session: string | null) => void taskVerifyStop(taskRoot, id, session).catch(fail),
    [taskRoot, fail],
  );

  const trash = useCallback(
    async (id: string): Promise<boolean> => {
      const t = byId.get(id);
      if (!t) return false;
      const r = await ask({
        title: "Move to Trash",
        body: (
          <>
            Move the task <strong>{t.title}</strong> to the Trash? Its runs are kept on this machine.
          </>
        ),
        confirm: "Move to Trash",
        danger: true,
      });
      if (!r) return false;
      try {
        await taskDelete(taskRoot, id);
        return true;
      } catch (e) {
        fail(e);
        return false;
      }
    },
    [byId, taskRoot, ask, fail],
  );

  return {
    create,
    update,
    start,
    startNext,
    unqueue,
    plan,
    openSession,
    merge,
    push,
    sendBack,
    discard,
    verify,
    stopVerify,
    trash,
  };
}
