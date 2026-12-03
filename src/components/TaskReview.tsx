import { useEffect, useMemo, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { ContextMenu, type MenuAt } from "./ContextMenu";
import { DiffViewer } from "./DiffViewer";
import { DiffLayoutToggle } from "./BottomPane";
import { FileIcon } from "./fileIcons";
import { VERIFY_GLYPH } from "./TaskView";
import { useSetting } from "../settings/store";
import { formatChord } from "../shortcuts/keys";
import { section } from "../templates/placeholders";
import { formatCost, runOf, settled, taskReview, type Review, type Run, type Task } from "../tasks/api";

interface Props {
  /** The project the task belongs to. */
  root: string;
  task: Task;
  /** The run to show, by its session; null is the latest. */
  session: string | null;
  /** Bumped when the task or its worktree may have moved. */
  refreshToken: number;
  onSelectRun(session: string): void;
  // Each resolves once done; a rejection is shown here.
  onMerge(session: string): Promise<void>;
  onPush(session: string, pr: boolean): Promise<void>;
  onSendBack(session: string, feedback: string): Promise<void>;
  onDiscard(session: string): Promise<void>;
  onVerify(session: string): Promise<void>;
  onStopVerify(session: string): void;
  onOpenSession(session: string): void;
}

type Busy = "merge" | "push" | "send" | "discard" | "verify";

/** The agent's notes: the items under the task's `## Notes`. */
function notesOf(body: string): string[] {
  return section(body, "notes")
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => /^[-*+]\s+/.test(l))
    .map((l) => l.replace(/^[-*+]\s+/, ""));
}

const VERIFY_SAID: Record<NonNullable<Run["verify"]>["state"], string> = {
  running: "running…",
  passed: "passed",
  failed: "failed",
  error: "could not run",
};

/**
 * A run's work, for the user to approve: its diff against the branch it
 * started from on the left; the task's criteria, its verify result and the
 * agent's notes on the right; and what to do with it underneath.
 */
export function TaskReview({
  root,
  task,
  session,
  refreshToken,
  onSelectRun,
  onMerge,
  onPush,
  onSendBack,
  onDiscard,
  onVerify,
  onStopVerify,
  onOpenSession,
}: Props) {
  const [review, setReview] = useState<Review | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const [feedback, setFeedback] = useState("");
  const [busy, setBusy] = useState<Busy | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [menu, setMenu] = useState<MenuAt | null>(null);
  const layout = useSetting((s) => s.layout.diffLayout);

  useEffect(() => {
    let stale = false;
    taskReview(root, task.id, session)
      .then((r) => {
        if (stale) return;
        setReview(r);
        setError(null);
        setSelected((cur) => (cur && r.files.some((f) => f.path === cur) ? cur : (r.files[0]?.path ?? null)));
      })
      .catch((e) => !stale && setError(String(e).replace(/^Error:\s*/, "")));
    return () => {
      stale = true;
    };
  }, [root, task.id, session, refreshToken]);

  // The listing's copy: it follows a verify or a push as it happens.
  const run = runOf(task, session ?? review?.run.session);
  const sid = run?.session ?? "";
  const file = review?.files.find((f) => f.path === selected) ?? null;
  const notes = useMemo(() => notesOf(task.body), [task.body]);
  const totals = useMemo(
    () =>
      (review?.files ?? []).reduce(
        (acc, f) => ({ added: acc.added + f.added, removed: acc.removed + f.removed }),
        { added: 0, removed: 0 },
      ),
    [review],
  );
  const done = run ? settled(run) : false;
  const verify = run?.verify;
  const verifyStale = !!verify?.head && !!review?.head && verify.head !== review.head;
  const reviewable = task.runs.filter((r) => r.present || r.session === sid);
  const ready = busy === null && !!review && !!run;

  const act = async (kind: Busy, f: () => Promise<void>) => {
    setBusy(kind);
    setActionError(null);
    try {
      await f();
      if (kind === "send") {
        setSending(false);
        setFeedback("");
      }
    } catch (e) {
      setActionError(String(e).replace(/^Error:\s*/, ""));
    } finally {
      setBusy(null);
    }
  };

  const pushMenu = (e: React.MouseEvent) => {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    setMenu({
      x: r.left,
      y: r.top - 4,
      items: [
        { label: "Push and open a pull request", run: () => void act("push", () => onPush(sid, true)) },
        { label: "Push the branch only", run: () => void act("push", () => onPush(sid, false)) },
      ],
    });
  };

  return (
    <div className="task-review">
      <div className="task-review-main">
        <div className="task-review-files">
          <div className="task-review-files-head">
            <span>
              {review ? `${review.files.length} file${review.files.length === 1 ? "" : "s"}` : "Changes"}
              {review && (
                <>
                  {" "}
                  <span className="diff-add">+{totals.added}</span> <span className="diff-del">−{totals.removed}</span>
                </>
              )}
            </span>
            <DiffLayoutToggle />
          </div>
          {error && <div className="viewer-message error">{error}</div>}
          {review?.files.length === 0 && <div className="viewer-message">The run changed nothing yet.</div>}
          {review?.files.map((f) => (
            <button
              key={f.path}
              className="task-review-file"
              aria-selected={f.path === selected}
              data-status={f.status}
              onClick={() => setSelected(f.path)}
              title={f.path}
            >
              <FileIcon name={f.path.slice(f.path.lastIndexOf("/") + 1)} isDir={false} open={false} />
              <span className="task-review-file-name">{f.path}</span>
              <span className="diff-add">+{f.added}</span>
              <span className="diff-del">−{f.removed}</span>
            </button>
          ))}
          {review?.truncated && <div className="viewer-message">More files changed than are listed.</div>}
        </div>
        <div className="task-review-diff">
          {file ? (
            <DiffViewer
              root={root}
              path={`${review!.run.worktree}/${file.path}`}
              layout={layout}
              refreshToken={refreshToken}
              given={file.diff}
            />
          ) : (
            <div className="viewer-message">{review ? "Pick a file to see its diff." : "Loading…"}</div>
          )}
        </div>
        <aside className="task-review-side">
          {reviewable.length > 1 && (
            <div className="task-review-section">
              <div className="task-review-label">Run</div>
              <select className="task-review-run" value={sid} onChange={(e) => onSelectRun(e.target.value)}>
                {task.runs.map((r, i) =>
                  r.present || r.session === sid ? (
                    <option key={r.session} value={r.session}>
                      #{i + 1} {r.branch} · {r.outcome.replace("_", " ")}
                    </option>
                  ) : null,
                )}
              </select>
            </div>
          )}
          <div className="task-review-section">
            <div className="task-review-label">Acceptance criteria</div>
            {task.criteria.length === 0 && <div className="task-review-dim">None written.</div>}
            {task.criteria.map((c) => (
              <div key={c.at} className="task-review-crit" data-done={c.done}>
                <span aria-hidden>{c.done ? "☑" : "☐"}</span> {c.text || <em>empty</em>}
              </div>
            ))}
          </div>
          <div className="task-review-section">
            <div className="task-review-label">Verify</div>
            {!task.verify ? (
              <div className="task-review-dim">No verify configuration set. Pick one in the task's tab.</div>
            ) : (
              <>
                <div className="task-review-verify" data-state={verify?.state ?? "none"}>
                  <code>{task.verify}</code>
                  {verify && verify.name === task.verify && (
                    <span className="task-review-verify-state">
                      {VERIFY_GLYPH[verify.state]} {VERIFY_SAID[verify.state]}
                      {verify.state === "failed" && verify.exitCode !== undefined && ` (exit ${verify.exitCode})`}
                    </span>
                  )}
                  {verify?.state === "running" ? (
                    <button className="restart" onClick={() => onStopVerify(sid)}>
                      Stop
                    </button>
                  ) : (
                    <button
                      className="restart"
                      disabled={!ready || done || !run?.present}
                      onClick={() => void act("verify", () => onVerify(sid))}
                    >
                      {verify ? "Run again" : "Run"}
                    </button>
                  )}
                </div>
                {verify && verify.name === task.verify && verifyStale && verify.state !== "running" && (
                  <div className="task-review-dim">From before the latest commit.</div>
                )}
                {verify && verify.name === task.verify && verify.output && verify.state !== "running" && (
                  <details className="task-review-output" open={verify.state !== "passed"}>
                    <summary>Output</summary>
                    <pre>{verify.output}</pre>
                  </details>
                )}
              </>
            )}
          </div>
          <div className="task-review-section">
            <div className="task-review-label">Agent notes</div>
            {notes.length === 0 && <div className="task-review-dim">None.</div>}
            {notes.map((n, i) => (
              <div key={i} className="task-review-note">
                {n}
              </div>
            ))}
          </div>
          {review && run && (
            <div className="task-review-section task-review-dim">
              <code>{run.branch}</code> into <code>{run.base}</code>
              <br />
              {review.commits} commit{review.commits === 1 ? "" : "s"}
              {review.uncommitted && ", plus uncommitted changes (committed on merge or push)"}
              {run.costUsd !== undefined && (
                <>
                  {" "}
                  · {formatCost(run.costUsd)}
                  {run.live && " so far"}
                </>
              )}
              {run.pushed && (
                <>
                  <br />
                  Pushed to <code>{run.pushed}</code>
                </>
              )}
              {run.prUrl && (
                <>
                  <br />
                  <button className="link" onClick={() => void openUrl(run.prUrl!)}>
                    Open the pull request
                  </button>
                </>
              )}
            </div>
          )}
        </aside>
      </div>
      {sending && (
        <div className="task-review-feedback">
          <textarea
            autoFocus
            rows={3}
            value={feedback}
            placeholder="What should change? It goes to the agent's session."
            onChange={(e) => setFeedback(e.target.value)}
            onKeyDown={(e) => {
              e.stopPropagation();
              if (e.key === "Escape") setSending(false);
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && feedback.trim()) {
                e.preventDefault();
                void act("send", () => onSendBack(sid, feedback.trim()));
              }
            }}
          />
        </div>
      )}
      <footer className="task-review-actions">
        {actionError && <span className="modal-error">{actionError}</span>}
        {done ? (
          <span className="task-review-dim">This run was {run?.outcome === "merged" ? "merged" : "discarded"}.</span>
        ) : sending ? (
          <>
            <button className="modal-cancel" onClick={() => setSending(false)}>
              Cancel
            </button>
            <button
              className="modal-primary"
              disabled={!feedback.trim() || busy !== null}
              title={formatChord("mod+enter")}
              onClick={() => void act("send", () => onSendBack(sid, feedback.trim()))}
            >
              Send back
            </button>
          </>
        ) : (
          <>
            <button
              className="modal-primary"
              disabled={!ready || review!.files.length === 0}
              onClick={() => void act("merge", () => onMerge(sid))}
            >
              {busy === "merge" ? "Merging…" : "Approve & merge"}
            </button>
            <span className="tv-split">
              <button
                className="modal-cancel"
                disabled={!ready || review!.files.length === 0}
                title={
                  run?.prUrl
                    ? "Push the new commits to the pull request"
                    : "Push the branch and open a pull request for it"
                }
                onClick={() => void act("push", () => onPush(sid, true))}
              >
                {busy === "push" ? "Pushing…" : run?.prUrl ? "Push to PR" : "Approve & push"}
              </button>
              <button
                className="modal-cancel"
                disabled={!ready || review!.files.length === 0}
                aria-label="More ways to push"
                onClick={pushMenu}
              >
                ▾
              </button>
            </span>
            <button className="modal-cancel" disabled={!ready} onClick={() => setSending(true)}>
              Send back…
            </button>
            <button className="modal-cancel" disabled={!run} onClick={() => onOpenSession(sid)}>
              {run?.live ? "Open session" : "Resume session"}
            </button>
            <span className="task-review-spacer" />
            <button
              className="modal-cancel"
              data-danger
              disabled={!ready}
              onClick={() => void act("discard", () => onDiscard(sid))}
            >
              Discard
            </button>
          </>
        )}
      </footer>
      {menu && <ContextMenu menu={menu} onClose={() => setMenu(null)} />}
    </div>
  );
}
