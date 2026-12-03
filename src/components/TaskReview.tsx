import { useEffect, useMemo, useState } from "react";
import { DiffViewer } from "./DiffViewer";
import { DiffLayoutToggle } from "./BottomPane";
import { FileIcon } from "./fileIcons";
import { useSetting } from "../settings/store";
import { formatChord } from "../shortcuts/keys";
import { section } from "../templates/placeholders";
import { costOf, formatCost, taskReview, type Review, type Task } from "../tasks/api";

interface Props {
  /** The project the task belongs to. */
  root: string;
  task: Task;
  /** Bumped when the task or its worktree may have moved. */
  refreshToken: number;
  /** Resolves once done; a rejection is shown here. */
  onMerge(): Promise<void>;
  onSendBack(feedback: string): Promise<void>;
  onDiscard(): Promise<void>;
  onOpenSession(): void;
}

/** The agent's notes: the items under the task's `## Notes`. */
function notesOf(body: string): string[] {
  return section(body, "notes")
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => /^[-*+]\s+/.test(l))
    .map((l) => l.replace(/^[-*+]\s+/, ""));
}

/**
 * A run's work, for the user to approve: its diff against the branch it
 * started from on the left, the task's criteria and the agent's notes on the
 * right, and what to do with it underneath.
 */
export function TaskReview({ root, task, refreshToken, onMerge, onSendBack, onDiscard, onOpenSession }: Props) {
  const [review, setReview] = useState<Review | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const [feedback, setFeedback] = useState("");
  const [busy, setBusy] = useState<"merge" | "send" | "discard" | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const layout = useSetting((s) => s.layout.diffLayout);

  useEffect(() => {
    let stale = false;
    taskReview(root, task.id)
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
  }, [root, task.id, refreshToken]);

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
  const cost = costOf(task);
  const settled = review?.run.outcome === "merged" || review?.run.outcome === "abandoned";

  const act = async (kind: "merge" | "send" | "discard", f: () => Promise<void>) => {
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
            <div className="task-review-dim">{task.verify ?? "No verify configuration set."}</div>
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
          {review && (
            <div className="task-review-section task-review-dim">
              <code>{review.run.branch}</code> into <code>{review.run.base}</code>
              <br />
              {review.commits} commit{review.commits === 1 ? "" : "s"}
              {review.uncommitted && ", plus uncommitted changes (committed on merge)"}
              {cost !== null && <> · {formatCost(cost)}</>}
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
                void act("send", () => onSendBack(feedback.trim()));
              }
            }}
          />
        </div>
      )}
      <footer className="task-review-actions">
        {actionError && <span className="modal-error">{actionError}</span>}
        {settled ? (
          <span className="task-review-dim">
            This run was {review?.run.outcome === "merged" ? "merged" : "discarded"}.
          </span>
        ) : sending ? (
          <>
            <button className="modal-cancel" onClick={() => setSending(false)}>
              Cancel
            </button>
            <button
              className="modal-primary"
              disabled={!feedback.trim() || busy !== null}
              title={formatChord("mod+enter")}
              onClick={() => void act("send", () => onSendBack(feedback.trim()))}
            >
              Send back
            </button>
          </>
        ) : (
          <>
            <button
              className="modal-primary"
              disabled={busy !== null || !review || review.files.length === 0}
              onClick={() => void act("merge", onMerge)}
            >
              {busy === "merge" ? "Merging…" : "Approve & merge"}
            </button>
            <button className="modal-cancel" disabled={busy !== null || !review} onClick={() => setSending(true)}>
              Send back…
            </button>
            <button className="modal-cancel" onClick={onOpenSession}>
              {review?.live ? "Open session" : "Resume session"}
            </button>
            <span className="task-review-spacer" />
            <button
              className="modal-cancel"
              data-danger
              disabled={busy !== null || !review}
              onClick={() => void act("discard", onDiscard)}
            >
              Discard
            </button>
          </>
        )}
      </footer>
    </div>
  );
}
