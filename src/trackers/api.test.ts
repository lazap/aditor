import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ emit: vi.fn(), emitTo: vi.fn(), listen: vi.fn() }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ label: "test" }) }));

const { describe: describeReport, refLabel } = await import("./api");

const report = { imported: [], updated: 0, closed: 0, pushed: 0, errors: [], skipped: false };

describe("tracker refresh reports", () => {
  it("say nothing when nothing happened", () => {
    expect(describeReport(report)).toBeNull();
  });

  it("say what happened in one line", () => {
    expect(describeReport({ ...report, imported: ["Export to OPML"] })).toBe("Imported “Export to OPML”.");
    expect(describeReport({ ...report, imported: ["a", "b"], updated: 1, closed: 2, pushed: 1 })).toBe(
      "Imported 2 tickets, 1 task updated, 2 closed upstream, 1 change pushed.",
    );
  });

  it("label refs the way each tracker writes them", () => {
    expect(refLabel("github", "142")).toBe("#142");
    expect(refLabel("linear", "ENG-412")).toBe("ENG-412");
  });
});
