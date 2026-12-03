/**
 * Everything Aditor remembers, as one document.
 *
 * This is the shape of `~/.aditor/settings.json`. The Rust side never looks
 * inside it -- `settings.rs` reads and writes an opaque JSON value -- so this
 * file is the only definition of what a setting is, the way
 * `shortcuts/registry.ts` is the only definition of what a shortcut is.
 *
 * Every field has a default here, and `store.ts` merges the file over these
 * rather than trusting it. A settings file is a file people can edit, so it is
 * treated as a suggestion at every level.
 */
import type { CommandId } from "../shortcuts/registry";
import type { DiffLayout } from "../components/DiffViewer";
import { DEFAULT_TEMPLATES, TEMPLATE_SEED, type PromptTemplate } from "../templates/registry";

export interface RecentProject {
  path: string;
  /** Last opened, ms since epoch. Kept so the list can stay sorted. */
  openedAt: number;
}

export interface ProjectState {
  openFile: string | null;
  expandedDirs: string[];
  lastAgent: string | null;
  /**
   * Files the user unlocked for editing. Everything else stays read-only --
   * the agent writes the code -- but a `.env` or a config is the user's to
   * change, and stays unlocked until they lock it again.
   */
  writable: string[];
  /**
   * The run configuration the topbar has selected. Kept here rather than in
   * the project's `run.json`: which one you run is yours, the list is shared.
   */
  lastRunConfig: string | null;
}

/** Where a diff or a file opens: under the terminal, or in a window of its own. */
export type DiffDisplay = "pane" | "window";

/** Where a file opens: as a diff would, or in a tab beside the sessions. */
export type FileDisplay = DiffDisplay | "tab";

/** How the read-only viewers take the keyboard: as-is, or with vim motions. */
export type KeyboardMode = "standard" | "vim";

/**
 * Which theme applies: the light or dark one of a pair, following macOS, or
 * one pinned. Before custom themes this was "system" | "light" | "dark";
 * `store.ts` migrates the old values.
 */
export type Appearance = "system" | "fixed";

/** Which panel the left rail shows. */
export type RailTab = "files" | "git" | "backlog";

/** Which tab the right-hand agent panel shows. */
export type InsightTab = "info" | "tasks" | "subagents";

/** Window furniture: sizes and which panels are open. */
export interface Layout {
  splitFraction: number;
  /** Width of the file-tree rail. Draggable, like `insightWidth`. */
  railWidth: number;
  railTab: RailTab;
  insightOpen: boolean;
  insightWidth: number;
  insightTab: InsightTab;
  diffLayout: DiffLayout;
  diffDisplay: DiffDisplay;
  /** Where a file picked in the tree opens; the git list goes by `diffDisplay`. */
  fileDisplay: FileDisplay;
  /**
   * Collapsible bands in the agent panel: section id -> open.
   *
   * Sparse on purpose. A band the user has never touched is absent, so the
   * default in `Section` still governs it and a later change to that default
   * reaches everyone who never had an opinion.
   */
  sections: Record<string, boolean>;
}

export type SettingsTab = "general" | "themes" | "templates" | "shortcuts" | "integrations";

/** The issue trackers a backlog task can be linked to. */
export type Provider = "github" | "linear" | "jira" | "plane";

export const PROVIDERS: Provider[] = ["github", "linear", "jira", "plane"];

/**
 * Where Aditor moves a linked ticket when its task moves: a state's name in
 * the tracker (on GitHub, `close`, `open` or `label:<name>`). Empty leaves
 * the ticket where it is.
 */
export interface StateMapping {
  in_progress: string;
  review: string;
  done: string;
}

/**
 * One tracker's connection. The secret is not here: it is in the OS keychain,
 * and only Rust reads it. Everything else is, because Rust never reads this
 * file -- it is handed what it needs with each call.
 */
export interface Integration {
  /** Credentials were there when Settings last looked; the keychain decides. */
  connected: boolean;
  /** Whose credentials they are, as the tracker said. */
  account: string | null;
  /** Push Aditor's transitions and summaries to linked tickets. Off by default. */
  push: boolean;
  mapping: StateMapping;
  /** Jira: the site. Plane: the API's base URL, empty for Plane Cloud. */
  site: string;
  /** Jira: the account's email. */
  email: string;
  /** Plane: the workspace's slug. */
  workspace: string;
}

/** A query whose matches become backlog tasks on every refresh. */
export interface SavedQuery {
  provider: Provider;
  query: string;
}

/** The dictation models `voice.rs` offers; keep in step with its `MODELS`. */
export type VoiceModel = "large-v3-turbo-q5_0" | "small.en-q5_1";

/**
 * Voice dictation. Which model is used among those downloaded -- downloading
 * is Settings' business and lives on disk, not here -- and what language to
 * expect, for the models that take more than English.
 */
export interface Voice {
  model: VoiceModel;
  /** An ISO 639-1 code, or "auto" to let Whisper tell. */
  language: string;
}

/** When to tell the user, from outside the tab, that a session wants them. */
export interface Notifications {
  /** The agent finished its turn. */
  onDone: boolean;
  /** The agent is blocked on the user: a permission prompt or a question. */
  onWaiting: boolean;
}

export interface Settings {
  /** Bumped only for a change `store.ts` has to migrate. */
  version: number;
  /** Rebindings: command id -> chord, or null for one the user cleared. */
  shortcuts: Partial<Record<CommandId, string | null>>;
  /** The user's list, seeded from `DEFAULT_TEMPLATES` on first run. */
  templates: PromptTemplate[];
  /**
   * Highest `TEMPLATE_SEED` already folded in. A later release can ship new
   * built-ins without resurrecting the ones this user deleted.
   */
  templatesSeed: number;
  recents: RecentProject[];
  /** Per-project UI state, keyed by canonical workspace path. */
  projects: Record<string, ProjectState>;
  /**
   * The first editor window's project tabs, in order, reopened at launch --
   * each with one fresh agent, never the sessions it had. Windows opened with
   * New Window are not restored.
   */
  openTabs: string[];
  activeTab: string | null;
  /** Agent to offer for a project opened for the first time. */
  lastAgent: string | null;
  layout: Layout;
  keyboardMode: KeyboardMode;
  appearance: Appearance;
  /** Theme id when `appearance` is "fixed". */
  theme: string;
  /** The pair `appearance: "system"` switches between. */
  systemLight: string;
  systemDark: string;
  /** Underline file paths in the agent terminal and open them on click. */
  terminalFileLinks: boolean;
  /** Show a chain of JVM packages in the file tree as one `com.acme.app` row. */
  compactPackages: boolean;
  notifications: Notifications;
  voice: Voice;
  /** Which tab the Settings dialog opens on. */
  settingsTab: SettingsTab;
  /**
   * The prompt a backlog task's run starts with, with its `{{task…}}`
   * placeholders. Null is the built-in one, `DEFAULT_TASK_PROMPT`, so a
   * better default in a later release reaches whoever never changed it.
   */
  taskPrompt: string | null;
  /** The prompt a planning session on a task starts with; null is
   *  `DEFAULT_PLAN_PROMPT`, as with `taskPrompt`. */
  planPrompt: string | null;
  /**
   * How many of a project's task runs may be at work at once; a Start beyond
   * it waits in a queue for a slot. 0 is no limit.
   */
  taskConcurrency: number;
  integrations: Record<Provider, Integration>;
  /**
   * Saved queries per project, keyed like `projects`. Yours, not the team's:
   * "assigned to me" means you.
   */
  trackerQueries: Record<string, SavedQuery[]>;
  /** How often linked tasks and saved queries refresh while Aditor is open; 0 is never. */
  trackerRefreshMinutes: number;
}

export const EMPTY_PROJECT_STATE: ProjectState = {
  openFile: null,
  expandedDirs: [],
  lastAgent: null,
  writable: [],
  lastRunConfig: null,
};

export const DEFAULTS: Settings = {
  version: 1,
  shortcuts: {},
  templates: [...DEFAULT_TEMPLATES],
  templatesSeed: TEMPLATE_SEED,
  recents: [],
  projects: {},
  openTabs: [],
  activeTab: null,
  lastAgent: null,
  layout: {
    splitFraction: 0.55,
    // Keep in step with `--rail-w`, which styles the rail until a drag lands.
    railWidth: 240,
    railTab: "files",
    insightOpen: true,
    insightWidth: 300,
    insightTab: "info",
    diffLayout: "unified",
    diffDisplay: "window",
    fileDisplay: "tab",
    sections: {},
  },
  keyboardMode: "standard",
  appearance: "fixed",
  theme: "dark",
  systemLight: "light",
  systemDark: "dark",
  terminalFileLinks: true,
  compactPackages: true,
  notifications: { onDone: true, onWaiting: true },
  voice: { model: "large-v3-turbo-q5_0", language: "auto" },
  settingsTab: "general",
  taskPrompt: null,
  planPrompt: null,
  taskConcurrency: 3,
  integrations: {
    github: integration({ in_progress: "label:in-progress", review: "", done: "close" }),
    linear: integration({ in_progress: "In Progress", review: "In Review", done: "Done" }),
    jira: integration({ in_progress: "In Progress", review: "In Review", done: "Done" }),
    plane: integration({ in_progress: "In Progress", review: "", done: "Done" }),
  },
  trackerQueries: {},
  trackerRefreshMinutes: 5,
};

function integration(mapping: StateMapping): Integration {
  return { connected: false, account: null, push: false, mapping, site: "", email: "", workspace: "" };
}
