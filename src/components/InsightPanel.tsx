import type { AgentInfo } from "../pty/api";
import type { SessionSummary } from "../agents/api";
import type { InsightTab } from "../settings/schema";
import { patchLayout, useSetting } from "../settings/store";
import { chordHint } from "../shortcuts/store";
import { AgentSessions, useAgentSessions } from "./AgentSessions";
import { AgentSubagents, runningSubagents } from "./AgentSubagents";
import { AgentTasks, useAgentTasks } from "./AgentTasks";
import { formatCost, STATUS_GLYPH, type Task } from "../tasks/api";

/** The backlog task the session on screen implements. */
export interface TaskCard {
  task: Task;
  /** Its Claude Code session, whose spend is the run's cost so far. */
  sessionId: string;
  onOpen(): void;
}

interface Props {
  agent: AgentInfo | null;
  workspace: string;
  refreshToken: number;
  onAccountChanged(): void;
  /** A session row's Resume: continue it, or show the tab it runs in. */
  onResume(session: SessionSummary): void;
  onClose(): void;
  task?: TaskCard | null;
}

/** Tab glyphs, drawn like the rail's: stroked in `currentColor`. */
const InfoIcon = () => (
  <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor"
    strokeWidth="1.3" strokeLinecap="round" focusable="false" aria-hidden="true">
    <circle cx="8" cy="8" r="6.25" />
    <path d="M8 7.25v4" />
    <circle cx="8" cy="4.9" r="0.4" fill="currentColor" />
  </svg>
);

const TasksIcon = () => (
  <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor"
    strokeWidth="1.3" strokeLinecap="round" strokeLinejoin="round" focusable="false"
    aria-hidden="true">
    <path d="M1.75 3.5l1.25 1.25 2.25-2.5" />
    <path d="M1.75 8.5l1.25 1.25 2.25-2.5" />
    <rect x="2" y="12" width="2.75" height="2.5" rx="0.5" />
    <path d="M7.5 3.5h7M7.5 8.5h7M7.5 13.25h7" />
  </svg>
);

/** Two linked nodes: a parent and the agent it spawned. */
const SubagentsIcon = () => (
  <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor"
    strokeWidth="1.3" strokeLinecap="round" strokeLinejoin="round" focusable="false"
    aria-hidden="true">
    <rect x="1.75" y="1.75" width="5" height="4.5" rx="1" />
    <rect x="9.25" y="9.75" width="5" height="4.5" rx="1" />
    <path d="M4.25 6.25v3.75a2 2 0 0 0 2 2h3" />
  </svg>
);

const HEADINGS: Record<InsightTab, string> = {
  info: "",
  tasks: " · Tasks",
  subagents: " · Subagents",
};

/**
 * The right-hand agent panel: whichever tab is selected, with the tab strip on
 * the window's outer edge -- the rail's strip, mirrored.
 */
export function InsightPanel({ agent, onClose, task, ...info }: Props) {
  const tab = useSetting((s) => s.layout.insightTab);
  const tasks = useAgentTasks();
  const { data, error, patchLimits } = useAgentSessions(
    agent?.id ?? null,
    info.workspace,
    info.refreshToken,
  );
  const sessions = data?.sessions ?? [];
  const running = runningSubagents(sessions);
  const done = tasks.filter((t) => t.status === "completed").length;
  const select = (t: InsightTab) => patchLayout({ insightTab: t });

  return (
    <>
      <div className="insight-inner">
        <div className="insight-bar">
          <span className="insight-heading">
            {agent?.label ?? "Agent"}
            {HEADINGS[tab]}
          </span>
          <button className="insight-close" onClick={onClose} title="Hide panel">
            ✕
          </button>
        </div>

        {/* All stay mounted, as in the rail: remounting one would fold every
            expanded row. */}
        <div className="insight-body" hidden={tab !== "info"}>
          <AgentSessions
            agent={agent}
            data={data}
            error={error}
            onLimits={patchLimits}
            refreshToken={info.refreshToken}
            onAccountChanged={info.onAccountChanged}
            onResume={info.onResume}
          />
        </div>
        <div className="insight-body" hidden={tab !== "tasks"}>
          {task && <TaskCardView card={task} cost={sessions.find((s) => s.id === task.sessionId)?.totals.costUsd ?? null} />}
          <AgentTasks agent={agent} tasks={tasks} />
        </div>
        <div className="insight-body" hidden={tab !== "subagents"}>
          <AgentSubagents agent={agent} sessions={sessions} onShow={info.onResume} />
        </div>
      </div>

      <nav className="rail-tabs insight-tabs" role="tablist" aria-orientation="vertical">
        <button
          className="rail-tab"
          role="tab"
          aria-selected={tab === "info"}
          aria-label="Agent info"
          title={chordHint("Agent info", "focus.agentInfo")}
          onClick={() => select("info")}
        >
          <InfoIcon />
        </button>
        <button
          className="rail-tab"
          role="tab"
          aria-selected={tab === "tasks"}
          aria-label="Tasks"
          title={chordHint("Tasks", "focus.agentTasks")}
          onClick={() => select("tasks")}
        >
          <TasksIcon />
          {tasks.length > 0 && (
            <span className="rail-tab-badge">
              {done}/{tasks.length}
            </span>
          )}
        </button>
        <button
          className="rail-tab"
          role="tab"
          aria-selected={tab === "subagents"}
          aria-label="Subagents"
          title={chordHint("Subagents", "focus.agentSubagents")}
          onClick={() => select("subagents")}
        >
          <SubagentsIcon />
          {running > 0 && <span className="rail-tab-badge">{running}</span>}
        </button>
      </nav>
    </>
  );
}

/** The task behind the session: what it is, how far along, what it cost. */
function TaskCardView({ card, cost }: { card: TaskCard; cost: number | null }) {
  const { task } = card;
  const done = task.criteria.filter((c) => c.done).length;
  return (
    <button className="task-card" onClick={card.onOpen} title="Open the task">
      <span className="task-card-glyph" data-status={task.status} aria-hidden>
        {STATUS_GLYPH[task.status]}
      </span>
      <span className="task-card-body">
        <span className="task-card-title">{task.title}</span>
        <span className="task-card-meta">
          {task.criteria.length > 0 && `${done}/${task.criteria.length} criteria`}
          {task.criteria.length > 0 && cost !== null && " · "}
          {cost !== null && formatCost(cost)}
        </span>
      </span>
    </button>
  );
}
