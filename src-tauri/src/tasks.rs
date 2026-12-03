//! The Backlog: a project's tasks, each a markdown file with frontmatter in
//! `<project>/.aditor/tasks/`, and the runs that implement them -- a worktree,
//! a branch and a Claude Code session each -- in a store of the machine's own,
//! `~/.aditor/projects/<hash>/runs.json`.
//!
//! What is worth sharing goes in the repo; what only means something on this
//! machine (session ids, worktree paths, cost) stays out of it, so it never
//! lands in git history or conflicts between teammates.
//!
//! A task's status follows its live run: `pty.rs` links a PTY to its task when
//! it spawns one, and the signals Aditor already has -- the agent's own status
//! (`status.rs`), a question or review it is waiting on (`mcp.rs`), its exit --
//! move the task along here. The file says the status at every step, so a
//! task edited by hand, by the agent or by `git pull` reads the same way.
//!
//! The frontmatter parser is deliberately small: `key: value` lines, quoted
//! strings and flow lists. Everything it does not understand is kept as it
//! was, and the body is written back byte for byte when only the frontmatter
//! changes.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use git2::{BranchType, Oid, Repository, StatusOptions};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::fs::{workspace_root, Workspace};
use crate::git::{run_git, text_diff, FileDiff};
use crate::platform::{canonicalize, home_dir, path_string};
use crate::worktree::{self, WorktreeInfo};

/// Where a project's tasks live, relative to its root.
const TASKS_DIR: &str = ".aditor/tasks";

/// `tasks://changed`: a project's tasks or runs moved.
const CHANGED: &str = "tasks://changed";

/// Every status a task can have, in the order the PRD's flow takes them.
const STATUSES: [&str; 6] = ["todo", "in_progress", "needs_you", "review", "done", "abandoned"];
const PRIORITIES: [&str; 3] = ["low", "normal", "high"];

/// How long a run `task_start` recorded may wait for its session to spawn
/// before a listing counts it as one that never started.
const START_GRACE: Duration = Duration::from_secs(120);

/// The most files a review lists; a branch past this is not a review.
const MAX_REVIEW_FILES: usize = 300;

// ------------------------------------------------------------ frontmatter ---

/// A task file split at its frontmatter: the lines between the `---` fences,
/// as written, and everything after the closing fence, untouched.
#[derive(Debug, Clone)]
struct Doc {
    front: Vec<String>,
    body: String,
}

impl Doc {
    fn parse(text: &str) -> Doc {
        let mut lines = text.split_inclusive('\n');
        if let Some(first) = lines.next() {
            if first.trim_end() == "---" {
                let mut front = Vec::new();
                let mut consumed = first.len();
                for line in lines {
                    consumed += line.len();
                    if line.trim_end() == "---" {
                        return Doc { front, body: text[consumed..].to_string() };
                    }
                    front.push(line.trim_end_matches(['\r', '\n']).to_string());
                }
            }
        }
        // No frontmatter, or one never closed: it is all body.
        Doc { front: Vec::new(), body: text.to_string() }
    }

    fn render(&self) -> String {
        let mut out = String::from("---\n");
        for line in &self.front {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("---\n");
        out.push_str(&self.body);
        out
    }

    /// The line holding top-level `key`, if any.
    fn line_of(&self, key: &str) -> Option<usize> {
        self.front.iter().position(|l| {
            l.strip_prefix(key)
                .is_some_and(|rest| rest.starts_with(':'))
        })
    }

    /// The raw value of top-level `key`, comment and all.
    fn raw(&self, key: &str) -> Option<&str> {
        let i = self.line_of(key)?;
        Some(self.front[i][key.len() + 1..].trim())
    }

    fn get(&self, key: &str) -> Option<String> {
        let v = scalar(self.raw(key)?);
        (!v.is_empty()).then_some(v)
    }

    /// A flow list `[a, b]`, or a block list of `- a` lines under the key.
    fn list(&self, key: &str) -> Vec<String> {
        let Some(i) = self.line_of(key) else { return Vec::new() };
        let raw = self.front[i][key.len() + 1..].trim();
        if raw.starts_with('[') {
            return flow_list(raw);
        }
        self.front[i + 1..]
            .iter()
            .take_while(|l| l.starts_with(' ') || l.starts_with('\t') || l.starts_with('-'))
            .filter_map(|l| l.trim().strip_prefix("- ").map(scalar))
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// `parent.key` from an indented block under a top-level `parent:`.
    fn nested(&self, parent: &str, key: &str) -> Option<String> {
        let i = self.line_of(parent)?;
        self.front[i + 1..]
            .iter()
            .take_while(|l| l.starts_with(' ') || l.starts_with('\t'))
            .find_map(|l| {
                let rest = l.trim().strip_prefix(key)?.strip_prefix(':')?;
                Some(scalar(rest.trim()))
            })
            .filter(|v| !v.is_empty())
    }

    /// Set top-level `key` to an already formatted YAML value, keeping a
    /// trailing comment the line had. A block value under the key goes.
    fn set(&mut self, key: &str, value: &str) {
        let line = format!("{key}: {value}");
        match self.line_of(key) {
            Some(i) => {
                let comment = comment_of(&self.front[i][key.len() + 1..]);
                self.front[i] = match comment {
                    Some(c) => format!("{line}  {c}"),
                    None => line,
                };
                while self
                    .front
                    .get(i + 1)
                    .is_some_and(|l| l.starts_with("  - ") || l.starts_with("- "))
                {
                    self.front.remove(i + 1);
                }
            }
            None => self.front.push(line),
        }
    }

    /// Set top-level `parent` to a block of `key: value` lines, each value
    /// already formatted, in place of whatever block it had.
    fn set_block(&mut self, parent: &str, entries: &[(&str, String)]) {
        let mut lines = vec![format!("{parent}:")];
        lines.extend(entries.iter().map(|(k, v)| format!("  {k}: {v}")));
        match self.line_of(parent) {
            Some(i) => {
                let end = self.front[i + 1..]
                    .iter()
                    .position(|l| !(l.starts_with(' ') || l.starts_with('\t')))
                    .map_or(self.front.len(), |p| i + 1 + p);
                self.front.splice(i..end, lines);
            }
            None => self.front.extend(lines),
        }
    }
}

/// A trailing ` # comment` on a raw value, outside any quotes.
fn comment_of(raw: &str) -> Option<&str> {
    let mut quote: Option<char> = None;
    let mut prev = ' ';
    for (i, c) in raw.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' && prev.is_whitespace() => return Some(raw[i..].trim_end()),
            None => {}
        }
        prev = c;
    }
    None
}

/// One YAML scalar as text: quoted or plain, comment dropped.
fn scalar(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(o) => out.push(o),
                    None => break,
                },
                _ => out.push(c),
            }
        }
        return out;
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    break;
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    let plain = match comment_of(raw) {
        Some(c) => &raw[..raw.len() - c.len()],
        None => raw,
    };
    let plain = plain.trim();
    if plain == "~" || plain == "null" {
        String::new()
    } else {
        plain.to_string()
    }
}

/// `[a, "b, c", d]` -> its items.
fn flow_list(raw: &str) -> Vec<String> {
    let inner = raw.trim_start_matches('[');
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in inner.chars() {
        match quote {
            Some(q) => {
                cur.push(c);
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => {
                    quote = Some(c);
                    cur.push(c);
                }
                ',' => items.push(std::mem::take(&mut cur)),
                ']' => break,
                _ => cur.push(c),
            },
        }
    }
    items.push(cur);
    items.iter().map(|s| scalar(s)).filter(|s| !s.is_empty()).collect()
}

/// `s` as a YAML scalar: plain when that reads back the same, else quoted.
fn yaml_str(s: &str) -> String {
    let plain_ok = !s.is_empty()
        && s.trim() == s
        && !s.starts_with(|c: char| "-?:,[]{}#&*!|>'\"%@`".contains(c))
        && !s.contains(": ")
        && !s.contains(" #")
        && !s.ends_with(':')
        && !s.contains(['\n', '\r', '\t'])
        && !matches!(s.to_ascii_lowercase().as_str(), "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~")
        && s.parse::<f64>().is_err();
    if plain_ok {
        s.to_string()
    } else {
        let escaped = s
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\t', "\\t");
        format!("\"{escaped}\"")
    }
}

fn yaml_list(items: &[String]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|s| {
            let v = yaml_str(s);
            if !v.starts_with('"') && s.contains([',', '[', ']']) {
                format!("\"{s}\"")
            } else {
                v
            }
        })
        .collect();
    format!("[{}]", parts.join(", "))
}

// ------------------------------------------------------------------ body ---

/// A checkbox list item in the body: which line, whether ticked, its text,
/// and whether it sits under an Acceptance criteria heading.
struct Checkbox {
    line: usize,
    done: bool,
    text: String,
    criterion: bool,
}

/// `- [ ] text`, `* [x] text`, `1. [ ] text` -> (done, text).
fn parse_checkbox(line: &str) -> Option<(bool, &str)> {
    let t = line.trim_start();
    let rest = if let Some(r) = t.strip_prefix(['-', '*', '+']) {
        r
    } else {
        let digits = t.len() - t.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits == 0 {
            return None;
        }
        t[digits..].strip_prefix(['.', ')'])?
    };
    let rest = rest.strip_prefix(' ')?.trim_start();
    let done = match rest.get(..3)? {
        "[ ]" => false,
        "[x]" | "[X]" => true,
        _ => return None,
    };
    let after = &rest[3..];
    if !(after.is_empty() || after.starts_with(' ')) {
        return None;
    }
    Some((done, after.trim()))
}

/// `## Heading` -> (2, "Heading").
fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.len() - line.trim_start_matches('#').len();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = &line[level..];
    if !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    Some((level, rest.trim()))
}

fn checkboxes(body: &str) -> Vec<Checkbox> {
    let mut out = Vec::new();
    let mut fence: Option<&str> = None;
    // The level of the Acceptance criteria heading while inside its section.
    let mut criteria: Option<usize> = None;
    for (i, line) in body.lines().enumerate() {
        let t = line.trim_start();
        if let Some(f) = fence {
            if t.starts_with(f) {
                fence = None;
            }
            continue;
        }
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = Some(&t[..3]);
            continue;
        }
        if let Some((level, text)) = heading(line) {
            if text.to_ascii_lowercase().starts_with("acceptance criteria") {
                criteria = Some(level);
            } else if criteria.is_some_and(|l| level <= l) {
                criteria = None;
            }
            continue;
        }
        if let Some((done, text)) = parse_checkbox(line) {
            out.push(Checkbox { line: i, done, text: text.to_string(), criterion: criteria.is_some() });
        }
    }
    out
}

/// The task's acceptance criteria: the checkboxes under its Acceptance
/// criteria heading, or every checkbox when it has no such section.
fn criteria_of(body: &str) -> Vec<Criterion> {
    let all = checkboxes(body);
    let scoped = all.iter().any(|c| c.criterion);
    all.iter()
        .enumerate()
        .filter(|(_, c)| !scoped || c.criterion)
        .map(|(at, c)| Criterion { text: c.text.clone(), done: c.done, at })
        .collect()
}

/// Tick or untick the `at`th checkbox of the body.
fn set_checkbox(body: &str, at: usize, done: bool) -> Result<String, String> {
    let target = checkboxes(body)
        .into_iter()
        .nth(at)
        .ok_or_else(|| format!("The task has no checkbox {at}."))?
        .line;
    let mut out = String::with_capacity(body.len());
    for (i, line) in body.split_inclusive('\n').enumerate() {
        if i == target {
            let open = line.find('[').expect("a checkbox line has a bracket");
            out.push_str(&line[..open + 1]);
            out.push(if done { 'x' } else { ' ' });
            out.push_str(&line[open + 2..]);
        } else {
            out.push_str(line);
        }
    }
    Ok(out)
}

/// Append `- line` at the end of the `## Notes` section, adding it if missing.
fn append_note(body: &str, note: &str) -> String {
    let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
    let start = lines.iter().position(|l| {
        heading(l).is_some_and(|(level, text)| level == 2 && text.eq_ignore_ascii_case("notes"))
    });
    let entry = format!("- {note}");
    match start {
        Some(s) => {
            let end = lines[s + 1..]
                .iter()
                .position(|l| heading(l).is_some_and(|(level, _)| level <= 2))
                .map_or(lines.len(), |p| s + 1 + p);
            let last = (s..end).rev().find(|&i| !lines[i].trim().is_empty()).unwrap_or(s);
            lines.insert(last + 1, entry);
        }
        None => {
            while lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.pop();
            }
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push("## Notes".to_string());
            lines.push(entry);
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

// ----------------------------------------------------------------- tasks ---

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Criterion {
    text: String,
    done: bool,
    /// Its place among all the body's checkboxes: what `check` takes.
    at: usize,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    id: String,
    title: String,
    status: String,
    priority: String,
    labels: Vec<String>,
    created: Option<String>,
    updated: Option<String>,
    source: String,
    verify: Option<String>,
    /// The task an agent was working on when it filed this one.
    parent: Option<String>,
    /// The ticket, for a task linked to a tracker.
    url: Option<String>,
    external_ref: Option<String>,
    /// github | linear | jira | plane, for a linked task.
    provider: Option<String>,
    /// The tracker's own state, as last pulled.
    external_state: Option<String>,
    /// When it was last pulled with a change.
    synced: Option<String>,
    /// Absolute path of the task file.
    file: String,
    body: String,
    criteria: Vec<Criterion>,
    runs: Vec<RunView>,
}

impl Task {
    fn from_doc(doc: &Doc, file: &Path) -> Task {
        let stem = file.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let title = doc
            .get("title")
            .or_else(|| doc.body.lines().find_map(|l| heading(l).map(|(_, t)| t.to_string())))
            .unwrap_or_else(|| stem.clone());
        let status = doc
            .get("status")
            .filter(|s| STATUSES.contains(&s.as_str()))
            .unwrap_or_else(|| "todo".into());
        let priority = doc
            .get("priority")
            .filter(|s| PRIORITIES.contains(&s.as_str()))
            .unwrap_or_else(|| "normal".into());
        Task {
            // A file written by hand without one goes by its name.
            id: doc.get("id").unwrap_or(stem),
            title,
            status,
            priority,
            labels: doc.list("labels"),
            created: doc.get("created"),
            updated: doc.get("updated"),
            source: doc.get("source").unwrap_or_else(|| "local".into()),
            verify: doc.get("verify"),
            parent: doc.get("parent"),
            url: doc.nested("external", "url"),
            external_ref: doc.nested("external", "ref"),
            provider: doc.nested("external", "provider"),
            external_state: doc.nested("external", "state"),
            synced: doc.nested("external", "synced"),
            file: path_string(file),
            criteria: criteria_of(&doc.body),
            body: doc.body.clone(),
            runs: Vec::new(),
        }
    }
}

fn tasks_dir(root: &Path) -> PathBuf {
    root.join(TASKS_DIR)
}

/// Every task file in the project, parsed.
fn read_all(root: &Path) -> Vec<(PathBuf, Doc)> {
    let Ok(entries) = std::fs::read_dir(tasks_dir(root)) else { return Vec::new() };
    let mut out: Vec<(PathBuf, Doc)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "md") && p.is_file())
        .filter_map(|p| {
            let text = std::fs::read_to_string(&p).ok()?;
            Some((p, Doc::parse(&text)))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Task `id`'s file.
fn find(root: &Path, id: &str) -> Result<PathBuf, String> {
    read_all(root)
        .into_iter()
        .find(|(p, d)| Task::from_doc(d, p).id == id)
        .map(|(p, _)| p)
        .ok_or_else(|| format!("No task {id} in this project."))
}

fn load(root: &Path, id: &str) -> Result<Task, String> {
    let file = find(root, id)?;
    let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
    let mut task = Task::from_doc(&Doc::parse(&text), &file);
    task.runs = view_runs(None, runs_of(root, id));
    Ok(task)
}

/// `runs` for the frontend: whether each is on disk still, and, given the
/// app, whether its session is open -- with what a live one has cost so far.
fn view_runs(app: Option<&AppHandle>, runs: Vec<Run>) -> Vec<RunView> {
    runs.into_iter()
        .map(|mut run| {
            let live = app.is_some_and(|a| a.state::<TaskState>().session_live(&run.session));
            if live {
                if let Some(a) = app {
                    let agents = a.state::<crate::agents::AgentState>();
                    if let Some(c) = crate::agents::session_cost(&agents, Path::new(&run.worktree), &run.session) {
                        run.cost_usd = Some(c);
                    }
                }
            }
            let present = Path::new(&run.worktree).is_dir();
            RunView { run, live, present }
        })
        .collect()
}

/// One write path for every change to a task file. The file is read, changed
/// and written back only if nothing else wrote it in between -- an agent
/// editing it with its own tools, a `git pull` -- else the change is applied
/// again to what is there now.
static WRITE_GATE: Mutex<()> = Mutex::new(());

fn modify(file: &Path, change: impl Fn(&mut Doc) -> Result<(), String>) -> Result<Doc, String> {
    let _gate = WRITE_GATE.lock().unwrap_or_else(|e| e.into_inner());
    for _ in 0..5 {
        let before = std::fs::metadata(file).and_then(|m| m.modified()).map_err(|e| e.to_string())?;
        let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
        let mut doc = Doc::parse(&text);
        change(&mut doc)?;
        let out = doc.render();
        if out == text {
            return Ok(doc);
        }
        let now = std::fs::metadata(file).and_then(|m| m.modified()).map_err(|e| e.to_string())?;
        if now != before {
            continue;
        }
        crate::accounts::rewrite_preserving_mode(file, out.as_bytes())?;
        return Ok(doc);
    }
    Err("The task file kept changing while Aditor tried to update it.".into())
}

/// Set a task's status, and its `updated` stamp with it.
fn write_status(root: &Path, id: &str, status: &str) -> Result<(), String> {
    let file = find(root, id)?;
    modify(&file, |doc| {
        if doc.get("status").as_deref() != Some(status) {
            doc.set("status", status);
            doc.set("updated", &now_iso());
        }
        Ok(())
    })?;
    Ok(())
}

/// A lowercase, dash-separated name for a file or a branch.
fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 48 {
            break;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "task".into()
    } else {
        out
    }
}

fn random_base36(n: usize) -> String {
    let mut buf = vec![0u8; n];
    let _ = getrandom::fill(&mut buf);
    buf.iter()
        .map(|b| char::from_digit(u32::from(*b) % 36, 36).unwrap_or('0'))
        .collect()
}

/// A Claude Code session id for a run, so the run is linked to its session
/// before the agent prints anything.
fn new_session_id() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// Now, as `2026-12-02T10:14:00Z`.
pub(crate) fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    iso(secs)
}

pub(crate) fn iso(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    title: String,
    body: Option<String>,
    labels: Option<Vec<String>>,
    source: Option<String>,
    parent: Option<String>,
    priority: Option<String>,
}

/// The body a new task starts with: the sections the handoff prompt and the
/// task tab expect, with `detail` as its goal.
fn starter_body(detail: &str) -> String {
    let detail = detail.trim();
    format!(
        "## Goal\n{}\n\n## Acceptance criteria\n- [ ] \n\n## Relevant files\n\n## Notes\n",
        if detail.is_empty() { "" } else { detail }
    )
}

fn create_in(root: &Path, draft: Draft) -> Result<Task, String> {
    let title = draft.title.trim();
    if title.is_empty() {
        return Err("A task needs a title.".into());
    }
    let dir = tasks_dir(root);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let base = slug(title);
    let file = (1..1000)
        .map(|n| if n == 1 { dir.join(format!("{base}.md")) } else { dir.join(format!("{base}-{n}.md")) })
        .find(|p| !p.exists())
        .ok_or("Too many tasks share that name.")?;
    let now = now_iso();
    let mut doc = Doc { front: Vec::new(), body: String::new() };
    doc.set("id", &format!("t_{}", random_base36(6)));
    doc.set("title", &yaml_str(title));
    doc.set("status", "todo");
    let priority = draft
        .priority
        .filter(|p| PRIORITIES.contains(&p.as_str()))
        .unwrap_or_else(|| "normal".into());
    doc.set("priority", &priority);
    doc.set("labels", &yaml_list(&draft.labels.unwrap_or_default()));
    doc.set("created", &now);
    doc.set("updated", &now);
    doc.set("source", &yaml_str(draft.source.as_deref().unwrap_or("local")));
    if let Some(parent) = draft.parent.filter(|p| !p.is_empty()) {
        doc.set("parent", &yaml_str(&parent));
    }
    doc.body = match draft.body {
        Some(b) if b.trim_start().starts_with('#') => {
            let mut b = b.trim_end().to_string();
            b.push('\n');
            b
        }
        Some(b) => starter_body(&b),
        None => starter_body(""),
    };
    let text = doc.render();
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Task::from_doc(&doc, &file))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    at: usize,
    done: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Patch {
    title: Option<String>,
    status: Option<String>,
    priority: Option<String>,
    labels: Option<Vec<String>>,
    verify: Option<String>,
    check: Option<Check>,
}

fn update_in(root: &Path, id: &str, patch: &Patch) -> Result<Task, String> {
    if let Some(s) = &patch.status {
        if !STATUSES.contains(&s.as_str()) {
            return Err(format!("{s} is not a task status."));
        }
    }
    if let Some(p) = &patch.priority {
        if !PRIORITIES.contains(&p.as_str()) {
            return Err(format!("{p} is not a priority."));
        }
    }
    let file = find(root, id)?;
    modify(&file, |doc| {
        if let Some(t) = patch.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            doc.set("title", &yaml_str(t));
        }
        if let Some(s) = &patch.status {
            doc.set("status", s);
        }
        if let Some(p) = &patch.priority {
            doc.set("priority", p);
        }
        if let Some(l) = &patch.labels {
            doc.set("labels", &yaml_list(l));
        }
        if let Some(v) = &patch.verify {
            doc.set("verify", &yaml_str(v.trim()));
        }
        if let Some(c) = &patch.check {
            doc.body = set_checkbox(&doc.body, c.at, c.done)?;
        }
        doc.set("updated", &now_iso());
        Ok(())
    })?;
    load(root, id)
}

// ------------------------------------------------------------------ runs ---

/// One attempt at a task, as this machine remembers it.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    session: String,
    agent: String,
    branch: String,
    base: String,
    /// Where the branch started, so "no work yet" and "merged" can be told apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_commit: Option<String>,
    worktree: String,
    started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended: Option<String>,
    /// running | needs_you | review | merged | abandoned
    outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost_usd: Option<f64>,
    /// The task's `verify` configuration, run against this run's worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verify: Option<Verify>,
    /// `<remote>/<branch>`, once Approve & push has pushed the branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pushed: Option<String>,
    /// The pull request opened for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pr_url: Option<String>,
}

/// A verify run's result, as the review tab shows it.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Verify {
    /// The run configuration's name.
    name: String,
    /// running | passed | failed | error
    state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended: Option<String>,
    /// The worktree's HEAD when it started, so a result from before the
    /// agent's last commit reads as stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    head: Option<String>,
    /// The tail of what it printed, escape sequences stripped.
    #[serde(default)]
    output: String,
}

/// A run as the frontend gets it: what the store says, and what only this
/// moment knows.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RunView {
    #[serde(flatten)]
    run: Run,
    /// Its session is open in Aditor now.
    live: bool,
    /// Its worktree is still on disk, so it can be resumed and reviewed.
    present: bool,
}

type RunStore = BTreeMap<String, Vec<Run>>;

/// `~/.aditor/projects/<hash>/`, the hash being of the project root: what this
/// machine keeps of a project's tasks.
pub(crate) fn project_dir(root: &Path) -> Result<PathBuf, String> {
    let digest = Sha256::digest(path_string(root).as_bytes());
    let hash: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    Ok(home_dir().ok_or("no home directory")?.join(".aditor").join("projects").join(hash))
}

/// `~/.aditor/projects/<hash>/runs.json`.
fn store_path(root: &Path) -> Result<PathBuf, String> {
    Ok(project_dir(root)?.join("runs.json"))
}

static RUNS_GATE: Mutex<()> = Mutex::new(());

fn read_store(path: &Path) -> RunStore {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Read, change and write the project's run store, under one lock.
fn with_runs<T>(root: &Path, f: impl FnOnce(&mut RunStore) -> T) -> Result<T, String> {
    let _gate = RUNS_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let path = store_path(root)?;
    let mut store = read_store(&path);
    let before = serde_json::to_string(&store).unwrap_or_default();
    let out = f(&mut store);
    let after = serde_json::to_string_pretty(&store).map_err(|e| e.to_string())?;
    if serde_json::to_string(&store).unwrap_or_default() != before {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&path, after).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(out)
}

fn runs_of(root: &Path, id: &str) -> Vec<Run> {
    store_path(root)
        .map(|p| read_store(&p).remove(id).unwrap_or_default())
        .unwrap_or_default()
}

/// Change the run of `session`, wherever it is filed.
fn update_run(root: &Path, id: &str, session: &str, f: impl FnOnce(&mut Run)) -> Result<Option<Run>, String> {
    with_runs(root, |store| {
        let run = store.get_mut(id)?.iter_mut().find(|r| r.session == session)?;
        f(run);
        Some(run.clone())
    })
}

/// The run a review, a merge or a discard acts on: `session`'s, else the latest.
fn run_for(root: &Path, id: &str, session: Option<&str>) -> Result<Run, String> {
    let mut runs = runs_of(root, id);
    match session.filter(|s| !s.is_empty()) {
        Some(s) => runs
            .into_iter()
            .find(|r| r.session == s)
            .ok_or_else(|| "That run is no longer recorded on this machine.".to_string()),
        None => runs.pop().ok_or_else(|| "This task has not been started.".to_string()),
    }
}

/// Commits on `branch` since `base_commit`, and whether the worktree holds
/// changes not committed yet: whether a run left anything to look at.
fn work_exists(worktree: &Path, base_commit: Option<&str>) -> bool {
    let Ok(repo) = Repository::open(worktree) else { return false };
    let mut opts = StatusOptions::new();
    opts.include_untracked(true).include_ignored(false);
    if repo.statuses(Some(&mut opts)).is_ok_and(|s| !s.is_empty()) {
        return true;
    }
    let Some(head) = repo.head().ok().and_then(|h| h.target()) else { return false };
    match base_commit.and_then(|b| Oid::from_str(b).ok()) {
        Some(base) => head != base && repo.graph_ahead_behind(head, base).is_ok_and(|(a, _)| a > 0),
        None => false,
    }
}

/// Whether `run`'s branch has been merged into its base since it started.
fn merged(repo: &Repository, run: &Run) -> bool {
    let Some(start) = run.base_commit.as_deref().and_then(|b| Oid::from_str(b).ok()) else {
        return false;
    };
    let tip = |name: &str| repo.find_branch(name, BranchType::Local).ok()?.get().target();
    let (Some(branch), Some(base)) = (tip(&run.branch), tip(&run.base)) else { return false };
    branch != start && (branch == base || repo.graph_descendant_of(base, branch).unwrap_or(false))
}

// ----------------------------------------------------------------- state ---

/// A PTY running a task's session.
#[derive(Clone, Debug)]
struct Link {
    root: PathBuf,
    task: String,
    session: String,
    worktree: PathBuf,
    /// The agent has been busy at least once, so an idle report is the end of
    /// a turn rather than the prompt it starts at.
    busy_seen: bool,
}

/// A start waiting for a slot: the project already has as many task runs
/// going as the user allows at once.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Queued {
    id: String,
    /// How to treat a branch left from an earlier run, as the user said.
    mode: String,
    queued: String,
}

#[derive(Default)]
pub struct TaskState {
    /// PTY id -> the task its session works on.
    links: Mutex<HashMap<String, Link>>,
    /// Sessions `task_start` recorded that have not spawned yet.
    starting: Mutex<HashMap<String, Instant>>,
    /// PTY id -> the project and task a planning session writes the spec of.
    /// Not a run: the task's status does not follow it.
    plans: Mutex<HashMap<String, (PathBuf, String)>>,
    /// Project root -> starts waiting for a slot, oldest first. Kept in memory
    /// only: a queue is for this sitting, not for the next launch.
    queue: Mutex<HashMap<PathBuf, Vec<Queued>>>,
    /// Session -> the process of its verify configuration running now, once
    /// it has one.
    verifying: Mutex<HashMap<String, Option<u32>>>,
}

impl TaskState {
    fn link_of(&self, pty: &str) -> Option<Link> {
        self.links.lock().unwrap().get(pty).cloned()
    }

    /// The PTY running `session`.
    fn pty_of(&self, session: &str) -> Option<(String, Link)> {
        self.links
            .lock()
            .unwrap()
            .iter()
            .find(|(_, l)| l.session == session)
            .map(|(p, l)| (p.clone(), l.clone()))
    }

    fn queued(&self, root: &Path) -> Vec<Queued> {
        self.queue.lock().unwrap().get(root).cloned().unwrap_or_default()
    }

    fn unqueue(&self, root: &Path, id: &str) -> bool {
        let mut queue = self.queue.lock().unwrap();
        let Some(list) = queue.get_mut(root) else { return false };
        let before = list.len();
        list.retain(|q| q.id != id);
        before != list.len()
    }

    fn session_live(&self, session: &str) -> bool {
        self.links.lock().unwrap().values().any(|l| l.session == session)
            || self
                .starting
                .lock()
                .unwrap()
                .get(session)
                .is_some_and(|at| at.elapsed() < START_GRACE)
    }
}

pub(crate) fn emit_changed(app: &AppHandle, root: &Path) {
    let _ = app.emit(CHANGED, json!({ "root": path_string(root) }));
}

/// Move the run of `session` to `outcome`, and its task to `status`, but only
/// when the run is in one of `from` (any state when `from` is empty).
fn transition(app: &AppHandle, link: &Link, from: &[&str], outcome: &str, status: &str) {
    let moved = update_run(&link.root, &link.task, &link.session, |r| {
        if from.is_empty() || from.contains(&r.outcome.as_str()) {
            r.outcome = outcome.to_string();
            if outcome == "running" || outcome == "needs_you" || outcome == "review" {
                r.ended = None;
            }
        }
    });
    let Ok(Some(run)) = moved else { return };
    if run.outcome != outcome {
        return;
    }
    let _ = write_status(&link.root, &link.task, status);
    emit_changed(app, &link.root);
}

/// The project a PTY's tools act on: the main checkout of a worktree session,
/// else the folder it runs in.
pub(crate) fn project_of(cwd: &Path) -> PathBuf {
    worktree::main_of(cwd).unwrap_or_else(|| cwd.to_path_buf())
}

/// `root` as a project whose tasks may be read: an open workspace, or the main
/// checkout of one -- a worktree tab shows its project's backlog.
pub(crate) fn task_root(ws: &Workspace, root: &str) -> Result<PathBuf, String> {
    if let Ok(r) = workspace_root(ws, root) {
        return Ok(r);
    }
    let want = PathBuf::from(root);
    ws.roots()
        .iter()
        .find_map(|open| worktree::main_of(open).filter(|m| *m == want))
        .ok_or_else(|| format!("{root} is not an open project"))
}

/// What `pty_spawn` is told about a session it starts for a task.
#[derive(Deserialize, Clone)]
pub struct TaskRef {
    root: String,
    id: String,
    /// A planning session, writing the task's spec rather than implementing it.
    #[serde(default)]
    plan: bool,
}

/// Link PTY `pty`, just spawned in `cwd` for `task` with Claude Code session
/// `session`. `work` says the session was started to work -- a new run, or
/// sent back with feedback -- rather than reopened to look at.
pub(crate) fn link(app: &AppHandle, ws: &Workspace, pty: &str, task: &TaskRef, session: &str, cwd: &Path, work: bool) -> Result<(), String> {
    let root = task_root(ws, &task.root)?;
    let state = app.state::<TaskState>();
    if task.plan {
        state.plans.lock().unwrap().insert(pty.to_string(), (root.clone(), task.id.clone()));
        emit_changed(app, &root);
        return Ok(());
    }
    let link = Link {
        root,
        task: task.id.clone(),
        session: session.to_string(),
        worktree: cwd.to_path_buf(),
        busy_seen: false,
    };
    state.links.lock().unwrap().insert(pty.to_string(), link.clone());
    state.starting.lock().unwrap().remove(session);
    // File work off the UI thread, where `pty_spawn` runs.
    let app = app.clone();
    std::thread::spawn(move || {
        let from: &[&str] = if work { &[] } else { &["running", "needs_you", "abandoned"] };
        transition(&app, &link, from, "running", "in_progress");
    });
    Ok(())
}

/// What the agent in `pty` reports about itself, through `status.rs`.
pub(crate) fn on_status(app: &AppHandle, pty: &str, status: &str) {
    let state = app.state::<TaskState>();
    let link = {
        let mut links = state.links.lock().unwrap();
        let Some(l) = links.get_mut(pty) else { return };
        if status == "busy" {
            l.busy_seen = true;
        }
        l.clone()
    };
    match status {
        "busy" => transition(app, &link, &["needs_you"], "running", "in_progress"),
        "waiting" => transition(app, &link, &["running"], "needs_you", "needs_you"),
        // Back at its prompt after working, without asking for a review: it
        // is done or has a question, either way the user's turn.
        "idle" if link.busy_seen => transition(app, &link, &["running"], "needs_you", "needs_you"),
        _ => {}
    }
}

/// The agent in `pty` put a question on screen (`waiting`), or it was answered.
pub(crate) fn on_question(app: &AppHandle, pty: &str, waiting: bool) {
    let Some(link) = app.state::<TaskState>().link_of(pty) else { return };
    if waiting {
        transition(app, &link, &["running"], "needs_you", "needs_you");
    } else {
        transition(app, &link, &["needs_you"], "running", "in_progress");
    }
}

/// The agent in `pty` asked for a review, or the user answered it.
pub(crate) fn on_review(app: &AppHandle, pty: &str, decision: Option<&str>) {
    let Some(link) = app.state::<TaskState>().link_of(pty) else { return };
    match decision {
        None => transition(app, &link, &["running", "needs_you"], "review", "review"),
        Some("changes_requested") => transition(app, &link, &["review"], "running", "in_progress"),
        _ => {}
    }
}

/// The session in `pty` has exited: work left behind is for review, none at
/// all sends the task back to the backlog.
pub(crate) fn on_exit(app: &AppHandle, pty: &str) {
    let state = app.state::<TaskState>();
    if let Some((root, _)) = state.plans.lock().unwrap().remove(pty) {
        emit_changed(app, &root);
        return;
    }
    let Some(link) = state.links.lock().unwrap().remove(pty) else { return };
    // A restart spawns the session again before the old PTY's exit lands:
    // the run goes on in the new one.
    if state.session_live(&link.session) {
        return;
    }
    let cost = crate::agents::session_cost(&app.state::<crate::agents::AgentState>(), &link.worktree, &link.session);
    settle(app, &link.root, &link.task, &link.session, cost);
}

/// A run whose session is gone: record its end, and decide what it left.
fn settle(app: &AppHandle, root: &Path, task: &str, session: &str, cost: Option<f64>) {
    // A run settled after the fact -- the app quit with it going -- still has
    // its transcript to count from.
    let cost = cost.or_else(|| {
        let run = runs_of(root, task).into_iter().find(|r| r.session == session)?;
        if run.cost_usd.is_some() {
            return None;
        }
        crate::agents::session_cost(&app.state::<crate::agents::AgentState>(), Path::new(&run.worktree), session)
    });
    let mut status = None;
    let _ = update_run(root, task, session, |r| {
        if r.ended.is_none() {
            r.ended = Some(now_iso());
        }
        if cost.is_some() {
            r.cost_usd = cost;
        }
        if r.outcome == "running" || r.outcome == "needs_you" {
            if work_exists(Path::new(&r.worktree), r.base_commit.as_deref()) {
                r.outcome = "review".into();
                status = Some("review");
            } else {
                r.outcome = "abandoned".into();
                status = Some("todo");
            }
        }
    });
    if let Some(s) = status {
        let _ = write_status(root, task, s);
    }
    emit_changed(app, root);
}

/// Runs whose session is no longer anywhere -- the app quit or crashed with
/// them running -- settled now, and reviewed runs merged since, marked so.
fn reconcile(app: &AppHandle, root: &Path) {
    let state = app.state::<TaskState>();
    let store = store_path(root).map(|p| read_store(&p)).unwrap_or_default();
    let repo = Repository::open(root).ok();
    for (task, runs) in &store {
        for run in runs {
            // A verify the app was closed in the middle of.
            if run.verify.as_ref().is_some_and(|v| v.state == "running")
                && !state.verifying.lock().unwrap().contains_key(&run.session)
            {
                let _ = update_run(root, task, &run.session, |r| {
                    if let Some(v) = r.verify.as_mut() {
                        v.state = "error".into();
                        v.output = "Interrupted: Aditor closed while it ran.".into();
                    }
                });
            }
            let live = state.session_live(&run.session);
            if !live && (run.outcome == "running" || run.outcome == "needs_you") {
                settle(app, root, task, &run.session, None);
            } else if run.outcome == "review" && !live && repo.as_ref().is_some_and(|r| merged(r, run)) {
                let _ = update_run(root, task, &run.session, |r| {
                    r.outcome = "merged".into();
                    r.ended.get_or_insert_with(now_iso);
                });
                let _ = write_status(root, task, "done");
                if let Ok(t) = load(root, task) {
                    queue_push(root, &t, "done", Some(done_comment(root, &t, run)));
                }
            }
        }
    }
}

// ------------------------------------------------------- agent requests ---

/// The task the agent in `pty` works on, if it is a task run.
/// A planning session's task counts too: its tools act on the task it plans.
pub(crate) fn linked(app: &AppHandle, pty: &str) -> Option<(PathBuf, String)> {
    let state = app.state::<TaskState>();
    state
        .link_of(pty)
        .map(|l| (l.root, l.task))
        .or_else(|| state.plans.lock().unwrap().get(pty).cloned())
}

/// Task `id` as its file reads, for `get_task`.
pub(crate) fn task_text(root: &Path, id: &str) -> Result<String, String> {
    let file = find(root, id)?;
    std::fs::read_to_string(&file).map_err(|e| e.to_string())
}

/// `update_task`: tick criteria by their index among the criteria, and set
/// `needs_you` or `review`. Never `done`: only the user can say that.
pub(crate) fn agent_update(app: &AppHandle, pty: &str, root: &Path, id: &str, args: &Value) -> Result<String, String> {
    let task = load(root, id)?;
    let mut ticked = 0;
    if let Some(list) = args["criteria"].as_array() {
        for c in list {
            let index = c["index"].as_u64().ok_or("Each criterion needs an `index`.")? as usize;
            let done = c["done"].as_bool().unwrap_or(true);
            let crit = task.criteria.get(index).ok_or_else(|| {
                format!("The task has {} acceptance criteria; index {index} is not one.", task.criteria.len())
            })?;
            update_in(root, id, &Patch { check: Some(Check { at: crit.at, done }), ..Patch::default() })?;
            ticked += 1;
        }
    }
    let mut said = Vec::new();
    if ticked > 0 {
        said.push(format!("updated {ticked} criteria"));
    }
    if let Some(verify) = args["verify"].as_str() {
        update_in(root, id, &Patch { verify: Some(verify.to_string()), ..Patch::default() })?;
        said.push(match verify.trim() {
            "" => "cleared its verify configuration".to_string(),
            v => format!("its verify configuration is now \"{v}\""),
        });
    }
    if let Some(status) = args["status"].as_str() {
        if app.state::<TaskState>().plans.lock().unwrap().contains_key(pty) {
            return Err("You are planning this task, not implementing it: leave its status as it is.".into());
        }
        match status {
            "needs_you" | "review" | "in_progress" => {}
            "done" => return Err("Only the user can mark a task done. Call request_review instead.".into()),
            other => return Err(format!("{other} is not a status you can set; use needs_you or review.")),
        }
        match app.state::<TaskState>().link_of(pty).filter(|l| l.root == root && l.task == id) {
            Some(link) => {
                let outcome = if status == "in_progress" { "running" } else { status };
                transition(app, &link, &[], outcome, status);
            }
            None => {
                write_status(root, id, status)?;
            }
        }
        said.push(format!("status is now {status}"));
    }
    emit_changed(app, root);
    if said.is_empty() {
        return Ok("Nothing to change.".into());
    }
    let task = load(root, id)?;
    let done = task.criteria.iter().filter(|c| c.done).count();
    Ok(format!("Task {id}: {} ({done}/{} criteria done).", said.join(", "), task.criteria.len()))
}

pub(crate) fn agent_note(app: &AppHandle, root: &Path, id: &str, text: &str) -> Result<String, String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return Err("`text` is empty.".into());
    }
    let file = find(root, id)?;
    let stamp = now_iso();
    modify(&file, |doc| {
        doc.body = append_note(&doc.body, &format!("{} {line}", stamp[..16].replace('T', " ")));
        doc.set("updated", &stamp);
        Ok(())
    })?;
    emit_changed(app, root);
    Ok(format!("Note added to task {id}."))
}

pub(crate) fn agent_create(app: &AppHandle, root: &Path, args: &Value, parent: Option<String>) -> Result<Task, String> {
    let title = args["title"].as_str().ok_or("`title` is required.")?;
    let labels = args["labels"]
        .as_array()
        .map(|l| l.iter().filter_map(Value::as_str).map(str::to_string).collect());
    let task = create_in(
        root,
        Draft {
            title: title.to_string(),
            body: args["body"].as_str().map(str::to_string),
            labels,
            source: Some("agent".into()),
            parent,
            priority: None,
        },
    )?;
    emit_changed(app, root);
    Ok(task)
}

pub(crate) fn agent_list(root: &Path, status: Option<&str>) -> String {
    let tasks: Vec<Task> = read_all(root)
        .iter()
        .map(|(p, d)| Task::from_doc(d, p))
        .filter(|t| status.is_none_or(|s| t.status == s))
        .collect();
    if tasks.is_empty() {
        return match status {
            Some(s) => format!("No task is {s}."),
            None => "The backlog is empty.".into(),
        };
    }
    let mut out = String::new();
    for t in tasks {
        let labels = if t.labels.is_empty() { String::new() } else { format!(" [{}]", t.labels.join(", ")) };
        out.push_str(&format!("- {} ({}): {}{labels}\n", t.id, t.status, t.title));
    }
    out
}

// --------------------------------------------------------- linked tasks ---
//
// A ticket imported from a tracker is an ordinary task file that remembers
// it: `external` in the frontmatter, and an `## Upstream` section that follows
// the ticket's description. A refresh touches only those and the title;
// everything else in the file is Aditor's, and never overwritten by a pull.

/// A task linked to a ticket, as a refresh sees it.
pub(crate) struct Linked {
    pub id: String,
    pub provider: String,
    pub reference: String,
}

pub(crate) fn linked_tasks(root: &Path) -> Vec<Linked> {
    read_all(root)
        .iter()
        .filter_map(|(p, d)| {
            let t = Task::from_doc(d, p);
            Some(Linked { provider: t.provider?, reference: t.external_ref?, id: t.id })
        })
        .collect()
}

/// The task linked to `provider`'s ticket `reference`, if one is.
pub(crate) fn find_linked(root: &Path, provider: &str, reference: &str) -> Option<String> {
    linked_tasks(root)
        .into_iter()
        .find(|l| l.provider == provider && l.reference.eq_ignore_ascii_case(reference))
        .map(|l| l.id)
}

/// A run of task `id` is going now.
fn run_live(app: &AppHandle, root: &Path, id: &str) -> bool {
    let state = app.state::<TaskState>();
    runs_of(root, id).iter().any(|r| state.session_live(&r.session))
}

pub(crate) fn provider_name(provider: &str) -> &str {
    match provider {
        "github" => "GitHub",
        "linear" => "Linear",
        "jira" => "Jira",
        "plane" => "Plane",
        other => other,
    }
}

/// A ticket's file name: deterministic, so two teammates importing the same
/// ticket write the same file instead of two.
fn linked_stem(provider: &str, reference: &str) -> String {
    let prefix = if provider == "github" { "gh" } else { provider };
    let r: String = reference
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    format!("{prefix}-{}", r.trim_matches('-'))
}

/// The ticket's description as the `## Upstream` section. Its own headings go
/// below level 2, so none of them ends the section early.
fn upstream_section(provider: &str, description: &str) -> String {
    let mut out = format!(
        "## Upstream\n<!-- Replaced on every refresh from {}. Edit the ticket, not this section. -->\n",
        provider_name(provider)
    );
    let mut fence = false;
    for line in description.replace("\r\n", "\n").trim().lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = !fence;
        }
        match heading(line).filter(|_| !fence) {
            Some((level, text)) => {
                out.push_str(&"#".repeat((level + 2).min(6)));
                out.push(' ');
                out.push_str(text);
            }
            None => out.push_str(line.trim_end()),
        }
        out.push('\n');
    }
    out
}

/// `body` with its `## Upstream` section replaced by `section` as a whole, or
/// with `section` added at the top when the user deleted it.
fn replace_upstream(body: &str, section: &str) -> String {
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let mut fence = false;
    let (mut start, mut end) = (None, None);
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if fence {
            continue;
        }
        if let Some((level, text)) = heading(line.trim_end()) {
            match start {
                None if level == 2 && text.eq_ignore_ascii_case("upstream") => start = Some(i),
                Some(_) if level <= 2 => {
                    end = Some(i);
                    break;
                }
                _ => {}
            }
        }
    }
    let (before, after) = match start {
        Some(s) => (lines[..s].concat(), lines[end.unwrap_or(lines.len())..].concat()),
        None => {
            let lead = lines.iter().take_while(|l| l.trim().is_empty()).count();
            (lines[..lead].concat(), lines[lead..].concat())
        }
    };
    let mut out = before;
    out.push_str(section);
    if !after.is_empty() {
        out.push('\n');
        out.push_str(&after);
    }
    out
}

fn external_block(doc: &mut Doc, issue: &crate::trackers::Issue, synced: Option<String>) {
    let mut entries = vec![
        ("provider", yaml_str(&issue.provider)),
        ("ref", yaml_str(&issue.reference)),
        ("url", yaml_str(&issue.url)),
        ("state", yaml_str(&issue.state)),
    ];
    if let Some(s) = synced {
        entries.push(("synced", s));
    }
    doc.set_block("external", &entries);
}

/// A task file for a ticket. One that is there already -- a teammate imported
/// it, and it came with a pull -- is the task, as it stands.
pub(crate) fn create_linked(root: &Path, issue: &crate::trackers::Issue) -> Result<Task, String> {
    let dir = tasks_dir(root);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let file = dir.join(format!("{}.md", linked_stem(&issue.provider, &issue.reference)));
    if file.exists() {
        let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
        return Ok(Task::from_doc(&Doc::parse(&text), &file));
    }
    let now = now_iso();
    let mut doc = Doc { front: Vec::new(), body: String::new() };
    doc.set("id", &format!("t_{}", random_base36(6)));
    let title = issue.title.trim();
    doc.set("title", &yaml_str(if title.is_empty() { &issue.reference } else { title }));
    doc.set("status", if issue.closed { "done" } else { "todo" });
    doc.set("priority", "normal");
    doc.set("labels", "[]");
    doc.set("created", &now);
    doc.set("updated", &now);
    doc.set("source", &yaml_str(&issue.provider));
    external_block(&mut doc, issue, Some(now));
    doc.body = format!(
        "{}\n## Acceptance criteria\n- [ ] \n\n## Relevant files\n\n## Notes\n",
        upstream_section(&issue.provider, &issue.body)
    );
    let text = doc.render();
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Task::from_doc(&doc, &file))
}

/// What a pull did to a linked task.
pub(crate) struct Pulled {
    /// The file changed: a new title, state or description.
    pub changed: bool,
    /// The ticket is closed, and the task was not done: now it is...
    pub marked_done: bool,
    /// ...unless a run of it is going: then this is set and the status stays.
    pub closed_while_live: bool,
}

/// Bring task `id` up to date with its ticket: the title, the tracker's
/// state, and `## Upstream` as a whole. The stamp moves only with a change,
/// so a refresh that found nothing new leaves the file -- and git -- alone.
pub(crate) fn pull(app: &AppHandle, root: &Path, id: &str, issue: &crate::trackers::Issue) -> Result<Pulled, String> {
    let file = find(root, id)?;
    let section = upstream_section(&issue.provider, &issue.body);
    let changed = std::cell::Cell::new(false);
    modify(&file, |doc| {
        let before = doc.render();
        let title = issue.title.trim();
        if !title.is_empty() && doc.get("title").as_deref() != Some(title) {
            doc.set("title", &yaml_str(title));
        }
        doc.body = replace_upstream(&doc.body, &section);
        let synced = doc.nested("external", "synced").map(|s| yaml_str(&s));
        external_block(doc, issue, synced);
        let moved = doc.render() != before;
        if moved {
            let now = now_iso();
            external_block(doc, issue, Some(now.clone()));
            doc.set("updated", &now);
        }
        changed.set(moved);
        Ok(())
    })?;
    let (mut marked_done, mut closed_while_live) = (false, false);
    if issue.closed {
        let status = load(root, id)?.status;
        if status != "done" && status != "abandoned" {
            if run_live(app, root, id) {
                closed_while_live = true;
            } else {
                write_status(root, id, "done")?;
                marked_done = true;
            }
        }
    }
    Ok(Pulled { changed: changed.get(), marked_done, closed_while_live })
}

/// A task's id and title, for those outside this module.
pub(crate) fn id_and_title(t: &Task) -> (String, String) {
    (t.id.clone(), t.title.clone())
}

/// Queue the transition `event` for the task's ticket, when it has one; the
/// tracker hears of it on the next flush, if the user turned pushing on.
fn queue_push(root: &Path, task: &Task, event: &str, comment: Option<String>) {
    if task.provider.is_some() && task.external_ref.is_some() {
        crate::trackers::enqueue(root, &task.id, event, comment);
    }
}

/// What a ticket is told when its task's work is merged: what was done, in
/// the words of the task's criteria and the agent's notes.
fn done_comment(root: &Path, task: &Task, run: &Run) -> String {
    let commit = run_git(root, &["rev-parse", "--short", &run.base], None)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let mut out = format!("Done in Aditor: merged `{}` into `{}`", run.branch, run.base);
    if !commit.is_empty() {
        out.push_str(&format!(" ({commit})"));
    }
    out.push_str(".\n");
    if let Some(pr) = &run.pr_url {
        out.push_str(&format!("Pull request: {pr}\n"));
    }
    // The ticket is where this goes: its own link would be noise.
    let body = pr_body(task);
    let summary = body.lines().filter(|l| !l.starts_with("Ticket: ")).collect::<Vec<_>>().join("\n");
    if !summary.trim().is_empty() && summary.trim() != task.title {
        out.push('\n');
        out.push_str(summary.trim_end());
        out.push('\n');
    }
    out
}

// -------------------------------------------------------------- commands ---

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    tasks: Vec<Task>,
    /// Sessions of this project's tasks running now, by task id.
    live: HashMap<String, String>,
    /// Starts waiting for a slot, oldest first.
    queued: Vec<Queued>,
    /// Tasks a planning session is open on.
    planning: Vec<String>,
    /// Linked tasks' sync with their tickets: pushes waiting, failures,
    /// warnings, a pull going now. Only tasks with something to say.
    sync: HashMap<String, crate::trackers::SyncView>,
    /// A refresh from the trackers is going for the project.
    refreshing: bool,
}

fn list(app: &AppHandle, root: &Path) -> Listing {
    reconcile(app, root);
    let store = store_path(root).map(|p| read_store(&p)).unwrap_or_default();
    let tasks = read_all(root)
        .iter()
        .map(|(p, d)| {
            let mut t = Task::from_doc(d, p);
            t.runs = view_runs(Some(app), store.get(&t.id).cloned().unwrap_or_default());
            t
        })
        .collect();
    let state = app.state::<TaskState>();
    let live = state
        .links
        .lock()
        .unwrap()
        .values()
        .filter(|l| l.root == root)
        .map(|l| (l.task.clone(), l.session.clone()))
        .collect();
    let planning = state
        .plans
        .lock()
        .unwrap()
        .values()
        .filter(|(r, _)| r == root)
        .map(|(_, id)| id.clone())
        .collect();
    let (sync, refreshing) = crate::trackers::sync_view(app, root);
    Listing { tasks, live, queued: state.queued(root), planning, sync, refreshing }
}

#[tauri::command]
pub async fn tasks_list(app: AppHandle, ws: State<'_, Workspace>, root: String) -> Result<Listing, String> {
    let root = task_root(&ws, &root)?;
    crate::fs::off_thread(move || Ok(list(&app, &root))).await
}

#[tauri::command]
pub async fn task_create(app: AppHandle, ws: State<'_, Workspace>, root: String, draft: Draft) -> Result<Task, String> {
    let root = task_root(&ws, &root)?;
    crate::fs::off_thread(move || {
        let task = create_in(&root, draft)?;
        emit_changed(&app, &root);
        Ok(task)
    })
    .await
}

#[tauri::command]
pub async fn task_update(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    id: String,
    patch: Patch,
) -> Result<Task, String> {
    let root = task_root(&ws, &root)?;
    crate::fs::off_thread(move || {
        let task = update_in(&root, &id, &patch)?;
        emit_changed(&app, &root);
        Ok(task)
    })
    .await
}

/// To the Trash, as the file tree deletes. Its runs stay in the store, so a
/// file restored from git or the Trash has them back.
#[tauri::command]
pub async fn task_delete(app: AppHandle, ws: State<'_, Workspace>, root: String, id: String) -> Result<(), String> {
    let root = task_root(&ws, &root)?;
    crate::fs::off_thread(move || {
        let file = find(&root, &id)?;
        crate::fs::trash_context()
            .delete(&file)
            .map_err(|e| format!("The task could not be moved to the Trash: {e}"))?;
        emit_changed(&app, &root);
        Ok(())
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Started {
    worktree: WorktreeInfo,
    session_id: String,
    task: Task,
}

/// What `task_start` answers when the task's branch is left from an earlier
/// run; the frontend asks whether to reuse it or start fresh.
const BRANCH_EXISTS: &str = "BRANCH_EXISTS:";

fn branch_exists(repo: &Repository, name: &str) -> bool {
    repo.find_branch(name, BranchType::Local).is_ok()
}

/// `task/<name>`: the branch a task's first run works on.
fn branch_of(task: &Task) -> String {
    let stem = Path::new(&task.file)
        .file_stem()
        .map(|s| slug(&s.to_string_lossy()))
        .unwrap_or_else(|| slug(&task.title));
    format!("task/{stem}")
}

/// The project's checkout, as a task's run starts from it.
fn start_head(root: &Path) -> Result<Repository, String> {
    let repo = Repository::open(root).map_err(|_| "This project is not a git repository.".to_string())?;
    let ok = {
        let head = repo.head().map_err(|_| "The repository needs a commit before a task can start.".to_string())?;
        head.is_branch()
    };
    if !ok {
        return Err("Check out a branch first: a task's work is merged back into it.".into());
    }
    Ok(repo)
}

/// What would stop task `id` starting, checked before it is queued: a start
/// that waits for a slot must not come back with a question later.
fn preflight(root: &Path, id: &str, mode: &str) -> Result<(), String> {
    let task = load(root, id)?;
    let repo = start_head(root)?;
    let name = branch_of(&task);
    if branch_exists(&repo, &name) && mode != "reuse" && mode != "fresh" {
        return Err(format!("{BRANCH_EXISTS}{name}"));
    }
    Ok(())
}

/// Task runs of `root` going now: an agent at work or waiting on the user.
/// One gone to review has finished its turn and frees its slot.
fn live_runs(app: &AppHandle, root: &Path) -> usize {
    let state = app.state::<TaskState>();
    let store = store_path(root).map(|p| read_store(&p)).unwrap_or_default();
    store
        .values()
        .flatten()
        .filter(|r| (r.outcome == "running" || r.outcome == "needs_you") && state.session_live(&r.session))
        .count()
}

fn start(app: &AppHandle, root: &Path, id: &str, mode: &str) -> Result<Started, String> {
    let task = load(root, id)?;
    let repo = start_head(root)?;
    let head = repo.head().map_err(|e| e.to_string())?;
    let base = head.shorthand().map_err(|e| e.to_string())?.to_string();
    let base_commit = head.target().map(|o| o.to_string());
    drop(head);
    let name = branch_of(&task);
    let dir = worktree::worktrees_dir()?;

    let (info, base_commit) = if branch_exists(&repo, &name) {
        match mode {
            "reuse" => {
                // The worktree an earlier run left, if it is still there.
                let earlier = task.runs.iter().rev().map(|v| &v.run).find(|r| r.branch == name);
                let open = earlier
                    .and_then(|r| worktree::info(Path::new(&r.worktree), &dir))
                    .filter(|w| w.branch.as_deref() == Some(name.as_str()));
                let info = match open {
                    Some(w) => w,
                    None => worktree::create_at(root, &name, &dir, false)?,
                };
                let start = earlier.and_then(|r| r.base_commit.clone()).or(base_commit);
                (info, start)
            }
            "fresh" => {
                let fresh = (2..100)
                    .map(|n| format!("{name}-{n}"))
                    .find(|b| !branch_exists(&repo, b) && worktree::info(&dir.join(b.replace('/', "-")), &dir).is_none())
                    .ok_or("Too many runs of this task are left; discard some first.")?;
                (worktree::create_at(root, &fresh, &dir, true)?, base_commit)
            }
            _ => return Err(format!("{BRANCH_EXISTS}{name}")),
        }
    } else {
        (worktree::create_at(root, &name, &dir, true)?, base_commit)
    };

    let session = new_session_id();
    app.state::<TaskState>().starting.lock().unwrap().insert(session.clone(), Instant::now());
    let run = Run {
        session: session.clone(),
        agent: "claude".into(),
        branch: info.branch.clone().unwrap_or(name),
        base,
        base_commit,
        worktree: info.path.clone(),
        started: now_iso(),
        ended: None,
        outcome: "running".into(),
        cost_usd: None,
        verify: None,
        pushed: None,
        pr_url: None,
    };
    with_runs(root, |store| store.entry(id.to_string()).or_default().push(run))?;
    write_status(root, id, "in_progress")?;
    queue_push(root, &task, "in_progress", None);
    emit_changed(app, root);
    Ok(Started { worktree: info, session_id: session, task: load(root, id)? })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartOutcome {
    started: Option<Started>,
    /// Its place in the queue, from 1, when it waits for a slot instead.
    queued: Option<usize>,
}

/// Start task `id` now, or queue it when `limit` runs are going already
/// (0 is no limit).
fn admit(app: &AppHandle, root: &Path, id: &str, mode: &str, limit: usize) -> Result<StartOutcome, String> {
    preflight(root, id, mode)?;
    let state = app.state::<TaskState>();
    if limit > 0 && live_runs(app, root) >= limit {
        let at = {
            let mut queue = state.queue.lock().unwrap();
            let list = queue.entry(root.to_path_buf()).or_default();
            match list.iter().position(|q| q.id == id) {
                Some(at) => at + 1,
                None => {
                    list.push(Queued { id: id.to_string(), mode: mode.to_string(), queued: now_iso() });
                    list.len()
                }
            }
        };
        emit_changed(app, root);
        return Ok(StartOutcome { started: None, queued: Some(at) });
    }
    state.unqueue(root, id);
    Ok(StartOutcome { started: Some(start(app, root, id, mode)?), queued: None })
}

/// Make a worktree and branch for task `id` and record a run with a fresh
/// session id; the frontend spawns the session in it. `mode` is "auto", or
/// "reuse" / "fresh" once the user has said what to do with a branch left from
/// an earlier run. With `limit` runs going already, it is queued instead.
#[tauri::command]
pub async fn task_start(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    id: String,
    mode: String,
    limit: usize,
) -> Result<StartOutcome, String> {
    let root = task_root(&ws, &root)?;
    crate::git::off_thread(move || admit(&app, &root, &id, &mode, limit)).await
}

/// The queue's next start, if a slot is free: what the frontend spawns.
/// Every window showing the project may ask; git's gate lets one through per
/// slot.
fn start_next(app: &AppHandle, root: &Path, limit: usize) -> Result<Option<Started>, String> {
    if limit > 0 && live_runs(app, root) >= limit {
        return Ok(None);
    }
    let state = app.state::<TaskState>();
    let next = {
        let mut queue = state.queue.lock().unwrap();
        match queue.get_mut(root) {
            Some(list) if !list.is_empty() => Some(list.remove(0)),
            _ => None,
        }
    };
    let Some(q) = next else { return Ok(None) };
    let started = match start(app, root, &q.id, &q.mode) {
        // A branch made since it was queued: never take over its work.
        Err(e) if e.starts_with(BRANCH_EXISTS) => start(app, root, &q.id, "fresh"),
        other => other,
    };
    if started.is_err() {
        emit_changed(app, root);
    }
    started.map(Some).map_err(|e| format!("A queued task could not start: {e}"))
}

#[tauri::command]
pub async fn task_start_next(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    limit: usize,
) -> Result<Option<Started>, String> {
    let root = task_root(&ws, &root)?;
    crate::git::off_thread(move || start_next(&app, &root, limit)).await
}

/// Take task `id` out of the queue without starting it.
#[tauri::command]
pub async fn task_unqueue(app: AppHandle, ws: State<'_, Workspace>, root: String, id: String) -> Result<(), String> {
    let root = task_root(&ws, &root)?;
    if app.state::<TaskState>().unqueue(&root, &id) {
        emit_changed(&app, &root);
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFile {
    path: String,
    status: &'static str,
    added: usize,
    removed: usize,
    diff: FileDiff,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    run: Run,
    files: Vec<ReviewFile>,
    /// Commits on the branch since it left its base.
    commits: usize,
    /// Files changed but not committed yet; merging commits them first.
    uncommitted: bool,
    /// More files changed than are listed.
    truncated: bool,
    /// The run's session is open in Aditor now.
    live: bool,
    /// The worktree's HEAD now, to tell a verify result from an older state.
    head: Option<String>,
}

fn review(app: &AppHandle, root: &Path, id: &str, session: Option<&str>) -> Result<Review, String> {
    let run = run_for(root, id, session)?;
    let wt = Path::new(&run.worktree);
    if !wt.is_dir() {
        return Err(format!("The run's worktree is gone: {}", run.worktree));
    }
    let repo = Repository::open(wt).map_err(|e| e.to_string())?;
    let head = repo.head().ok().and_then(|h| h.target());
    let base_tip = repo
        .find_branch(&run.base, BranchType::Local)
        .ok()
        .and_then(|b| b.get().target())
        .or_else(|| run.base_commit.as_deref().and_then(|b| Oid::from_str(b).ok()));
    let fork = match (head, base_tip) {
        (Some(h), Some(b)) => repo.merge_base(h, b).ok(),
        _ => None,
    }
    .or_else(|| run.base_commit.as_deref().and_then(|b| Oid::from_str(b).ok()));
    let base_tree = fork
        .and_then(|o| repo.find_commit(o).ok())
        .and_then(|c| c.tree().ok());
    let commits = match (head, fork) {
        (Some(h), Some(f)) => repo.graph_ahead_behind(h, f).map(|(a, _)| a).unwrap_or(0),
        _ => 0,
    };

    let mut opts = git2::DiffOptions::new();
    opts.include_untracked(true).recurse_untracked_dirs(true).show_untracked_content(true);
    let diff = repo
        .diff_tree_to_workdir_with_index(base_tree.as_ref(), Some(&mut opts))
        .map_err(|e| e.to_string())?;
    let mut sopts = StatusOptions::new();
    sopts.include_untracked(true).include_ignored(false);
    let uncommitted = repo.statuses(Some(&mut sopts)).is_ok_and(|s| !s.is_empty());

    let mut files = Vec::new();
    let total = diff.deltas().len();
    for (i, delta) in diff.deltas().enumerate().take(MAX_REVIEW_FILES) {
        let status = match delta.status() {
            git2::Delta::Added | git2::Delta::Untracked => "added",
            git2::Delta::Deleted => "deleted",
            git2::Delta::Renamed => "renamed",
            _ => "modified",
        };
        let Some(rel) = delta.new_file().path().or_else(|| delta.old_file().path()) else { continue };
        let old_rel = delta.old_file().path().unwrap_or(rel);
        let old = match &base_tree {
            Some(t) => crate::git::blob_at(&repo, t, old_rel)?.unwrap_or_default(),
            None => Vec::new(),
        };
        let new = std::fs::read(wt.join(rel)).unwrap_or_default();
        let (added, removed) = git2::Patch::from_diff(&diff, i)
            .ok()
            .flatten()
            .and_then(|p| p.line_stats().ok())
            .map(|(_, a, r)| (a, r))
            .unwrap_or((0, 0));
        files.push(ReviewFile {
            path: rel.to_string_lossy().replace('\\', "/"),
            status,
            added,
            removed,
            diff: text_diff(old, new),
        });
    }
    let live = app.state::<TaskState>().session_live(&run.session);
    let head = head.map(|h| h.to_string());
    Ok(Review { run, files, commits, uncommitted, truncated: total > MAX_REVIEW_FILES, live, head })
}

/// A run's work against the branch it started from, for the review tab:
/// `session`'s run, else the latest.
#[tauri::command]
pub async fn task_review(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    id: String,
    session: Option<String>,
) -> Result<Review, String> {
    let root = task_root(&ws, &root)?;
    crate::fs::off_thread(move || review(&app, &root, &id, session.as_deref())).await
}

/// Commit whatever the agent left uncommitted in `wt`: it is part of the work.
fn commit_leftovers(wt: &Path, title: &str) -> Result<(), String> {
    if !wt.is_dir() {
        return Ok(());
    }
    let dirty = !run_git(wt, &["status", "--porcelain"], None)?.trim().is_empty();
    if dirty {
        run_git(wt, &["add", "-A"], None)?;
        run_git(wt, &["commit", "-q", "-m", title], None)?;
    }
    Ok(())
}

/// Commits `run`'s branch has that its base does not.
fn ahead_of_base(root: &Path, run: &Run) -> Result<usize, String> {
    let n = run_git(root, &["rev-list", "--count", &format!("{}..{}", run.base, run.branch)], None)?;
    Ok(n.trim().parse().unwrap_or(0))
}

fn merge(app: &AppHandle, root: &Path, id: &str, session: Option<&str>) -> Result<String, String> {
    let task = load(root, id)?;
    let run = run_for(root, id, session)?;
    let repo = Repository::open(root).map_err(|e| e.to_string())?;
    let current = repo
        .head()
        .ok()
        .filter(|h| h.is_branch())
        .and_then(|h| h.shorthand().ok().map(str::to_string));
    if current.as_deref() != Some(run.base.as_str()) {
        return Err(format!(
            "The project is on {}, not {}: check out {} to merge the task into it.",
            current.as_deref().unwrap_or("a detached HEAD"),
            run.base,
            run.base
        ));
    }
    commit_leftovers(Path::new(&run.worktree), &task.title)?;
    if ahead_of_base(root, &run)? == 0 {
        return Err("The branch has nothing to merge. Discard the run instead.".into());
    }
    run_git(root, &["merge", "--no-edit", &run.branch], None)?;
    update_run(root, id, &run.session, |r| {
        r.outcome = "merged".into();
        r.ended.get_or_insert_with(now_iso);
    })?;
    write_status(root, id, "done")?;
    let task = load(root, id).unwrap_or(task);
    queue_push(root, &task, "done", Some(done_comment(root, &task, &run)));
    emit_changed(app, root);
    Ok(format!("Merged {} into {}.", run.branch, run.base))
}

/// Approve & merge: commit what the run left uncommitted, merge its branch
/// into the base, and mark the task done. The worktree goes afterwards, with
/// `task_cleanup`, once the frontend has closed the tab on it.
#[tauri::command]
pub async fn task_merge(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    id: String,
    session: Option<String>,
) -> Result<String, String> {
    let root = task_root(&ws, &root)?;
    crate::git::off_thread(move || merge(&app, &root, &id, session.as_deref())).await
}

/// Remove a run's worktree and branch. `force` is Discard: the work goes with
/// them, which the user confirmed. Without it, git's refusals stand.
fn cleanup(app: &AppHandle, root: &Path, id: &str, session: Option<&str>, force: bool) -> Result<String, String> {
    let run = run_for(root, id, session)?;
    let dir = worktree::worktrees_dir()?;
    let wt = Path::new(&run.worktree);
    let mut said = Vec::new();
    // Only a worktree Aditor made, under its own folder.
    if worktree::info(wt, &dir).is_some() {
        let path = path_string(&canonicalize(wt).map_err(|e| e.to_string())?);
        let args: Vec<&str> = if force {
            vec!["worktree", "remove", "--force", &path]
        } else {
            vec!["worktree", "remove", &path]
        };
        match run_git(root, &args, None) {
            Ok(_) => {
                if let Some(parent) = wt.parent() {
                    let _ = std::fs::remove_dir(parent);
                }
            }
            Err(e) => said.push(format!("The worktree was kept: {e}")),
        }
    }
    if branch_exists(&Repository::open(root).map_err(|e| e.to_string())?, &run.branch) {
        let flag = if force { "-D" } else { "-d" };
        if let Err(e) = run_git(root, &["branch", flag, &run.branch], None) {
            said.push(format!("Kept branch {}: {e}", run.branch));
        }
    }
    if force {
        update_run(root, id, &run.session, |r| {
            r.outcome = "abandoned".into();
            r.ended.get_or_insert_with(now_iso);
        })?;
        // Another run of the task may still be going, or waiting for review.
        let others = runs_of(root, id)
            .into_iter()
            .filter(|r| r.session != run.session)
            .map(|r| r.outcome)
            .collect::<Vec<_>>();
        let status = if others.iter().any(|o| o == "running") {
            "in_progress"
        } else if others.iter().any(|o| o == "needs_you") {
            "needs_you"
        } else if others.iter().any(|o| o == "review") {
            "review"
        } else {
            "todo"
        };
        write_status(root, id, status)?;
    }
    emit_changed(app, root);
    Ok(said.join(" "))
}

#[tauri::command]
pub async fn task_cleanup(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    id: String,
    session: Option<String>,
    discard: bool,
) -> Result<String, String> {
    let root = task_root(&ws, &root)?;
    crate::git::off_thread(move || cleanup(&app, &root, &id, session.as_deref(), discard)).await
}

/// Send back: the feedback goes to the run's session. A review it is waiting
/// on is answered with it; a session at its prompt has it typed in; one that
/// has exited is the frontend's to resume, with the feedback as its prompt.
/// Answers "answered", "typed" or "exited".
#[tauri::command]
pub async fn task_send_back(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    id: String,
    session: Option<String>,
    feedback: String,
) -> Result<String, String> {
    let root = task_root(&ws, &root)?;
    crate::fs::off_thread(move || {
        let state = app.state::<TaskState>();
        let run = run_for(&root, &id, session.as_deref())?;
        let Some((pty, link)) = state.pty_of(&run.session) else {
            return Ok("exited".to_string());
        };
        let mcp = app.state::<crate::mcp::McpServer>();
        let how = if mcp.answer_review(&pty, json!({ "decision": "changes_requested", "comment": feedback })) {
            "answered"
        } else {
            let registry = app.state::<std::sync::Arc<crate::pty::PtyRegistry>>();
            let body = feedback.replace("\r\n", "\n");
            registry.write(&pty, format!("\x1b[200~{}\x1b[201~", body.trim_end()).into_bytes())?;
            // The TUI takes the paste first; Enter on its heels can beat it.
            std::thread::sleep(Duration::from_millis(80));
            registry.write(&pty, b"\r".to_vec())?;
            "typed"
        };
        transition(&app, &link, &[], "running", "in_progress");
        Ok(how.to_string())
    })
    .await
}

// ------------------------------------------------------- push and PR ---

/// A markdown section's text without its heading -- `## Notes` for "notes" --
/// with the template's HTML comments left out.
fn section_text(body: &str, title: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut level = None;
    let mut fence = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            fence = !fence;
        }
        if !fence {
            if let Some((n, text)) = heading(line) {
                match level {
                    Some(l) if n <= l => break,
                    None if text.trim().to_lowercase().starts_with(title) => {
                        level = Some(n);
                        continue;
                    }
                    _ => {}
                }
            }
        }
        if level.is_some() && !(line.trim_start().starts_with("<!--") && line.trim_end().ends_with("-->")) {
            out.push(line);
        }
    }
    out.join("\n").trim().to_string()
}

/// A pull request's description: the task's goal, its criteria as they stand,
/// the agent's notes, and the ticket it came from.
fn pr_body(task: &Task) -> String {
    let mut out = String::new();
    let goal = section_text(&task.body, "goal");
    if !goal.is_empty() {
        out.push_str(&goal);
        out.push_str("\n\n");
    }
    if !task.criteria.is_empty() {
        out.push_str("## Acceptance criteria\n\n");
        for c in &task.criteria {
            out.push_str(&format!("- [{}] {}\n", if c.done { "x" } else { " " }, c.text));
        }
        out.push('\n');
    }
    let notes = section_text(&task.body, "notes");
    if !notes.is_empty() {
        out.push_str("## Notes\n\n");
        out.push_str(&notes);
        out.push_str("\n\n");
    }
    if let Some(url) = &task.url {
        out.push_str(&format!("Ticket: {url}\n"));
    }
    let out = out.trim_end().to_string();
    if out.is_empty() {
        task.title.clone()
    } else {
        out + "\n"
    }
}

/// `https://github.com/owner/repo` for a GitHub remote's URL, in any of the
/// forms git takes it.
pub(crate) fn github_repo(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let path = url
        .strip_prefix("git@github.com:")
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))
        .or_else(|| url.strip_prefix("https://github.com/"))
        .or_else(|| url.strip_prefix("http://github.com/"))
        .or_else(|| url.split_once("@github.com/").map(|(_, p)| p))?;
    let mut parts = path.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    (!owner.is_empty() && !repo.is_empty() && parts.next().is_none()).then(|| format!("https://github.com/{owner}/{repo}"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pushed {
    message: String,
    pr_url: Option<String>,
    /// Where to open a pull request by hand, when Aditor could not.
    compare_url: Option<String>,
}

/// Approve & push: commit what the run left, push its branch, and open a pull
/// request for it when `pr` -- or say why not, the push standing either way.
fn push(app: &AppHandle, root: &Path, id: &str, session: Option<&str>, pr: bool) -> Result<Pushed, String> {
    let task = load(root, id)?;
    let run = run_for(root, id, session)?;
    commit_leftovers(Path::new(&run.worktree), &task.title)?;
    if ahead_of_base(root, &run)? == 0 {
        return Err("The branch has no commits to push yet.".into());
    }
    let (remote, remote_url) = {
        let repo = Repository::open(root).map_err(|e| e.to_string())?;
        let configured = repo
            .config()
            .ok()
            .and_then(|c| c.get_string(&format!("branch.{}.remote", run.branch)).ok())
            .filter(|r| r != ".");
        let remote = match configured {
            Some(r) => r,
            None => crate::git::default_remote(&repo)?,
        };
        let url = repo.find_remote(&remote).ok().and_then(|r| r.url().ok().map(str::to_string));
        (remote, url)
    };
    let spec = format!("{0}:{0}", run.branch);
    run_git(root, &["push", "-u", &remote, &spec], None)?;
    let _ = update_run(root, id, &run.session, |r| r.pushed = Some(format!("{remote}/{}", r.branch)));
    emit_changed(app, root);

    let out = push_pr(app, root, id, &task, &run, &remote, remote_url.as_deref(), pr)?;
    // The ticket hears of the first push, and of the pull request once there is one.
    let new_pr = out.pr_url.is_some() && run.pr_url.is_none();
    if run.pushed.is_none() || new_pr {
        let mut comment = format!("Aditor pushed `{}` for review.", run.branch);
        if let Some(url) = &out.pr_url {
            comment.push_str(&format!(" Pull request: {url}"));
        }
        queue_push(root, &task, "review", Some(comment));
        emit_changed(app, root);
    }
    Ok(out)
}

/// The pull request half of Approve & push, once the branch is pushed.
#[allow(clippy::too_many_arguments)]
fn push_pr(
    app: &AppHandle,
    root: &Path,
    id: &str,
    task: &Task,
    run: &Run,
    remote: &str,
    remote_url: Option<&str>,
    pr: bool,
) -> Result<Pushed, String> {
    let pushed = format!("Pushed {} to {remote}.", run.branch);
    let compare = remote_url
        .and_then(github_repo)
        .map(|repo| format!("{repo}/compare/{}...{}?expand=1", run.base, run.branch));
    if !pr {
        return Ok(Pushed { message: pushed, pr_url: run.pr_url.clone(), compare_url: None });
    }
    if let Some(url) = run.pr_url.clone() {
        return Ok(Pushed { message: format!("{pushed} The pull request has the new commits."), pr_url: Some(url), compare_url: None });
    }
    if crate::pty::find_program("gh").is_none() {
        return Ok(Pushed {
            message: format!("{pushed} Install the GitHub CLI (gh) to open pull requests from Aditor."),
            pr_url: None,
            compare_url: compare,
        });
    }
    let title = task.title.clone();
    let args = ["pr", "create", "--head", &run.branch, "--base", &run.base, "--title", &title, "--body-file", "-"];
    match crate::git::run_gh(root, &args, Some(&pr_body(task))) {
        Ok(out) => {
            let url = out.lines().rev().map(str::trim).find(|l| l.starts_with("http")).map(str::to_string);
            if let Some(u) = &url {
                let _ = update_run(root, id, &run.session, |r| r.pr_url = Some(u.clone()));
                emit_changed(app, root);
            }
            Ok(Pushed { message: format!("{pushed} Opened a pull request."), pr_url: url, compare_url: None })
        }
        Err(e) => Ok(Pushed {
            message: format!("{pushed} No pull request was opened: {e}"),
            pr_url: None,
            compare_url: compare,
        }),
    }
}

#[tauri::command]
pub async fn task_push(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    id: String,
    session: Option<String>,
    pr: bool,
) -> Result<Pushed, String> {
    let root = task_root(&ws, &root)?;
    crate::git::off_thread(move || push(&app, &root, &id, session.as_deref(), pr)).await
}

// ---------------------------------------------------------------- verify ---

/// One configuration of a verify chain -- its before-launch steps, then
/// itself -- as the frontend has turned it into a shell line.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyStep {
    name: String,
    script: String,
    /// Relative to the worktree.
    cwd: String,
    #[serde(default)]
    env: HashMap<String, String>,
}

/// A test suite may be slow; one that hangs is stopped.
const VERIFY_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// What a verify keeps of its output: enough to see why it failed.
const VERIFY_LINES: usize = 150;
/// What is read of it at most, the newest kept.
const VERIFY_BYTES: usize = 512 * 1024;

/// `cwd` from a configuration, inside `wt` and nowhere else.
fn inside(wt: &Path, cwd: &str) -> Result<PathBuf, String> {
    let rel = Path::new(cwd);
    if rel.components().any(|c| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
        return Err(format!("{cwd} is not a folder inside the project."));
    }
    Ok(wt.join(rel))
}

/// Run `script` in the user's shell in `cwd`, stdout and stderr together.
/// Answers its exit code (None when killed) and what it printed.
fn run_script(app: &AppHandle, session: &str, cwd: &Path, step: &VerifyStep) -> Result<(Option<i32>, String), String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut batch = None;
    let mut cmd = if cfg!(windows) {
        let file = std::env::temp_dir().join(format!("aditor-verify-{}-{}.cmd", std::process::id(), random_base36(8)));
        std::fs::write(&file, format!("@echo off\r\n{}\r\n", step.script))
            .map_err(|e| format!("could not write {}: {e}", file.display()))?;
        let mut cmd = Command::new(crate::platform::user_shell());
        cmd.arg("/d").arg("/c").arg(&file);
        batch = Some(file);
        cmd
    } else {
        let mut cmd = Command::new(crate::platform::user_shell());
        cmd.args(["-l", "-c", &step.script]);
        cmd
    };
    #[cfg(unix)]
    {
        // Its own group, so stopping it stops what it started too.
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    if let Some(path) = crate::pty::tool_path() {
        cmd.env("PATH", path);
    }
    let (mut reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
    crate::platform::hide_console(&mut cmd)
        .current_dir(cwd)
        .envs(&step.env)
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .stdin(Stdio::null())
        .stdout(writer.try_clone().map_err(|e| e.to_string())?)
        .stderr(writer);
    let spawned = cmd.spawn();
    // The pipe's write ends live in `cmd` too: dropped, so the read ends with
    // the process.
    drop(cmd);
    let mut child = spawned.map_err(|e| format!("{} could not start: {e}", step.name))?;
    let pid = child.id();
    if let Some(slot) = app.state::<TaskState>().verifying.lock().unwrap().get_mut(session) {
        *slot = Some(pid);
    }
    let read = std::thread::spawn(move || {
        let mut kept: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            kept.extend_from_slice(&buf[..n]);
            if kept.len() > VERIFY_BYTES * 2 {
                kept.drain(..kept.len() - VERIFY_BYTES);
            }
        }
        kept
    });
    let deadline = Instant::now() + VERIFY_TIMEOUT;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                timed_out = true;
                crate::platform::kill_tree(pid, Duration::from_secs(3));
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    };
    // What it left running in its group would keep the pipe open.
    #[cfg(unix)]
    crate::platform::kill_tree(pid, Duration::from_millis(500));
    let bytes = read.join().unwrap_or_default();
    if let Some(file) = batch {
        let _ = std::fs::remove_file(file);
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if timed_out {
        text.push_str(&format!("\n[Stopped after {} minutes.]\n", VERIFY_TIMEOUT.as_secs() / 60));
    }
    Ok((status.and_then(|s| s.code()), text))
}

/// Run the task's verify configuration against a run's worktree, on a thread
/// of its own; its result lands in the run store, and the review tab shows it.
fn verify(app: &AppHandle, root: &Path, id: &str, session: Option<&str>, name: String, steps: Vec<VerifyStep>) -> Result<(), String> {
    let run = run_for(root, id, session)?;
    let wt = PathBuf::from(&run.worktree);
    if !wt.is_dir() {
        return Err(format!("The run's worktree is gone: {}", run.worktree));
    }
    if steps.is_empty() {
        return Err("Nothing to run.".into());
    }
    let dirs = steps.iter().map(|s| inside(&wt, &s.cwd)).collect::<Result<Vec<_>, _>>()?;
    let state = app.state::<TaskState>();
    {
        let mut going = state.verifying.lock().unwrap();
        if going.contains_key(&run.session) {
            return Err("Verify is running already.".into());
        }
        going.insert(run.session.clone(), None);
    }
    let head = Repository::open(&wt)
        .ok()
        .and_then(|r| r.head().ok().and_then(|h| h.target()))
        .map(|o| o.to_string());
    let _ = update_run(root, id, &run.session, |r| {
        r.verify = Some(Verify {
            name: name.clone(),
            state: "running".into(),
            exit_code: None,
            started: now_iso(),
            ended: None,
            head,
            output: String::new(),
        });
    });
    emit_changed(app, root);

    let (app, root, id, session) = (app.clone(), root.to_path_buf(), id.to_string(), run.session);
    std::thread::spawn(move || {
        let mut output = String::new();
        let mut outcome = ("passed", Some(0));
        let several = steps.len() > 1;
        for (step, dir) in steps.iter().zip(&dirs) {
            if several {
                output.push_str(&format!("$ {}\n", step.name));
            }
            match run_script(&app, &session, dir, step) {
                Ok((code, text)) => {
                    output.push_str(&text);
                    if code != Some(0) {
                        outcome = ("failed", code);
                        break;
                    }
                }
                Err(e) => {
                    output.push_str(&e);
                    outcome = ("error", None);
                    break;
                }
            }
            // Stopped by the user between steps.
            if !app.state::<TaskState>().verifying.lock().unwrap().contains_key(&session) {
                outcome = ("failed", None);
                break;
            }
        }
        let lines = crate::run_log::plain_lines(&output);
        let tail = lines[lines.len().saturating_sub(VERIFY_LINES)..].join("\n");
        let stopped = !app.state::<TaskState>().verifying.lock().unwrap().contains_key(&session);
        let _ = update_run(&root, &id, &session, |r| {
            if let Some(v) = r.verify.as_mut() {
                v.state = outcome.0.into();
                v.exit_code = outcome.1;
                v.ended = Some(now_iso());
                v.output = if stopped { format!("{tail}\n[Stopped.]") } else { tail };
            }
        });
        app.state::<TaskState>().verifying.lock().unwrap().remove(&session);
        emit_changed(&app, &root);
    });
    Ok(())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn task_verify(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    id: String,
    session: Option<String>,
    name: String,
    steps: Vec<VerifyStep>,
) -> Result<(), String> {
    let root = task_root(&ws, &root)?;
    crate::fs::off_thread(move || verify(&app, &root, &id, session.as_deref(), name, steps)).await
}

/// Stop a run's verify.
#[tauri::command]
pub async fn task_verify_stop(app: AppHandle, ws: State<'_, Workspace>, root: String, id: String, session: Option<String>) -> Result<(), String> {
    let root = task_root(&ws, &root)?;
    let run = run_for(&root, &id, session.as_deref())?;
    let pid = app.state::<TaskState>().verifying.lock().unwrap().remove(&run.session).flatten();
    if let Some(pid) = pid {
        crate::platform::kill_tree(pid, Duration::from_secs(2));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "---\nid: t_7f3k2q            # stable, never reused\ntitle: Dark mode for the diff viewer\nstatus: todo            # see 7.3\nlabels: [ui, \"a, b\"]\nexternal:\n  provider: linear\n  url: https://linear.app/x\n---\n\n## Goal\nIt follows the theme.\r\n\n## Acceptance criteria\n- [ ] Diff viewer follows the app theme\n- [x] No hard-coded colours\n\n```\n- [ ] not a box\n```\n\n## Relevant files\n- [ ] stray box\n";

    #[test]
    fn parses_frontmatter_and_keeps_the_body() {
        let doc = Doc::parse(SAMPLE);
        assert_eq!(doc.get("id").as_deref(), Some("t_7f3k2q"));
        assert_eq!(doc.get("status").as_deref(), Some("todo"));
        assert_eq!(doc.list("labels"), vec!["ui", "a, b"]);
        assert_eq!(doc.nested("external", "url").as_deref(), Some("https://linear.app/x"));
        assert!(doc.body.starts_with("\n## Goal"));
        assert_eq!(doc.render(), SAMPLE);
    }

    #[test]
    fn setting_a_key_keeps_its_comment_and_the_body_bytes() {
        let mut doc = Doc::parse(SAMPLE);
        let body = doc.body.clone();
        doc.set("status", "in_progress");
        doc.set("priority", "high");
        assert!(doc.front.contains(&"status: in_progress  # see 7.3".to_string()));
        assert_eq!(doc.front.last().map(String::as_str), Some("priority: high"));
        assert_eq!(doc.body, body);
        let again = Doc::parse(&doc.render());
        assert_eq!(again.get("status").as_deref(), Some("in_progress"));
    }

    #[test]
    fn quotes_what_would_not_read_back() {
        assert_eq!(yaml_str("Plain title"), "Plain title");
        assert_eq!(yaml_str("Fix: the thing"), "\"Fix: the thing\"");
        assert_eq!(yaml_str("yes"), "\"yes\"");
        assert_eq!(yaml_str("42"), "\"42\"");
        assert_eq!(yaml_str("say \"hi\""), "say \"hi\"");
        for s in ["Fix: the thing", "- dash", "#hash", "a \"q\" b: c"] {
            assert_eq!(scalar(&yaml_str(s)), s);
        }
        assert_eq!(flow_list(&yaml_list(&["a".into(), "b, c".into()])), vec!["a", "b, c"]);
    }

    #[test]
    fn criteria_come_from_their_section_and_skip_code() {
        let c = criteria_of(&Doc::parse(SAMPLE).body);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].text, "Diff viewer follows the app theme");
        assert!(!c[0].done && c[1].done);
        assert_eq!(c[1].at, 1);
        // Without the section, every box counts.
        let all = criteria_of("- [ ] a\n* [x] b\n1. [ ] c\n-[ ] no\n");
        assert_eq!(all.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), vec!["a", "b", "c"]);
    }

    #[test]
    fn ticks_one_checkbox_in_place() {
        let body = Doc::parse(SAMPLE).body;
        let out = set_checkbox(&body, 0, true).unwrap();
        assert!(out.contains("- [x] Diff viewer follows"));
        assert_eq!(out.len(), body.len());
        let out = set_checkbox(&out, 1, false).unwrap();
        assert!(out.contains("- [ ] No hard-coded"));
        assert!(out.contains("It follows the theme.\r\n"));
        assert!(set_checkbox(&body, 9, true).is_err());
    }

    #[test]
    fn notes_go_at_the_end_of_their_section() {
        let body = "## Goal\nx\n\n## Notes\n<!-- newest last -->\n- one\n\n## After\ny\n";
        let out = append_note(body, "two");
        assert_eq!(out, "## Goal\nx\n\n## Notes\n<!-- newest last -->\n- one\n- two\n\n## After\ny\n");
        let out = append_note("## Goal\nx\n\n", "first");
        assert_eq!(out, "## Goal\nx\n\n## Notes\n- first\n");
    }

    #[test]
    fn slugs_and_ids() {
        assert_eq!(slug("Dark mode for the diff viewer!"), "dark-mode-for-the-diff-viewer");
        assert_eq!(slug("  --  "), "task");
        let id = new_session_id();
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'4');
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_796_206_440), "2026-12-02T10:14:00Z");
    }

    /// A run's lifecycle as git sees it: no work, then work, then merged.
    #[test]
    fn tells_work_and_merges_apart() {
        let dir = std::env::temp_dir().join(format!("aditor-task-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("proj")).unwrap();
        std::fs::create_dir_all(dir.join("wt")).unwrap();
        let dir = canonicalize(&dir).unwrap();
        let repo_dir = dir.join("proj");
        let git = |at: &Path, args: &[&str]| run_git(at, args, None).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Test"],
            &["config", "user.email", "t@example.com"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(&repo_dir, args);
        }
        std::fs::write(repo_dir.join("a.txt"), "one\n").unwrap();
        git(&repo_dir, &["add", "-A"]);
        git(&repo_dir, &["commit", "-q", "-m", "first"]);
        let start = git(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();

        let info = worktree::create_at(&repo_dir, "task/x", &dir.join("wt"), true).unwrap();
        let wt = PathBuf::from(&info.path);
        let run = Run {
            session: new_session_id(),
            agent: "claude".into(),
            branch: "task/x".into(),
            base: "main".into(),
            base_commit: Some(start.clone()),
            worktree: info.path.clone(),
            started: now_iso(),
            ended: None,
            outcome: "running".into(),
            cost_usd: None,
            verify: None,
            pushed: None,
            pr_url: None,
        };
        let repo = Repository::open(&repo_dir).unwrap();
        assert!(!work_exists(&wt, Some(&start)));
        assert!(!merged(&repo, &run), "an untouched branch is not a merge");

        std::fs::write(wt.join("b.txt"), "two\n").unwrap();
        assert!(work_exists(&wt, Some(&start)), "uncommitted work counts");
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-q", "-m", "second"]);
        assert!(work_exists(&wt, Some(&start)), "so do commits");
        assert!(!merged(&repo, &run));

        git(&repo_dir, &["merge", "-q", "--no-edit", "task/x"]);
        assert!(merged(&repo, &run));
        let _ = run_git(&repo_dir, &["worktree", "remove", "--force", &info.path], None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn creates_and_updates_a_task_file() {
        let dir = std::env::temp_dir().join(format!("aditor-tasks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let t = create_in(
            &dir,
            Draft { title: "Export: OPML".into(), body: Some("Feeds out.".into()), ..Draft::default() },
        )
        .unwrap();
        assert!(t.file.ends_with("export-opml.md"));
        assert_eq!(t.title, "Export: OPML");
        assert_eq!(t.status, "todo");
        assert!(t.body.contains("## Goal\nFeeds out.\n"));
        let again = create_in(&dir, Draft { title: "Export: OPML".into(), ..Draft::default() }).unwrap();
        assert!(again.file.ends_with("export-opml-2.md"));

        let crit = t.criteria[0].at;
        let u = update_in(
            &dir,
            &t.id,
            &Patch { status: Some("review".into()), check: Some(Check { at: crit, done: true }), ..Patch::default() },
        )
        .unwrap();
        assert_eq!(u.status, "review");
        assert!(u.criteria[0].done);
        assert!(update_in(&dir, &t.id, &Patch { status: Some("bogus".into()), ..Patch::default() }).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sections_skip_template_comments_and_stop_at_the_next_heading() {
        let body = "## Goal\nDark diffs.\n\n## Notes\n<!-- Appended by the agent. -->\n- 10:00 Kept the API.\n\n## Out of scope\n- Themes\n";
        assert_eq!(section_text(body, "goal"), "Dark diffs.");
        assert_eq!(section_text(body, "notes"), "- 10:00 Kept the API.");
        assert_eq!(section_text(body, "relevant files"), "");
    }

    #[test]
    fn a_pull_request_says_what_the_task_did() {
        let doc = Doc::parse("---\nid: t_1\ntitle: Dark mode\n---\n## Goal\nDark diffs.\n\n## Acceptance criteria\n- [x] Follows the theme\n- [ ] No hard-coded colours\n\n## Notes\n- Kept the API.\n");
        let body = pr_body(&Task::from_doc(&doc, Path::new("/p/.aditor/tasks/dark.md")));
        assert!(body.starts_with("Dark diffs.\n\n## Acceptance criteria\n\n- [x] Follows the theme\n- [ ] No hard-coded colours\n"));
        assert!(body.contains("## Notes\n\n- Kept the API.\n"));
        // A bare task still gets a description.
        let doc = Doc::parse("---\nid: t_2\ntitle: Bare\n---\n");
        assert_eq!(pr_body(&Task::from_doc(&doc, Path::new("/p/bare.md"))), "Bare");
    }

    #[test]
    fn github_remotes_in_every_form() {
        for url in [
            "git@github.com:acme/feeds.git",
            "https://github.com/acme/feeds",
            "https://github.com/acme/feeds.git/",
            "ssh://git@github.com/acme/feeds.git",
            "https://token@github.com/acme/feeds.git",
        ] {
            assert_eq!(github_repo(url).as_deref(), Some("https://github.com/acme/feeds"), "{url}");
        }
        assert_eq!(github_repo("git@gitlab.com:acme/feeds.git"), None);
        assert_eq!(github_repo("https://github.com/acme"), None);
    }

    fn ticket(body: &str) -> crate::trackers::Issue {
        crate::trackers::Issue {
            provider: "linear".into(),
            reference: "ENG-412".into(),
            url: "https://linear.app/acme/issue/ENG-412".into(),
            title: "Retry rate-limited feed fetches".into(),
            body: body.into(),
            state: "In Progress".into(),
            closed: false,
            updated: None,
        }
    }

    #[test]
    fn upstream_is_replaced_as_a_whole_and_its_headings_kept_inside() {
        let section = upstream_section("linear", "Feeds fail.\n\n## Steps\n```\n## not a heading\n```\n");
        assert!(section.starts_with("## Upstream\n<!-- Replaced on every refresh from Linear."));
        assert!(section.contains("\n#### Steps\n"));
        assert!(section.contains("\n## not a heading\n"), "fenced code stays as it was");

        let body = format!("{section}\n## Acceptance criteria\n- [ ] Back off\n");
        let again = replace_upstream(&body, &section);
        assert_eq!(again, body, "the same ticket changes nothing");
        let newer = upstream_section("linear", "Feeds fail with 429.");
        let out = replace_upstream(&body, &newer);
        assert!(out.contains("Feeds fail with 429.\n\n## Acceptance criteria\n- [ ] Back off\n"));
        assert!(!out.contains("Steps"));
        // Deleted by the user: back at the top.
        let out = replace_upstream("\n## Goal\nx\n", &newer);
        assert!(out.starts_with("\n## Upstream\n"));
        assert!(out.ends_with("\n\n## Goal\nx\n"));
    }

    #[test]
    fn external_block_replaces_its_lines() {
        let mut doc = Doc::parse("---\nid: t_1\nexternal:\n  provider: linear\n  ref: ENG-1\nstatus: todo\n---\n");
        doc.set_block("external", &[("provider", "jira".into()), ("ref", "X-2".into())]);
        assert_eq!(doc.nested("external", "provider").as_deref(), Some("jira"));
        assert_eq!(doc.get("status").as_deref(), Some("todo"));
        assert_eq!(doc.front.len(), 5);
    }

    #[test]
    fn a_ticket_becomes_a_task_file_once() {
        let dir = std::env::temp_dir().join(format!("aditor-linked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let t = create_linked(&dir, &ticket("Feeds that return 429 fail.")).unwrap();
        assert!(t.file.ends_with("linear-ENG-412.md"));
        assert_eq!(t.provider.as_deref(), Some("linear"));
        assert_eq!(t.external_ref.as_deref(), Some("ENG-412"));
        assert_eq!(t.external_state.as_deref(), Some("In Progress"));
        assert_eq!(t.source, "linear");
        assert!(t.body.starts_with("## Upstream\n"));
        assert_eq!(find_linked(&dir, "linear", "eng-412").as_deref(), Some(t.id.as_str()));
        // A second import is the same task.
        let again = create_linked(&dir, &ticket("changed")).unwrap();
        assert_eq!(again.id, t.id);
        assert_eq!(linked_stem("github", "142"), "gh-142");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_verify_step_stays_in_its_worktree() {
        let wt = Path::new("/wt");
        assert_eq!(inside(wt, "").unwrap(), PathBuf::from("/wt/"));
        assert_eq!(inside(wt, "web/app").unwrap(), PathBuf::from("/wt/web/app"));
        assert!(inside(wt, "../elsewhere").is_err());
        assert!(inside(wt, "/etc").is_err());
    }
}
