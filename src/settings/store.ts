import { useSyncExternalStore } from "react";
import { emit, emitTo, listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { settingsRead, settingsWrite } from "./api";
import { clearLegacy, hasLegacy, readLegacy } from "./legacy";
import {
  DEFAULTS,
  PROVIDERS,
  type Integration,
  type Provider,
  type SavedQuery,
  type Settings,
} from "./schema";
import { DEFAULT_TEMPLATES, TEMPLATE_SEED, type PromptTemplate } from "../templates/registry";

/**
 * The settings document, in memory.
 *
 * A module store rather than context, for the same reason `shortcuts/store.ts`
 * is one: the things that read it are not all components. `projects.ts` is a
 * plain module, and the shortcut keymap is consulted from inside an xterm key
 * handler where going through React would be absurd.
 *
 * Reads are synchronous against this snapshot, which is what lets every
 * existing call site stay as it was. That is only sound because `hydrate()`
 * runs to completion before React mounts -- see `main.tsx`.
 */

let current: Settings = DEFAULTS;
let hydrated = false;

const listeners = new Set<() => void>();

/** Long enough to coalesce a drag or a burst of typing, short enough to feel
 * instant if the app is quit straight after. */
const WRITE_DEBOUNCE_MS = 300;
let timer: number | undefined;
let pending = false;
/**
 * Every field this window has set since it loaded, so a peer's document
 * adopted at startup (see `syncWithPeers`) cannot undo them.
 */
let own: Partial<Settings> = {};

export const settings = (): Settings => current;

export function subscribe(fn: () => void): () => void {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

/** Re-renders on every change. For the settings dialog. */
export const useSettings = (): Settings =>
  useSyncExternalStore(subscribe, settings, settings);

/**
 * Subscribe to one field.
 *
 * `useSettings` re-renders on any change at all, which is right inside the
 * settings dialog and wrong outside it -- App would re-render the file tree on
 * every keystroke typed into a template body. Select a primitive and
 * `useSyncExternalStore` compares it and bails out.
 */
export function useSetting<T>(select: (s: Settings) => T): T {
  const read = () => select(current);
  return useSyncExternalStore(subscribe, read, read);
}

/**
 * Merge `next` into the document and schedule a write.
 *
 * Shallow at the top level: a caller replacing `templates` or `projects` passes
 * the whole new value, the way a reducer would. `patchLayout` exists because
 * `layout` is the one field where partial updates are the normal case.
 */
export function patch(next: Partial<Settings>): void {
  current = { ...current, ...next };
  own = { ...own, ...next };
  for (const fn of listeners) fn();
  schedule();
  void emit(CHANGED, { from: self, next } satisfies Change).catch(() => {});
}

export function patchLayout(next: Partial<Settings["layout"]>): void {
  patch({ layout: { ...current.layout, ...next } });
}

// ------------------------------------------------------------ other windows ---

/**
 * Settings and the template picker are windows of their own, each with its own
 * copy of this module. Every change is broadcast as the fields it set, and
 * every other window merges those into its snapshot -- so they agree, and a
 * debounced write from any of them saves the same document rather than a
 * stale one.
 *
 * Fields, not the whole document: two windows changing different fields at
 * once would otherwise each overwrite the other's change with their own copy.
 */
const CHANGED = "settings://changed";

interface Change {
  from: string;
  next: Partial<Settings>;
}

/**
 * A window that has just loaded asks its peers for anything they have not
 * written yet: it read the disk, and a change still inside another window's
 * write debounce is not there.
 */
const HELLO = "settings://hello";
/** The answer to `HELLO`, sent to the asking window only. */
const SNAPSHOT = "settings://snapshot";

interface Snapshot {
  value: Settings;
}

const self = getCurrentWindow().label;

/**
 * Follow changes made in other windows. `onChange` runs after the snapshot is
 * updated, for readers that keep a derived copy -- the shortcut keymap.
 *
 * Adopting does not schedule a write: the window that made the change is
 * already writing it.
 */
export function syncWithPeers(onChange: () => void): void {
  const adopt = (value: Settings) => {
    current = value;
    for (const fn of listeners) fn();
    onChange();
  };
  void listen<Change>(CHANGED, ({ payload }) => {
    if (payload.from === self) return;
    adopt({ ...current, ...payload.next });
  });
  void listen<{ from: string }>(HELLO, ({ payload }) => {
    if (payload.from === self || !pending) return;
    void emitTo(payload.from, SNAPSHOT, { value: current } satisfies Snapshot).catch(() => {});
  });
  // This window's own listener: a global one would take every answer meant
  // for any window that said hello (see App's TEMPLATES_INSERT).
  void getCurrentWindow()
    .listen<Snapshot>(SNAPSHOT, ({ payload }) => adopt({ ...payload.value, ...own }))
    .then(() => emit(HELLO, { from: self }))
    .catch(() => {});
}

function schedule(): void {
  pending = true;
  window.clearTimeout(timer);
  timer = window.setTimeout(() => void flush(), WRITE_DEBOUNCE_MS);
}

/** Force any pending write out. Called on the way out of the page. */
export async function flush(): Promise<void> {
  window.clearTimeout(timer);
  if (!pending) return;
  pending = false;
  const snapshot = current;
  try {
    await settingsWrite(snapshot);
  } catch (e) {
    // Losing a window size is not worth interrupting anyone over, and the next
    // change will try again.
    console.error("could not save settings", e);
  }
}

/**
 * Load the document, once, before anything reads it.
 *
 * Never rejects. A settings file that cannot be read is a reason to start from
 * defaults, not a reason the app fails to open.
 */
export async function hydrate(): Promise<void> {
  if (hydrated) return;
  hydrated = true;

  let stored: unknown = null;
  try {
    stored = await settingsRead();
  } catch (e) {
    console.error("could not read settings; starting from defaults", e);
  }

  // Nothing on disk and something in the webview's store: this install predates
  // the move to ~/.aditor. Lift it, write it, and empty the old store -- but
  // only after the write lands, so a failure here loses nothing.
  const lifting = stored === null && hasLegacy();
  const raw = lifting ? readLegacy() : stored;

  const { value, changed } = normalize(raw);
  current = value;

  if (changed || lifting) {
    try {
      await settingsWrite(current);
      if (lifting) clearLegacy();
    } catch (e) {
      console.error("could not save settings", e);
    }
  }

  window.addEventListener("beforeunload", () => void flush());
}

// ------------------------------------------------------------- normalising ---

const isObject = (v: unknown): v is Record<string, unknown> =>
  typeof v === "object" && v !== null && !Array.isArray(v);

/**
 * Take whatever was on disk down to something that satisfies `Settings`.
 *
 * `settings.json` is a file people are invited to open, so every field is
 * checked rather than trusted. `changed` says whether the result differs from
 * what we read, which is what decides if hydration writes back.
 */
export function normalize(raw: unknown): { value: Settings; changed: boolean } {
  const src = isObject(raw) ? raw : {};
  let changed = !isObject(raw);

  const layout = isObject(src.layout) ? src.layout : {};
  const notifications = isObject(src.notifications) ? src.notifications : {};
  const voice = isObject(src.voice) ? src.voice : {};
  const value: Settings = {
    version: DEFAULTS.version,
    shortcuts: isObject(src.shortcuts) ? (src.shortcuts as Settings["shortcuts"]) : DEFAULTS.shortcuts,
    templates: templateList(src.templates),
    templatesSeed: typeof src.templatesSeed === "number" ? src.templatesSeed : -1,
    recents: Array.isArray(src.recents)
      ? (src.recents as Settings["recents"]).filter((r) => typeof r?.path === "string")
      : DEFAULTS.recents,
    projects: isObject(src.projects) ? (src.projects as Settings["projects"]) : DEFAULTS.projects,
    openTabs: Array.isArray(src.openTabs)
      ? src.openTabs.filter((t): t is string => typeof t === "string")
      : DEFAULTS.openTabs,
    activeTab: typeof src.activeTab === "string" ? src.activeTab : null,
    lastAgent: typeof src.lastAgent === "string" ? src.lastAgent : null,
    layout: {
      splitFraction:
        typeof layout.splitFraction === "number"
          ? layout.splitFraction
          : DEFAULTS.layout.splitFraction,
      railWidth:
        typeof layout.railWidth === "number"
          ? layout.railWidth
          : DEFAULTS.layout.railWidth,
      railTab:
        layout.railTab === "files" || layout.railTab === "git" || layout.railTab === "backlog"
          ? layout.railTab
          : DEFAULTS.layout.railTab,
      insightOpen:
        typeof layout.insightOpen === "boolean"
          ? layout.insightOpen
          : DEFAULTS.layout.insightOpen,
      insightWidth:
        typeof layout.insightWidth === "number"
          ? layout.insightWidth
          : DEFAULTS.layout.insightWidth,
      insightTab:
        layout.insightTab === "info" ||
        layout.insightTab === "tasks" ||
        layout.insightTab === "subagents"
          ? layout.insightTab
          : DEFAULTS.layout.insightTab,
      diffLayout:
        layout.diffLayout === "split" || layout.diffLayout === "unified"
          ? layout.diffLayout
          : DEFAULTS.layout.diffLayout,
      diffDisplay:
        layout.diffDisplay === "pane" || layout.diffDisplay === "window"
          ? layout.diffDisplay
          : DEFAULTS.layout.diffDisplay,
      fileDisplay:
        layout.fileDisplay === "pane" ||
        layout.fileDisplay === "window" ||
        layout.fileDisplay === "tab"
          ? layout.fileDisplay
          : DEFAULTS.layout.fileDisplay,
      sections: sectionState(layout.sections),
    },
    keyboardMode:
      src.keyboardMode === "standard" || src.keyboardMode === "vim"
        ? src.keyboardMode
        : DEFAULTS.keyboardMode,
    appearance:
      src.appearance === "system" || src.appearance === "fixed"
        ? src.appearance
        : DEFAULTS.appearance,
    theme: themeId(src.theme, DEFAULTS.theme),
    systemLight: themeId(src.systemLight, DEFAULTS.systemLight),
    systemDark: themeId(src.systemDark, DEFAULTS.systemDark),
    terminalFileLinks:
      typeof src.terminalFileLinks === "boolean"
        ? src.terminalFileLinks
        : DEFAULTS.terminalFileLinks,
    compactPackages:
      typeof src.compactPackages === "boolean"
        ? src.compactPackages
        : DEFAULTS.compactPackages,
    notifications: {
      onDone:
        typeof notifications.onDone === "boolean"
          ? notifications.onDone
          : DEFAULTS.notifications.onDone,
      onWaiting:
        typeof notifications.onWaiting === "boolean"
          ? notifications.onWaiting
          : DEFAULTS.notifications.onWaiting,
    },
    voice: {
      model:
        voice.model === "large-v3-turbo-q5_0" || voice.model === "small.en-q5_1"
          ? voice.model
          : DEFAULTS.voice.model,
      language:
        typeof voice.language === "string" && /^(auto|[a-z]{2,3})$/.test(voice.language)
          ? voice.language
          : DEFAULTS.voice.language,
    },
    settingsTab:
      src.settingsTab === "general" ||
      src.settingsTab === "themes" ||
      src.settingsTab === "templates" ||
      src.settingsTab === "shortcuts" ||
      src.settingsTab === "integrations"
        ? src.settingsTab
        : DEFAULTS.settingsTab,
    taskPrompt: typeof src.taskPrompt === "string" && src.taskPrompt.trim() ? src.taskPrompt : null,
    planPrompt: typeof src.planPrompt === "string" && src.planPrompt.trim() ? src.planPrompt : null,
    taskConcurrency:
      typeof src.taskConcurrency === "number" &&
      Number.isInteger(src.taskConcurrency) &&
      src.taskConcurrency >= 0 &&
      src.taskConcurrency <= 20
        ? src.taskConcurrency
        : DEFAULTS.taskConcurrency,
    integrations: integrations(src.integrations),
    trackerQueries: trackerQueries(src.trackerQueries),
    trackerRefreshMinutes:
      typeof src.trackerRefreshMinutes === "number" &&
      Number.isInteger(src.trackerRefreshMinutes) &&
      src.trackerRefreshMinutes >= 0 &&
      src.trackerRefreshMinutes <= 240
        ? src.trackerRefreshMinutes
        : DEFAULTS.trackerRefreshMinutes,
  };

  // Before custom themes, appearance named the theme itself.
  if (src.appearance === "light" || src.appearance === "dark") {
    value.appearance = "fixed";
    value.theme = src.appearance;
    changed = true;
  }

  // `app.shortcuts` became `app.settings` when the panel became a tab. Without
  // this the rebinding is dropped by `sane()` in shortcuts/store.ts and the
  // user silently loses it.
  const overrides = value.shortcuts as Record<string, string | null>;
  if ("app.shortcuts" in overrides) {
    if (!("app.settings" in overrides)) overrides["app.settings"] = overrides["app.shortcuts"];
    delete overrides["app.shortcuts"];
    changed = true;
  }

  // Fold in any built-in added since this document was last seeded. Templates
  // the user deleted stay deleted: only ids above the recorded seed are new.
  if (value.templatesSeed < TEMPLATE_SEED) {
    const known = new Set(value.templates.map((t) => t.id));
    const added = DEFAULT_TEMPLATES.filter((t) => !known.has(t.id));
    if (added.length > 0) value.templates = [...value.templates, ...added];
    value.templatesSeed = TEMPLATE_SEED;
    changed = true;
  }

  return { value, changed };
}

/**
 * Remembered open/closed state per panel band.
 *
 * Only booleans survive, and unknown ids are kept: a band renamed in a later
 * release leaves a stale key, which costs nothing, whereas dropping keys we do
 * not recognise would discard the state of any section not currently mounted.
 */
/** A theme id. Whether it names a theme is `theme.ts`'s question, at use. */
const themeId = (raw: unknown, fallback: string): string =>
  typeof raw === "string" && raw !== "" ? raw : fallback;

function sectionState(raw: unknown): Record<string, boolean> {
  if (!isObject(raw)) return { ...DEFAULTS.layout.sections };
  const out: Record<string, boolean> = {};
  for (const [id, open] of Object.entries(raw)) {
    if (typeof open === "boolean") out[id] = open;
  }
  return out;
}

const str = (v: unknown, fallback: string): string => (typeof v === "string" ? v : fallback);

/** Each tracker's connection, field by field over its defaults. */
function integrations(raw: unknown): Record<Provider, Integration> {
  const src = isObject(raw) ? raw : {};
  const out = {} as Record<Provider, Integration>;
  for (const p of PROVIDERS) {
    const d = DEFAULTS.integrations[p];
    const v = isObject(src[p]) ? src[p] : {};
    const m = isObject(v.mapping) ? v.mapping : {};
    out[p] = {
      connected: typeof v.connected === "boolean" ? v.connected : d.connected,
      account: typeof v.account === "string" ? v.account : null,
      push: typeof v.push === "boolean" ? v.push : d.push,
      mapping: {
        in_progress: str(m.in_progress, d.mapping.in_progress),
        review: str(m.review, d.mapping.review),
        done: str(m.done, d.mapping.done),
      },
      site: str(v.site, d.site),
      email: str(v.email, d.email),
      workspace: str(v.workspace, d.workspace),
    };
  }
  return out;
}

function trackerQueries(raw: unknown): Record<string, SavedQuery[]> {
  if (!isObject(raw)) return {};
  const out: Record<string, SavedQuery[]> = {};
  for (const [root, list] of Object.entries(raw)) {
    if (!Array.isArray(list)) continue;
    out[root] = list.filter(
      (q): q is SavedQuery =>
        isObject(q) && PROVIDERS.includes(q.provider as Provider) && typeof q.query === "string",
    );
  }
  return out;
}

function templateList(raw: unknown): PromptTemplate[] {
  if (!Array.isArray(raw)) return [...DEFAULT_TEMPLATES];
  return raw
    .filter(
      (t): t is PromptTemplate =>
        isObject(t) &&
        typeof t.id === "string" &&
        typeof t.name === "string" &&
        typeof t.body === "string",
    )
    .map((t) => ({ id: t.id, name: t.name, body: t.body }));
}
