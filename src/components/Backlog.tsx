import { useEffect, useMemo, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { ContextMenu, type MenuAt, type MenuItem } from "./ContextMenu";
import { chordFor } from "../shortcuts/store";
import { formatChord } from "../shortcuts/keys";
import {
  costOf,
  formatCost,
  GROUPS,
  STATUS_GLYPH,
  STATUS_LABEL,
  type SyncView,
  type Task,
  type TaskStatus,
} from "../tasks/api";
import { PROVIDER_LABEL, PROVIDERS, refLabel, type Provider } from "../trackers/api";

/** What a row's ⚠ says, if anything. */
export function syncWarning(v: SyncView | undefined): string | null {
  if (!v) return null;
  if (v.error) return `Not pushed to the ticket yet: ${v.error}`;
  return v.warning;
}

/** The step a task's row offers as its one button. */
type Step = "start" | "review" | "session";

function nextStep(t: Task, live: boolean, queued: boolean): Step | null {
  if (queued) return null;
  if (t.status === "review") return "review";
  if (live || t.status === "in_progress" || t.status === "needs_you") return "session";
  if (t.status === "todo" || t.status === "abandoned") return "start";
  return null;
}

const STEP_LABEL: Record<Step, string> = { start: "Start", review: "Review", session: "Open session" };

interface Props {
  tasks: Task[];
  /** Task id -> its session running now. */
  live: Record<string, string>;
  error: string | null;
  /** The task whose tab is on screen, highlighted here. */
  selected: string | null;
  /** Bumped to put the keyboard in the list. */
  focusToken: number;
  /** Tasks waiting for a slot to start in, oldest first. */
  queued: string[];
  /** Tasks a planning session is open on. */
  planning: string[];
  /** Claude Code is what runs a task; without it, Start is offered disabled. */
  canStart: boolean;
  /** Linked tasks' sync with their tickets, by task id. */
  sync: Record<string, SyncView>;
  /** A refresh from the trackers is going. */
  refreshing: boolean;
  /** Trackers connected on this machine. */
  trackers: Provider[];
  onNew(): void;
  onImport(provider: Provider): void;
  onRefresh(): void;
  onRefreshTask(id: string): void;
  onDismissSync(id: string): void;
  onOpen(id: string): void;
  onStart(id: string, background: boolean): void;
  onPlan(id: string): void;
  onUnqueue(id: string): void;
  onReview(id: string): void;
  onOpenSession(id: string): void;
  onSetStatus(id: string, status: TaskStatus): void;
  onTrash(id: string): void;
}

/**
 * The project's backlog in the left rail: its tasks grouped by where they
 * stand, each row offering the one step it is waiting on. Everything else is
 * on its right-click menu.
 */
export function Backlog({
  tasks,
  live,
  error,
  selected,
  focusToken,
  queued,
  planning,
  canStart,
  sync,
  refreshing,
  trackers,
  onNew,
  onImport,
  onRefresh,
  onRefreshTask,
  onDismissSync,
  onOpen,
  onStart,
  onPlan,
  onUnqueue,
  onReview,
  onOpenSession,
  onSetStatus,
  onTrash,
}: Props) {
  const [filter, setFilter] = useState("");
  const [cursor, setCursor] = useState<string | null>(null);
  const [menu, setMenu] = useState<MenuAt | null>(null);
  const [folded, setFolded] = useState<Set<TaskStatus>>(() => new Set(["done", "abandoned"]));
  const listRef = useRef<HTMLDivElement>(null);
  const newChord = chordFor("task.new");

  const groups = useMemo(() => {
    const q = filter.trim().toLowerCase();
    const shown = q
      ? tasks.filter(
          (t) =>
            t.title.toLowerCase().includes(q) ||
            t.labels.some((l) => l.toLowerCase().includes(q)) ||
            (t.externalRef ?? "").toLowerCase().includes(q) ||
            t.id.toLowerCase().includes(q),
        )
      : tasks;
    const rank = { high: 0, normal: 1, low: 2 };
    return GROUPS.map((status) => ({
      status,
      tasks: shown
        .filter((t) => t.status === status)
        .sort(
          (a, b) =>
            rank[a.priority] - rank[b.priority] ||
            (b.updated ?? "").localeCompare(a.updated ?? "") ||
            a.title.localeCompare(b.title),
        ),
    })).filter((g) => g.tasks.length > 0);
  }, [tasks, filter]);

  /** The rows the arrows move through: those in unfolded groups. */
  const rows = useMemo(
    () => groups.filter((g) => !folded.has(g.status) || filter.trim()).flatMap((g) => g.tasks),
    [groups, folded, filter],
  );

  useEffect(() => {
    if (focusToken > 0) listRef.current?.focus();
  }, [focusToken]);

  useEffect(() => {
    if (selected) setCursor(selected);
  }, [selected]);

  const run = (t: Task, step: Step) => {
    if (step === "start") onStart(t.id, false);
    else if (step === "review") onReview(t.id);
    else onOpenSession(t.id);
  };

  const menuFor = (t: Task): MenuItem[] => {
    const isLive = !!live[t.id];
    const items: MenuItem[] = [{ label: "Open", run: () => onOpen(t.id) }];
    if (t.status === "todo" || t.status === "abandoned") {
      items.push({
        label: "Plan",
        hint: "write the spec with Claude Code",
        run: () => onPlan(t.id),
        disabled: !canStart || planning.includes(t.id),
      });
    }
    if (queued.includes(t.id)) {
      items.push({ label: "Remove from queue", run: () => onUnqueue(t.id) });
    } else if (t.status === "todo" || t.status === "abandoned" || t.status === "review" || t.status === "done") {
      items.push(
        { label: "Start", run: () => onStart(t.id, false), disabled: !canStart || isLive },
        { label: "Start in background", run: () => onStart(t.id, true), disabled: !canStart || isLive },
      );
    }
    if (t.runs.length > 0) {
      items.push({ label: "Review", run: () => onReview(t.id) });
      items.push({ label: isLive ? "Open session" : "Resume session", run: () => onOpenSession(t.id) });
    }
    items.push("separator");
    if (t.status !== "done") items.push({ label: "Mark done", run: () => onSetStatus(t.id, "done") });
    if (t.status !== "todo") items.push({ label: "Back to To do", run: () => onSetStatus(t.id, "todo") });
    if (t.status !== "abandoned") items.push({ label: "Abandon", run: () => onSetStatus(t.id, "abandoned") });
    if (t.provider) {
      items.push("separator", {
        label: "Refresh from tracker",
        run: () => onRefreshTask(t.id),
        disabled: !trackers.includes(t.provider as Provider),
        hint: trackers.includes(t.provider as Provider) ? undefined : "not connected",
      });
    }
    if (t.url) {
      if (!t.provider) items.push("separator");
      items.push({ label: "Open in tracker", run: () => void openUrl(t.url!) });
    }
    if (syncWarning(sync[t.id])) {
      items.push({ label: "Dismiss sync warning", run: () => onDismissSync(t.id) });
    }
    items.push("separator", { label: "Move to Trash", danger: true, hint: "⌫", run: () => onTrash(t.id) });
    return items;
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.target !== listRef.current) return;
    const at = rows.findIndex((t) => t.id === cursor);
    const current = rows[at] ?? null;
    let handled = true;
    if (e.key === "ArrowDown") setCursor(rows[Math.min(rows.length - 1, at + 1)]?.id ?? null);
    else if (e.key === "ArrowUp") setCursor(rows[Math.max(0, at - 1)]?.id ?? rows[0]?.id ?? null);
    else if (e.key === "Enter" && current) onOpen(current.id);
    else if ((e.key === "Delete" || e.key === "Backspace") && current) onTrash(current.id);
    else handled = false;
    if (handled) e.preventDefault();
  };

  const toggle = (s: TaskStatus) =>
    setFolded((prev) => {
      const next = new Set(prev);
      if (next.has(s)) next.delete(s);
      else next.add(s);
      return next;
    });

  return (
    <div className="backlog">
      <div className="backlog-head">
        <span className="backlog-title">Backlog</span>
        <input
          className="backlog-filter"
          value={filter}
          placeholder="Filter"
          spellCheck={false}
          onChange={(e) => setFilter(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape") setFilter("");
            if (e.key === "ArrowDown") {
              e.preventDefault();
              listRef.current?.focus();
              setCursor(rows[0]?.id ?? null);
            }
          }}
        />
        {(trackers.length > 0 || tasks.some((t) => t.provider)) && (
          <button
            className="backlog-add backlog-refresh"
            data-spinning={refreshing}
            onClick={onRefresh}
            title="Refresh from the trackers"
            aria-label="Refresh from the trackers"
          >
            ⟳
          </button>
        )}
        <button
          className="backlog-add"
          onClick={(e) => {
            const r = e.currentTarget.getBoundingClientRect();
            setMenu({
              x: r.left,
              y: r.bottom + 4,
              items: [
                { label: "New task", hint: newChord ? formatChord(newChord) : undefined, run: onNew },
                "separator",
                ...PROVIDERS.map((p) => ({
                  label: `Import from ${PROVIDER_LABEL[p]}…`,
                  hint: trackers.includes(p) ? undefined : "connect",
                  run: () => onImport(p),
                })),
              ],
            });
          }}
          title="New task or import"
          aria-label="New task or import"
        >
          +
        </button>
      </div>
      {!canStart && tasks.length > 0 && (
        <div className="backlog-note">Tasks run in Claude Code, which is not installed.</div>
      )}
      {error && <div className="backlog-note error">{error}</div>}
      <div
        className="backlog-list"
        ref={listRef}
        tabIndex={0}
        role="listbox"
        aria-label="Backlog"
        aria-activedescendant={cursor ? `task-${cursor}` : undefined}
        onKeyDown={onKeyDown}
      >
        {tasks.length === 0 && !error && (
          <div className="backlog-empty">
            <p>No tasks yet.</p>
            <p>
              Write one down with <button className="link" onClick={onNew}>New task</button>, and
              start it to have Claude Code implement it on a branch of its own.
            </p>
          </div>
        )}
        {groups.map((g) => {
          const isFolded = folded.has(g.status) && !filter.trim();
          return (
            <section key={g.status} className="backlog-group">
              <button className="backlog-group-head" data-status={g.status} onClick={() => toggle(g.status)}>
                <span className="backlog-caret" aria-hidden>{isFolded ? "▸" : "▾"}</span>
                {STATUS_LABEL[g.status]} · {g.tasks.length}
              </button>
              {!isFolded &&
                g.tasks.map((t) => {
                  const at = queued.indexOf(t.id);
                  const step = nextStep(t, !!live[t.id], at >= 0);
                  const cost = costOf(t);
                  return (
                    <div
                      key={t.id}
                      id={`task-${t.id}`}
                      className="backlog-row"
                      role="option"
                      aria-selected={t.id === selected}
                      data-cursor={t.id === cursor}
                      data-status={t.status}
                      title={t.title}
                      onClick={() => {
                        setCursor(t.id);
                        onOpen(t.id);
                      }}
                      onContextMenu={(e) => {
                        e.preventDefault();
                        setCursor(t.id);
                        setMenu({ x: e.clientX, y: e.clientY, items: menuFor(t) });
                      }}
                    >
                      <span className="backlog-glyph" data-status={t.status} aria-label={STATUS_LABEL[t.status]}>
                        {STATUS_GLYPH[t.status]}
                      </span>
                      <span className="backlog-row-title">{t.title}</span>
                      {t.externalRef &&
                        (t.url ? (
                          <button
                            className="backlog-badge link"
                            title={`Open in ${PROVIDER_LABEL[t.provider as Provider] ?? "the tracker"}${t.externalState ? ` · ${t.externalState}` : ""}`}
                            onClick={(e) => {
                              e.stopPropagation();
                              void openUrl(t.url!);
                            }}
                          >
                            {refLabel(t.provider, t.externalRef)}
                          </button>
                        ) : (
                          <span className="backlog-badge">{refLabel(t.provider, t.externalRef)}</span>
                        ))}
                      {sync[t.id]?.syncing && (
                        <span className="backlog-sync" title="Refreshing from the tracker">
                          ⟳
                        </span>
                      )}
                      {syncWarning(sync[t.id]) && (
                        <span className="backlog-sync warn" title={syncWarning(sync[t.id])!}>
                          ⚠
                        </span>
                      )}
                      {t.source === "agent" && <span className="backlog-badge">agent</span>}
                      {t.labels.map((l) => (
                        <span key={l} className="backlog-label">
                          {l}
                        </span>
                      ))}
                      {planning.includes(t.id) && (
                        <span className="backlog-badge" title="A planning session is writing its spec">
                          planning
                        </span>
                      )}
                      {at >= 0 && (
                        <span className="backlog-badge" title="Starts when a task run finishes">
                          queued #{at + 1}
                        </span>
                      )}
                      {cost !== null && <span className="backlog-cost">{formatCost(cost)}</span>}
                      {step && (step !== "start" || canStart) && (
                        <button
                          className="backlog-step"
                          onClick={(e) => {
                            e.stopPropagation();
                            run(t, step);
                          }}
                        >
                          {STEP_LABEL[step]}
                        </button>
                      )}
                    </div>
                  );
                })}
            </section>
          );
        })}
      </div>
      {menu && <ContextMenu menu={menu} onClose={() => setMenu(null)} />}
    </div>
  );
}
