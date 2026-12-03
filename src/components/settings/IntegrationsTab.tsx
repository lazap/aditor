import { useEffect, useMemo, useState } from "react";
import { patch, settings, useSettings } from "../../settings/store";
import type { Integration, StateMapping } from "../../settings/schema";
import {
  connOf,
  PROVIDER_LABEL,
  PROVIDERS,
  QUERY_HINT,
  trackerConnect,
  trackerDisconnect,
  trackerStates,
  trackerStatus,
  type ConnStatus,
  type Provider,
  type SavedQuery,
} from "../../trackers/api";

interface Props {
  onNote(text: string): void;
}

const message = (e: unknown) => String(e).replace(/^Error:\s*/, "");

const EVENTS: ReadonlyArray<{ key: keyof StateMapping; label: string; sub: string }> = [
  { key: "in_progress", label: "Run started", sub: "A task's run begins" },
  { key: "review", label: "Pushed for review", sub: "Approve & push, with the branch or pull request in a comment" },
  { key: "done", label: "Merged", sub: "Approve & merge, with a summary in a comment" },
];

/** What connecting takes, per tracker, beside its secret. */
const SECRET_LABEL: Record<Provider, string> = {
  github: "Token (optional with the GitHub CLI)",
  linear: "Personal API key",
  jira: "API token",
  plane: "API key",
};

const SECRET_HELP: Record<Provider, string> = {
  github:
    "Aditor uses the GitHub CLI's login when gh is installed and logged in (gh auth login). Or save a fine-grained token with Issues read and write.",
  linear: "Linear › Settings › Security & access › Personal API keys.",
  jira: "id.atlassian.com › Security › API tokens, with the email of the same account.",
  plane: "Plane › Profile settings › Personal access tokens. Self-hosted: enter your instance's URL.",
};

function patchIntegration(p: Provider, next: Partial<Integration>) {
  const all = settings().integrations;
  patch({ integrations: { ...all, [p]: { ...all[p], ...next } } });
}

/**
 * Settings › Integrations: connect GitHub, Linear, Jira and Plane, say how far
 * Aditor may move their tickets, and keep per-project queries whose matches
 * become backlog tasks. Tokens go straight to the OS keychain; this page and
 * settings.json never hold them.
 */
export function IntegrationsTab({ onNote }: Props) {
  const { integrations, trackerQueries, trackerRefreshMinutes, recents, openTabs, activeTab } = useSettings();
  const [status, setStatus] = useState<Record<string, ConnStatus>>({});

  // The keychain is the truth: bring the settings' flags in line with it.
  useEffect(() => {
    trackerStatus()
      .then((list) => {
        setStatus(Object.fromEntries(list.map((s) => [s.provider, s])));
        for (const s of list) {
          if (settings().integrations[s.provider].connected !== s.connected) {
            patchIntegration(s.provider, { connected: s.connected });
          }
        }
      })
      .catch((e) => onNote(message(e)));
  }, [onNote]);

  const projects = useMemo(() => {
    const seen = new Set<string>();
    return [...(activeTab ? [activeTab] : []), ...openTabs, ...recents.map((r) => r.path)].filter(
      (p) => !seen.has(p) && seen.add(p),
    );
  }, [activeTab, openTabs, recents]);
  const [project, setProject] = useState<string>(() => projects[0] ?? "");

  return (
    <>
      <p className="settings-hint">
        Import tickets into the backlog, and have Aditor move them along as their tasks run. Tokens are kept in
        the system keychain, never in <code>settings.json</code> or the repo.
      </p>
      {PROVIDERS.map((p) => (
        <ProviderSection
          key={p}
          provider={p}
          value={integrations[p]}
          status={status[p]}
          project={project}
          onStatus={(s) => setStatus((prev) => ({ ...prev, [p]: s }))}
          onNote={onNote}
        />
      ))}

      <div className="picker-section-label">Saved queries</div>
      <div className="setting-row">
        <span className="setting-label">
          Project
          <span className="setting-sub">
            Each refresh turns new matches into tasks in this project's backlog, and marks tasks done when their
            ticket closes.
          </span>
        </span>
        <select className="integration-input" value={project} onChange={(e) => setProject(e.target.value)}>
          {projects.length === 0 && <option value="">Open a project first</option>}
          {projects.map((p) => (
            <option key={p} value={p}>
              {p.split(/[\\/]/).pop()} — {p}
            </option>
          ))}
        </select>
      </div>
      {project && (
        <QueryList
          queries={trackerQueries[project] ?? []}
          connected={PROVIDERS.filter((p) => integrations[p].connected)}
          onChange={(next) => patch({ trackerQueries: { ...settings().trackerQueries, [project]: next } })}
        />
      )}

      <div className="setting-row">
        <span className="setting-label">
          Refresh every
          <span className="setting-sub">
            While a project is open, and whenever the window gets focus (at most once a minute). Only tickets
            updated since the last refresh are fetched.
          </span>
        </span>
        <div className="seg">
          {[0, 1, 5, 15, 30].map((n) => (
            <button
              key={n}
              className="seg-btn"
              data-active={trackerRefreshMinutes === n}
              onClick={() => patch({ trackerRefreshMinutes: n })}
            >
              {n === 0 ? "Focus only" : `${n} min`}
            </button>
          ))}
        </div>
      </div>
    </>
  );
}

interface SectionProps {
  provider: Provider;
  value: Integration;
  status: ConnStatus | undefined;
  /** The project GitHub's labels come from. */
  project: string;
  onStatus(s: ConnStatus): void;
  onNote(text: string): void;
}

function ProviderSection({ provider: p, value, status, project, onStatus, onNote }: SectionProps) {
  const [secret, setSecret] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [states, setStates] = useState<string[] | null>(null);
  const label = PROVIDER_LABEL[p];
  const connected = value.connected;

  const loadStates = async (quiet: boolean) => {
    try {
      const list = await trackerStates(p === "github" ? project || null : null, connOf(p));
      setStates(list);
      return list;
    } catch (e) {
      if (!quiet) setError(message(e));
      return null;
    }
  };

  useEffect(() => {
    if (connected) void loadStates(true);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- reload when the connection or project changes
  }, [connected, p === "github" ? project : null]);

  const connect = async () => {
    setBusy(true);
    setError(null);
    try {
      const account = await trackerConnect(connOf(p), secret.trim() || null);
      setSecret("");
      patchIntegration(p, { connected: true, account });
      onStatus({ provider: p, connected: true, via: secret.trim() || p !== "github" ? "token" : "gh" });
      onNote(`Connected to ${label} as ${account}.`);
      // A default the tracker has no state for would fail every push: drop it.
      const list = await loadStates(true);
      if (list) {
        const m = { ...settings().integrations[p].mapping };
        for (const e of EVENTS) {
          if (m[e.key] && !list.some((s) => s.toLowerCase() === m[e.key].toLowerCase())) {
            if (!(p === "github" && m[e.key].startsWith("label:"))) m[e.key] = "";
          }
        }
        patchIntegration(p, { mapping: m });
      }
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };

  const disconnect = async () => {
    setBusy(true);
    try {
      await trackerDisconnect(p);
      patchIntegration(p, { connected: false, account: null });
      setStates(null);
      onStatus({ provider: p, connected: false, via: null });
      // GitHub may still be reachable through gh.
      const after = await trackerStatus();
      const gh = after.find((s) => s.provider === p);
      if (gh?.connected) {
        patchIntegration(p, { connected: true });
        onStatus(gh);
        onNote("The saved token is removed; Aditor still reaches GitHub through the GitHub CLI's login.");
      }
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };

  const via = status?.via === "gh" ? " through the GitHub CLI" : "";

  return (
    <section className="integration">
      <div className="picker-section-label">{label}</div>
      <div className="setting-row">
        <span className="setting-label">
          {connected ? `Connected${value.account ? ` as ${value.account}` : ""}${via}` : "Not connected"}
          <span className="setting-sub">{SECRET_HELP[p]}</span>
        </span>
        {connected ? (
          <button className="modal-cancel" disabled={busy} onClick={() => void disconnect()}>
            {p === "github" && status?.via === "gh" ? "Check again" : "Disconnect"}
          </button>
        ) : null}
      </div>

      {!connected && (
        <div className="integration-fields">
          {p === "jira" && (
            <>
              <input
                className="integration-input"
                placeholder="Site: acme.atlassian.net"
                value={value.site}
                spellCheck={false}
                onChange={(e) => patchIntegration(p, { site: e.target.value })}
              />
              <input
                className="integration-input"
                placeholder="Email"
                value={value.email}
                spellCheck={false}
                onChange={(e) => patchIntegration(p, { email: e.target.value })}
              />
            </>
          )}
          {p === "plane" && (
            <>
              <input
                className="integration-input"
                placeholder="API URL (empty for Plane Cloud)"
                value={value.site}
                spellCheck={false}
                onChange={(e) => patchIntegration(p, { site: e.target.value })}
              />
              <input
                className="integration-input"
                placeholder="Workspace slug"
                value={value.workspace}
                spellCheck={false}
                onChange={(e) => patchIntegration(p, { workspace: e.target.value })}
              />
            </>
          )}
          <input
            className="integration-input"
            type="password"
            placeholder={SECRET_LABEL[p]}
            value={secret}
            autoComplete="off"
            spellCheck={false}
            onChange={(e) => setSecret(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && void connect()}
          />
          <button
            className="modal-primary"
            disabled={busy || (p !== "github" && !secret.trim())}
            onClick={() => void connect()}
          >
            {busy ? "Checking…" : "Connect"}
          </button>
        </div>
      )}
      {error && <div className="modal-error integration-error">{error}</div>}

      {connected && (
        <>
          <div className="setting-row">
            <span className="setting-label">
              Update tickets
              <span className="setting-sub">
                Move a linked ticket as its task moves, and comment with the branch, pull request or summary. A
                push that fails is retried on the next refresh.
              </span>
            </span>
            <div className="seg">
              <button className="seg-btn" data-active={!value.push} onClick={() => patchIntegration(p, { push: false })}>
                Off
              </button>
              <button className="seg-btn" data-active={value.push} onClick={() => patchIntegration(p, { push: true })}>
                On
              </button>
            </div>
          </div>
          {value.push &&
            EVENTS.map((e) => (
              <div className="setting-row" key={e.key}>
                <span className="setting-label">
                  {e.label}
                  <span className="setting-sub">{e.sub}</span>
                </span>
                <select
                  className="integration-input"
                  value={value.mapping[e.key]}
                  onFocus={() => states === null && void loadStates(false)}
                  onChange={(ev) => patchIntegration(p, { mapping: { ...value.mapping, [e.key]: ev.target.value } })}
                >
                  <option value="">Leave the ticket as it is</option>
                  {[...new Set([...(states ?? []), ...(value.mapping[e.key] ? [value.mapping[e.key]] : [])])].map(
                    (s) => (
                      <option key={s} value={s}>
                        {stateLabel(p, s)}
                      </option>
                    ),
                  )}
                </select>
              </div>
            ))}
        </>
      )}
    </section>
  );
}

function stateLabel(p: Provider, s: string): string {
  if (p !== "github") return `Move to ${s}`;
  if (s === "close") return "Close the issue";
  if (s === "open") return "Reopen the issue";
  return s.startsWith("label:") ? `Label ${s.slice(6)}` : s;
}

interface QueryProps {
  queries: SavedQuery[];
  connected: Provider[];
  onChange(next: SavedQuery[]): void;
}

function QueryList({ queries, connected, onChange }: QueryProps) {
  const set = (i: number, next: Partial<SavedQuery>) =>
    onChange(queries.map((q, j) => (j === i ? { ...q, ...next } : q)));
  return (
    <div className="integration-queries">
      {queries.map((q, i) => (
        <div className="integration-query" key={i}>
          <select
            className="integration-input"
            value={q.provider}
            onChange={(e) => set(i, { provider: e.target.value as Provider })}
          >
            {PROVIDERS.map((p) => (
              <option key={p} value={p}>
                {PROVIDER_LABEL[p]}
                {connected.includes(p) ? "" : " (not connected)"}
              </option>
            ))}
          </select>
          <input
            className="integration-input grow"
            value={q.query}
            placeholder={QUERY_HINT[q.provider]}
            spellCheck={false}
            onChange={(e) => set(i, { query: e.target.value })}
          />
          <button
            className="modal-cancel"
            aria-label="Remove query"
            onClick={() => onChange(queries.filter((_, j) => j !== i))}
          >
            Remove
          </button>
        </div>
      ))}
      <button
        className="modal-cancel"
        disabled={connected.length === 0}
        title={connected.length === 0 ? "Connect a tracker first" : undefined}
        onClick={() => onChange([...queries, { provider: connected[0] ?? "github", query: "" }])}
      >
        Add query
      </button>
    </div>
  );
}
