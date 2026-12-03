import { useEffect, useRef, useState } from "react";
import { formatChord } from "../shortcuts/keys";

/** What follows the add: nothing, the task's tab, or a planning session. */
export type Then = "add" | "open" | "plan";

interface Props {
  /** Claude Code is there to plan with. */
  canPlan: boolean;
  /** Resolves once the task is written; rejecting keeps the popup up. */
  onAdd(title: string, detail: string, then: Then): Promise<void>;
  onClose(): void;
}

/**
 * New task: a title and, if you like, a line or two of detail, written to the
 * backlog as a `todo`. ⏎ adds it, ⇧⏎ adds it and opens it to fill in by hand,
 * ⌘⏎ adds it and has Claude Code plan it with you.
 */
export function TaskCapture({ canPlan, onAdd, onClose }: Props) {
  const [title, setTitle] = useState("");
  const [detail, setDetail] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const titleRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    titleRef.current?.focus();
    return () => before?.focus?.();
  }, []);

  const submit = async (then: Then) => {
    if (!title.trim() || busy) return;
    setBusy(true);
    try {
      await onAdd(title.trim(), detail, then);
      onClose();
    } catch (e) {
      setError(String(e).replace(/^Error:\s*/, ""));
      setBusy(false);
    }
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    e.stopPropagation();
    if (e.key === "Escape") {
      e.preventDefault();
      onClose();
      return;
    }
    if (e.key !== "Enter" || e.nativeEvent.isComposing) return;
    const inDetail = (e.target as HTMLElement).tagName === "TEXTAREA";
    const mod = e.metaKey || e.ctrlKey;
    // In the detail, Enter and ⇧Enter are new lines.
    if (inDetail && !mod) return;
    e.preventDefault();
    void submit(mod ? (canPlan ? "plan" : "open") : e.shiftKey ? "open" : "add");
  };

  return (
    <div className="modal-overlay" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="modal-card task-capture" role="dialog" aria-modal="true" aria-label="New task" onKeyDown={onKeyDown}>
        <div className="modal-title">New task</div>
        <input
          ref={titleRef}
          className="find-input"
          value={title}
          placeholder="What should be done?"
          spellCheck={false}
          onChange={(e) => setTitle(e.target.value)}
        />
        <textarea
          className="task-capture-detail"
          rows={3}
          value={detail}
          placeholder="Optional detail: the goal, where to look, how to tell it works"
          onChange={(e) => setDetail(e.target.value)}
        />
        {error && <div className="modal-error">{error}</div>}
        <div className="task-capture-foot">
          <button className="modal-cancel" disabled={!title.trim() || busy} onClick={() => void submit("add")}>
            ⏎ Add
          </button>
          <button className="modal-cancel" disabled={!title.trim() || busy} onClick={() => void submit("open")}>
            {formatChord("shift+enter")} Add &amp; Open
          </button>
          <button
            className="modal-primary"
            disabled={!title.trim() || busy || !canPlan}
            title={canPlan ? "Claude Code explores the code and writes the spec with you" : "Claude Code is not installed"}
            onClick={() => void submit("plan")}
          >
            {formatChord("mod+enter")} Add &amp; Plan
          </button>
        </div>
      </div>
    </div>
  );
}
