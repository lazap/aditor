import { describe, expect, it } from "vitest";
import { fillTask, section } from "../templates/placeholders";
import { DEFAULT_PLAN_PROMPT, DEFAULT_TASK_PROMPT, planPrompt, runOf, taskPrompt, type Run, type Task } from "./api";

const task: Task = {
  id: "t_7f3k2q",
  title: "Dark mode for the diff viewer",
  status: "todo",
  priority: "normal",
  labels: ["ui"],
  created: null,
  updated: null,
  source: "local",
  verify: null,
  parent: null,
  url: null,
  externalRef: null,
  provider: null,
  externalState: null,
  synced: null,
  file: "/p/.aditor/tasks/dark-mode.md",
  body: "\n## Goal\nFollow the theme.\n\n## Acceptance criteria\n- [ ] Follows the theme\n- [x] No hard-coded colours\n\n## Notes\n",
  criteria: [],
  runs: [],
};

describe("task placeholders", () => {
  it("fill only the task group, leaving other tokens alone", () => {
    const out = fillTask("{{task.id}} {{ task.title }} {{file}} {{?why}} {{task.nope}}", {
      task: "",
      "task.title": "T",
      "task.id": "t_1",
      "task.criteria": "",
      "task.verify": "",
      "task.url": "",
      "task.file": "",
    });
    expect(out).toBe("t_1 T {{file}} {{?why}} {{task.nope}}");
  });

  it("read one section of a body, up to the next heading of its level", () => {
    expect(section(task.body, "acceptance criteria")).toBe(
      "- [ ] Follows the theme\n- [x] No hard-coded colours",
    );
    expect(section(task.body, "relevant files")).toBe("");
    expect(section("# A\n## B\nb\n### C\nc\n## D\n", "b")).toBe("b\n### C\nc");
  });

  it("build the handoff prompt from the task", () => {
    const p = taskPrompt(null, task);
    expect(p).toContain("task t_7f3k2q: **Dark mode for the diff viewer**");
    expect(p).toContain("verify configuration (none)");
    expect(p).toContain("# Dark mode for the diff viewer\n\n## Goal\nFollow the theme.");
    expect(p).not.toContain("{{");
    expect(taskPrompt("Do {{task.criteria}}", task)).toBe(
      "Do - [ ] Follows the theme\n- [x] No hard-coded colours",
    );
    expect(DEFAULT_TASK_PROMPT).toContain("request_review");
  });
});

describe("planning and runs", () => {
  it("build the planning prompt, naming the file to rewrite", () => {
    const p = planPrompt(null, task);
    expect(p).toContain("You are planning backlog task t_7f3k2q");
    expect(p).toContain("The task file is /p/.aditor/tasks/dark-mode.md");
    expect(p).toContain("create_task");
    expect(p).not.toContain("{{");
    expect(DEFAULT_PLAN_PROMPT).toContain("Do not implement it");
  });

  it("pick a run by its session, else the latest", () => {
    const run = (session: string): Run => ({
      session,
      agent: "claude",
      branch: `task/${session}`,
      base: "main",
      worktree: `/wt/${session}`,
      started: "2026-12-02T10:00:00Z",
      outcome: "review",
      live: false,
      present: true,
    });
    const t = { ...task, runs: [run("a"), run("b")] };
    expect(runOf(t, "a")?.session).toBe("a");
    expect(runOf(t, null)?.session).toBe("b");
    expect(runOf(t, "gone")?.session).toBe("b");
    expect(runOf(task, null)).toBeNull();
  });
});
