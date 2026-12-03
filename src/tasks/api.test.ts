import { describe, expect, it } from "vitest";
import { fillTask, section } from "../templates/placeholders";
import { DEFAULT_TASK_PROMPT, taskPrompt, type Task } from "./api";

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
