import { useEffect, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { ContextMenu, type MenuAt } from "./ContextMenu";
import { highlightBlocks, renderMarkdown } from "./MarkdownViewer";
import {
  costOf,
  formatCost,
  STATUS_GLYPH,
  STATUS_LABEL,
  type Priority,
  type Run,
  type Task,
  type TaskStatus,
} from "../tasks/api";

export type StartMode = { background: boolean; fresh: boolean };

interface Props {
  task: Task;
  /** Its session is running in Aditor now. */
  live: boolean;
  canStart: boolean;
  focusToken: number;
  onCheck(at: number, done: boolean): void;
  onSetStatus(status: TaskStatus): void;
  onSetPriority(priority: Priority): void;
  onStart(mode: StartMode): void;
  onEdit(): void;
  onReview(): void;
  onOpenSession(): void;
  /** A path from Relevant files, relative to the project. */
  onOpenFile(rel: string): void;
}

const OUTCOME_LABEL: Record<Run["outcome"], string> = {
  running: "running",
  needs_you: "needs you",
  review: "in review",
  merged: "merged",
  abandoned: "discarded",
};

/** How long a run took, or has taken so far. */
function duration(r: Run): string {
  const from = Date.parse(r.started);
  const to = r.ended ? Date.parse(r.ended) : Date.now();
  if (Number.isNaN(from) || Number.isNaN(to)) return "";
  const min = Math.max(0, Math.round((to - from) / 60_000));
  return min < 60 ? `${min}m` : `${Math.floor(min / 60)}h ${min % 60}m`;
}

/** A Relevant files entry that names a path, not prose. */
const PATH = /^[\w.@~-]+(\/[\w.@~-]+)*\/?(:\d+)?$/;

/**
 * A task in a tab of its own: its spec rendered, with the criteria ticked
 * straight into the file, the actions for where it stands, and its runs.
 */
export function TaskView({
  task,
  live,
  canStart,
  focusToken,
  onCheck,
  onSetStatus,
  onSetPriority,
  onStart,
  onEdit,
  onReview,
  onOpenSession,
  onOpenFile,
}: Props) {
  const hostRef = useRef<HTMLDivElement>(null);
  const pageRef = useRef<HTMLDivElement>(null);
  const [menu, setMenu] = useState<MenuAt | null>(null);
  const onCheckRef = useRef(onCheck);
  onCheckRef.current = onCheck;

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    let stale = false;
    host.innerHTML = renderMarkdown(task.body);
    highlightBlocks(host, () => stale);
    // Criteria tick from here, straight into the file.
    host.querySelectorAll<HTMLInputElement>('input[type="checkbox"]').forEach((box, at) => {
      box.disabled = false;
      box.dataset.at = String(at);
    });
    // Relevant files open in the viewer.
    for (const h of host.querySelectorAll("h1, h2, h3, h4")) {
      if (!/^relevant files/i.test(h.textContent?.trim() ?? "")) continue;
      const list = h.nextElementSibling;
      if (!list || !/^(UL|OL)$/.test(list.tagName)) continue;
      for (const li of list.querySelectorAll(":scope > li")) {
        const code = li.querySelector("code");
        const text = (code?.textContent ?? li.textContent ?? "").trim();
        if (!PATH.test(text)) continue;
        const target = code ?? li;
        target.classList.add("tv-file-link");
        (target as HTMLElement).dataset.path = text.replace(/:\d+$/, "");
      }
    }
    // Upstream is the tracker's: edit the ticket, not this section.
    for (const h of host.querySelectorAll("h2")) {
      if (/^upstream$/i.test(h.textContent?.trim() ?? "")) h.classList.add("tv-upstream");
    }
    return () => {
      stale = true;
    };
  }, [task.body]);

  useEffect(() => {
    if (focusToken > 0) pageRef.current?.focus({ preventScroll: true });
  }, [focusToken]);

  const onClick = (e: React.MouseEvent) => {
    const el = e.target as HTMLElement;
    if (el instanceof HTMLInputElement && el.type === "checkbox" && el.dataset.at) {
      onCheckRef.current(Number(el.dataset.at), el.checked);
      return;
    }
    const file = el.closest<HTMLElement>("[data-path]");
    if (file?.dataset.path) {
      e.preventDefault();
      onOpenFile(file.dataset.path);
      return;
    }
    const a = el.closest("a");
    if (a) {
      e.preventDefault();
      const href = a.getAttribute("href") ?? "";
      if (/^(https?|mailto):/i.test(href)) void openUrl(href);
    }
  };

  const done = task.criteria.filter((c) => c.done).length;
  const cost = costOf(task);
  const startable = canStart && !live;
  const hasRuns = task.runs.length > 0;

  const startMenu = (e: React.MouseEvent) => {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    setMenu({
      x: r.left,
      y: r.bottom + 4,
      items: [
        { label: "Start", run: () => onStart({ background: false, fresh: false }) },
        { label: "Start in background", run: () => onStart({ background: true, fresh: false }) },
        {
          label: "Start alongside",
          hint: "a second run",
          run: () => onStart({ background: false, fresh: true }),
          disabled: !hasRuns,
        },
      ],
    });
  };

  return (
    <div className="tv" ref={pageRef} tabIndex={-1}>
      <header className="tv-head">
        <h1 className="tv-title">{task.title}</h1>
        <div className="tv-meta">
          <label className="tv-status" data-status={task.status}>
            <span aria-hidden>{STATUS_GLYPH[task.status]}</span>
            <select
              value={task.status}
              onChange={(e) => onSetStatus(e.target.value as TaskStatus)}
              aria-label="Status"
            >
              {(Object.keys(STATUS_LABEL) as TaskStatus[]).map((s) => (
                <option key={s} value={s}>
                  {STATUS_LABEL[s]}
                </option>
              ))}
            </select>
          </label>
          <select
            className="tv-priority"
            value={task.priority}
            onChange={(e) => onSetPriority(e.target.value as Priority)}
            aria-label="Priority"
          >
            <option value="high">high</option>
            <option value="normal">normal</option>
            <option value="low">low</option>
          </select>
          {task.labels.map((l) => (
            <span key={l} className="backlog-label">
              {l}
            </span>
          ))}
          {task.url && (
            <button className="backlog-badge link" onClick={() => void openUrl(task.url!)}>
              {task.externalRef ?? "ticket"}
            </button>
          )}
          {task.source === "agent" && <span className="backlog-badge">filed by agent</span>}
          {task.criteria.length > 0 && (
            <span className="tv-progress">
              {done}/{task.criteria.length} criteria
            </span>
          )}
          {cost !== null && <span className="tv-progress">{formatCost(cost)}</span>}
          <span className="tv-actions">
            {task.status === "review" && (
              <button className="modal-primary" onClick={onReview}>
                Review
              </button>
            )}
            {(live || task.status === "in_progress" || task.status === "needs_you") && hasRuns && (
              <button className="modal-primary" onClick={onOpenSession}>
                Open session
              </button>
            )}
            {!live && task.status !== "in_progress" && task.status !== "needs_you" && (
              <span className="tv-split">
                <button
                  className={task.status === "review" ? "modal-cancel" : "modal-primary"}
                  disabled={!startable}
                  title={canStart ? "Implement it in a worktree of its own" : "Claude Code is not installed"}
                  onClick={() => onStart({ background: false, fresh: false })}
                >
                  Start
                </button>
                <button
                  className={task.status === "review" ? "modal-cancel" : "modal-primary"}
                  disabled={!startable}
                  aria-label="More ways to start"
                  onClick={startMenu}
                >
                  ▾
                </button>
              </span>
            )}
            <button className="modal-cancel" onClick={onEdit} title="Edit the task's markdown file">
              Edit
            </button>
          </span>
        </div>
      </header>

      <div className="viewer-host markdown-body tv-body" ref={hostRef} onClick={onClick} />

      {hasRuns && (
        <footer className="tv-runs">
          <div className="tv-runs-head">Runs</div>
          {task.runs.map((r, i) => {
            const isLatest = i === task.runs.length - 1;
            return (
              <div key={r.session} className="tv-run" data-outcome={r.outcome}>
                <span className="tv-run-n">#{i + 1}</span>
                <code className="tv-run-branch">{r.branch}</code>
                <span className="tv-run-outcome">{isLatest && live ? "running" : OUTCOME_LABEL[r.outcome]}</span>
                <span className="tv-run-time">{duration(r)}</span>
                {r.costUsd !== undefined && <span className="tv-run-time">{formatCost(r.costUsd)}</span>}
                {isLatest && r.outcome !== "merged" && r.outcome !== "abandoned" && (
                  <span className="tv-run-actions">
                    <button className="restart" onClick={onOpenSession}>
                      {live ? "Open session" : "Resume"}
                    </button>
                    <button className="restart" onClick={onReview}>
                      Review
                    </button>
                  </span>
                )}
              </div>
            );
          })}
        </footer>
      )}
      {menu && <ContextMenu menu={menu} onClose={() => setMenu(null)} />}
    </div>
  );
}
