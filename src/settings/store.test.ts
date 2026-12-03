import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ emit: vi.fn(), emitTo: vi.fn(), listen: vi.fn() }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ label: "test" }) }));
vi.mock("./api", () => ({ settingsRead: vi.fn(), settingsWrite: vi.fn() }));
vi.mock("./legacy", () => ({ clearLegacy: vi.fn(), hasLegacy: () => false, readLegacy: vi.fn() }));

const { normalize } = await import("./store");

describe("appearance migration", () => {
  it("turns a pinned light or dark into a fixed theme", () => {
    for (const old of ["light", "dark"] as const) {
      const { value, changed } = normalize({ appearance: old });
      expect(value.appearance).toBe("fixed");
      expect(value.theme).toBe(old);
      expect(changed).toBe(true);
    }
  });

  it("keeps system and its pair", () => {
    const { value } = normalize({ appearance: "system", systemLight: "paper", systemDark: "" });
    expect(value.appearance).toBe("system");
    expect(value.systemLight).toBe("paper");
    expect(value.systemDark).toBe("dark");
  });
});

describe("integrations", () => {
  it("fill each tracker field by field over its defaults", () => {
    const { value } = normalize({
      integrations: {
        linear: { connected: true, account: "Ada", push: true, mapping: { review: "Code Review", done: 3 } },
        jira: "nonsense",
      },
    });
    expect(value.integrations.linear).toMatchObject({ connected: true, account: "Ada", push: true });
    expect(value.integrations.linear.mapping).toEqual({
      in_progress: "In Progress",
      review: "Code Review",
      done: "Done",
    });
    expect(value.integrations.jira.connected).toBe(false);
    expect(value.integrations.github.mapping.done).toBe("close");
  });

  it("keep only well-formed saved queries, and a sane refresh interval", () => {
    const { value } = normalize({
      trackerQueries: {
        "/p": [{ provider: "github", query: "label:agent-ready" }, { provider: "trello", query: "x" }, "x"],
        "/q": "nope",
      },
      trackerRefreshMinutes: -4,
    });
    expect(value.trackerQueries).toEqual({ "/p": [{ provider: "github", query: "label:agent-ready" }] });
    expect(value.trackerRefreshMinutes).toBe(5);
  });
});
