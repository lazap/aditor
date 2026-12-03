import { useEffect, useRef, useState } from "react";
import {
  connOf,
  PROVIDER_LABEL,
  QUERY_HINT,
  refLabel,
  trackerSearch,
  type Hit,
  type Provider,
} from "../trackers/api";

interface Props {
  /** The project whose backlog the tickets go to. */
  root: string;
  provider: Provider;
  /** Import these tickets; resolves once their tasks are written. */
  onImport(refs: string[]): Promise<void>;
  /** A ticket already in the backlog: open its task instead. */
  onOpenTask(id: string): void;
  onClose(): void;
}

const message = (e: unknown) => String(e).replace(/^Error:\s*/, "");

/**
 * Import from a tracker: search its tickets, tick the ones to bring in, and
 * each becomes a task linked to its ticket. One already in the backlog opens
 * instead of being imported twice.
 */
export function TrackerImport({ root, provider, onImport, onOpenTask, onClose }: Props) {
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<Hit[]>([]);
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [at, setAt] = useState(0);
  const [searching, setSearching] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    inputRef.current?.focus();
    return () => before?.focus?.();
  }, []);

  // Search as the query settles; an empty one lists what the tracker offers
  // first (open tickets, most recently updated, or yours on Jira).
  useEffect(() => {
    let stale = false;
    setSearching(true);
    const timer = window.setTimeout(() => {
      trackerSearch(root, connOf(provider), query)
        .then((h) => {
          if (stale) return;
          setHits(h);
          setAt(0);
          setError(null);
        })
        .catch((e) => {
          if (stale) return;
          setHits([]);
          setError(message(e));
        })
        .finally(() => !stale && setSearching(false));
    }, query ? 350 : 0);
    return () => {
      stale = true;
      window.clearTimeout(timer);
    };
  }, [root, provider, query]);

  useEffect(() => {
    listRef.current?.querySelector(`[data-at="${at}"]`)?.scrollIntoView({ block: "nearest" });
  }, [at]);

  const toggle = (h: Hit) => {
    if (h.task) {
      onOpenTask(h.task);
      onClose();
      return;
    }
    setPicked((prev) => {
      const next = new Set(prev);
      if (next.has(h.issue.ref)) next.delete(h.issue.ref);
      else next.add(h.issue.ref);
      return next;
    });
  };

  const submit = async () => {
    const current = hits[at];
    const refs = picked.size > 0 ? [...picked] : current && !current.task ? [current.issue.ref] : [];
    if (refs.length === 0) {
      if (current?.task) toggle(current);
      return;
    }
    setBusy(true);
    try {
      await onImport(refs);
      onClose();
    } catch (e) {
      setError(message(e));
      setBusy(false);
    }
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    e.stopPropagation();
    if (e.key === "Escape") {
      e.preventDefault();
      onClose();
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      setAt((a) => Math.min(hits.length - 1, a + 1));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setAt((a) => Math.max(0, a - 1));
    } else if (e.key === " " && (e.target as HTMLElement).tagName !== "INPUT" && hits[at]) {
      e.preventDefault();
      toggle(hits[at]);
    } else if (e.key === "Enter" && !e.nativeEvent.isComposing) {
      e.preventDefault();
      void submit();
    }
  };

  const label = PROVIDER_LABEL[provider];
  const count = picked.size;

  return (
    <div className="modal-overlay" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div
        className="modal-card task-capture tracker-import"
        role="dialog"
        aria-modal="true"
        aria-label={`Import from ${label}`}
        onKeyDown={onKeyDown}
      >
        <div className="modal-title">Import from {label}</div>
        <input
          ref={inputRef}
          className="find-input"
          value={query}
          placeholder={QUERY_HINT[provider]}
          spellCheck={false}
          onChange={(e) => setQuery(e.target.value)}
        />
        <div className="tracker-hits" ref={listRef} role="listbox" aria-multiselectable="true">
          {hits.map((h, i) => (
            <div
              key={h.issue.ref}
              className="tracker-hit"
              role="option"
              data-at={i}
              data-cursor={i === at}
              aria-selected={picked.has(h.issue.ref)}
              title={h.issue.title}
              onMouseEnter={() => setAt(i)}
              onClick={() => toggle(h)}
            >
              <input
                type="checkbox"
                tabIndex={-1}
                checked={!!h.task || picked.has(h.issue.ref)}
                disabled={!!h.task}
                readOnly
              />
              <span className="backlog-badge">{refLabel(provider, h.issue.ref)}</span>
              <span className="tracker-hit-title">{h.issue.title}</span>
              {h.task ? (
                <span className="tracker-hit-state">in backlog</span>
              ) : (
                <span className="tracker-hit-state">{h.issue.state}</span>
              )}
            </div>
          ))}
          {!searching && hits.length === 0 && !error && <div className="tracker-empty">No matching tickets.</div>}
          {searching && hits.length === 0 && <div className="tracker-empty">Searching {label}…</div>}
        </div>
        {error && <div className="modal-error">{error}</div>}
        <div className="task-capture-foot">
          <span className="tracker-foot-hint">Click to tick several · ⏎ imports</span>
          <button className="modal-cancel" onClick={onClose}>
            Cancel
          </button>
          <button
            className="modal-primary"
            disabled={busy || (count === 0 && !(hits[at] && !hits[at].task))}
            onClick={() => void submit()}
          >
            {count > 1 ? `Import ${count}` : "Import"}
          </button>
        </div>
      </div>
    </div>
  );
}
