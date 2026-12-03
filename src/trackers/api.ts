import { useCallback, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { settings, useSetting } from "../settings/store";
import { PROVIDERS, type Integration, type Provider, type SavedQuery } from "../settings/schema";

export { PROVIDERS, type Provider, type SavedQuery };

/** A ticket, as `trackers/mod.rs` hands it over. */
export interface Issue {
  provider: Provider;
  ref: string;
  url: string;
  title: string;
  body: string;
  state: string;
  closed: boolean;
  updated: string | null;
}

export interface Hit {
  issue: Issue;
  /** The task already linked to it. */
  task: string | null;
}

export interface Imported {
  id: string;
  title: string;
  existed: boolean;
}

export interface Report {
  imported: string[];
  updated: number;
  closed: number;
  pushed: number;
  errors: string[];
  skipped: boolean;
}

export interface ConnStatus {
  provider: Provider;
  connected: boolean;
  via: "token" | "gh" | null;
}

/** A connection as Rust takes it: the settings, without the secret. */
export interface Conn {
  provider: Provider;
  site: string;
  email: string;
  workspace: string;
  push: boolean;
  mapping: Integration["mapping"];
}

export const PROVIDER_LABEL: Record<Provider, string> = {
  github: "GitHub",
  linear: "Linear",
  jira: "Jira",
  plane: "Plane",
};

/** What the import picker's search box takes, per tracker. */
export const QUERY_HINT: Record<Provider, string> = {
  github: "Words, #number, or GitHub search: label:bug assignee:@me",
  linear: "Words, ENG-412, or assignee:me label:<name> team:<KEY> state:\"<name>\"",
  jira: "Words, ENG-412, or JQL: project = ENG AND assignee = currentUser()",
  plane: "Words, WEB-12, or project:<KEY> state:\"<name>\"",
};

/** `#142` on GitHub, `ENG-412` elsewhere. */
export const refLabel = (provider: string | null, ref: string) => (provider === "github" ? `#${ref}` : ref);

export function connOf(provider: Provider, over?: Partial<Integration>): Conn {
  const i = { ...settings().integrations[provider], ...over };
  return { provider, site: i.site, email: i.email, workspace: i.workspace, push: i.push, mapping: i.mapping };
}

/** The trackers connected on this machine, as Settings last saw. */
export const connectedConns = (): Conn[] =>
  PROVIDERS.filter((p) => settings().integrations[p].connected).map((p) => connOf(p));

/** A project's saved queries, for the trackers that are connected. */
export const queriesOf = (root: string): SavedQuery[] =>
  (settings().trackerQueries[root] ?? []).filter(
    (q) => q.query.trim() && settings().integrations[q.provider].connected,
  );

export const trackerStatus = () => invoke<ConnStatus[]>("tracker_status");
export const trackerConnect = (conn: Conn, secret: string | null) =>
  invoke<string>("tracker_connect", { conn, secret });
export const trackerDisconnect = (provider: Provider) => invoke<void>("tracker_disconnect", { provider });
export const trackerStates = (root: string | null, conn: Conn) =>
  invoke<string[]>("tracker_states", { root, conn });
export const trackerSearch = (root: string, conn: Conn, query: string) =>
  invoke<Hit[]>("tracker_search", { root, conn, query });
export const trackerImport = (root: string, conn: Conn, refs: string[]) =>
  invoke<Imported[]>("tracker_import", { root, conn, refs });
export const trackerRefresh = (
  root: string,
  opts: { auto: boolean; full: boolean; only?: string | null },
) =>
  invoke<Report>("tracker_refresh", {
    root,
    conns: connectedConns(),
    queries: queriesOf(root),
    auto: opts.auto,
    full: opts.full,
    only: opts.only ?? null,
  });
export const trackerFlush = (root: string) => invoke<Report>("tracker_flush", { root, conns: connectedConns() });
export const trackerDismiss = (root: string, id: string) => invoke<void>("tracker_dismiss", { root, id });

const message = (e: unknown) => String(e).replace(/^Error:\s*/, "");

/** What a refresh did, in a line; null when it is nothing worth a toast. */
export function describe(r: Report): string | null {
  const parts: string[] = [];
  if (r.imported.length === 1) parts.push(`imported “${r.imported[0]}”`);
  else if (r.imported.length > 1) parts.push(`imported ${r.imported.length} tickets`);
  if (r.updated > 0) parts.push(`${r.updated} task${r.updated === 1 ? "" : "s"} updated`);
  if (r.closed > 0) parts.push(`${r.closed} closed upstream`);
  if (r.pushed > 0) parts.push(`${r.pushed} change${r.pushed === 1 ? "" : "s"} pushed`);
  if (parts.length === 0) return null;
  const line = parts.join(", ");
  return line[0].toUpperCase() + line.slice(1) + ".";
}

interface SyncArgs {
  root: string;
  /** The project has tasks linked to a tracker. */
  linked: boolean;
  /** Transitions are waiting that have not been tried yet. */
  freshPending: boolean;
  showToast(text: string, tone?: "info" | "error"): void;
}

/**
 * Keep a project's linked tasks in step with their trackers. A desktop app gets
 * no webhooks, so it polls: when the window gets focus (at most once a minute,
 * which Rust enforces across tabs and windows), every few minutes while open,
 * and by hand. Transitions Aditor queued go out as soon as they are queued.
 */
export function useTrackerSync({ root, linked, freshPending, showToast }: SyncArgs) {
  const minutes = useSetting((s) => s.trackerRefreshMinutes);
  const anyConnected = useSetting((s) => PROVIDERS.some((p) => s.integrations[p].connected));
  const queries = useSetting((s) => (s.trackerQueries[root] ?? []).length);
  const active = anyConnected && (linked || queries > 0);
  const lastError = useRef<string | null>(null);
  const toastRef = useRef(showToast);
  toastRef.current = showToast;

  const run = useCallback(
    async (opts: { auto: boolean; full: boolean; only?: string | null }) => {
      try {
        const r = await trackerRefresh(root, opts);
        if (r.skipped) {
          if (!opts.auto) toastRef.current("A refresh is going already.");
          return;
        }
        const said = describe(r);
        // Only a new error is worth interrupting for when nobody asked.
        const err = r.errors.join(" ");
        if (err && (!opts.auto || err !== lastError.current)) toastRef.current(err, "error");
        lastError.current = err || null;
        if (said) toastRef.current(said);
        else if (!opts.auto && !err) toastRef.current("Up to date with the trackers.");
      } catch (e) {
        const err = message(e);
        if (!opts.auto || err !== lastError.current) toastRef.current(err, "error");
        lastError.current = err;
      }
    },
    [root],
  );

  // On opening the project, and every `minutes` after.
  useEffect(() => {
    if (!active) return;
    void run({ auto: true, full: false });
    if (minutes <= 0) return;
    const timer = window.setInterval(() => void run({ auto: true, full: false }), minutes * 60_000);
    return () => window.clearInterval(timer);
  }, [active, minutes, run]);

  useEffect(() => {
    if (!active) return;
    const onFocus = () => void run({ auto: true, full: false });
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [active, run]);

  // A run started, a branch pushed, work merged: tell the ticket now.
  useEffect(() => {
    if (!freshPending || !anyConnected) return;
    const timer = window.setTimeout(() => {
      void trackerFlush(root)
        .then((r) => {
          if (r.errors.length) toastRef.current(r.errors.join(" "), "error");
        })
        .catch((e) => toastRef.current(message(e), "error"));
    }, 400);
    return () => window.clearTimeout(timer);
  }, [freshPending, anyConnected, root]);

  return {
    /** Everything, deleted tickets included: the header's ⟳. */
    refresh: useCallback(() => void run({ auto: false, full: true }), [run]),
    /** One task's ticket: its row's Refresh. */
    refreshTask: useCallback((id: string) => void run({ auto: false, full: true, only: id }), [run]),
  };
}
