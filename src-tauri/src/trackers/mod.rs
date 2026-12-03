//! External trackers: GitHub Issues, Linear, Jira and Plane tickets linked to
//! backlog tasks (see `tasks.rs`, "linked tasks").
//!
//! Linked, not mirrored. A refresh pulls a ticket's title, description and
//! state into its task file; Aditor pushes back only its own transitions -- a
//! run started, a branch pushed for review, the work merged -- and a comment
//! saying what was done. There is no merging of edits and no conflict to
//! resolve: each field has one owner.
//!
//! The frontend owns the settings (`settings.json` is opaque to Rust), so it
//! passes each call the connection it means -- site, push on or off, the state
//! mapping. The secrets are the one thing it never sees: API tokens live in the
//! OS keychain, and every request is made from here, never from the webview.
//!
//! What only this machine needs -- when each query was last polled, pushes
//! waiting to go out, warnings -- is in `~/.aditor/projects/<hash>/trackers.json`,
//! beside the run store, out of the repo.

mod github;
mod jira;
mod linear;
mod plane;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager, State};

use crate::fs::Workspace;
use crate::tasks::{self, emit_changed, iso, now_iso};

/// Every tracker Aditor speaks to, in the order they were added.
pub(crate) const PROVIDERS: [&str; 4] = ["github", "linear", "jira", "plane"];

/// A ticket, as every adapter hands it over.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub provider: String,
    /// `142` on GitHub, `ENG-412` elsewhere.
    #[serde(rename = "ref")]
    pub reference: String,
    pub url: String,
    pub title: String,
    /// The description, as markdown.
    pub body: String,
    /// The tracker's own name for where it stands.
    pub state: String,
    /// Done or cancelled, in the tracker's terms.
    pub closed: bool,
    pub updated: Option<String>,
}

/// A connection as the settings describe it: everything but the secret.
#[derive(Deserialize, Clone, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Conn {
    pub provider: String,
    /// Jira: `https://acme.atlassian.net`. Plane: its API's base URL.
    #[serde(default)]
    pub site: String,
    /// Jira: the account's email, which its API tokens go with.
    #[serde(default)]
    pub email: String,
    /// Plane: the workspace's slug.
    #[serde(default)]
    pub workspace: String,
    /// Push Aditor's transitions to the tracker.
    #[serde(default)]
    pub push: bool,
    /// in_progress / review / done -> the tracker state each moves the ticket to.
    #[serde(default)]
    pub mapping: HashMap<String, String>,
}

/// A query whose matches become tasks on every refresh.
#[derive(Deserialize, Clone, Debug)]
pub struct SavedQuery {
    pub provider: String,
    pub query: String,
}

/// What each tracker does for Aditor; one module per provider.
pub(crate) trait Tracker {
    /// The account the credentials belong to: the check that they work.
    fn whoami(&self) -> Result<String, String>;
    /// Tickets matching `query`, in the tracker's own query language or plain
    /// words; only open ones when `open_only` and the query does not say.
    fn search(&self, query: &str, open_only: bool) -> Result<Vec<Issue>, String>;
    /// One ticket; None when it is gone or this account cannot see it.
    fn get(&self, reference: &str) -> Result<Option<Issue>, String>;
    fn get_many(&self, refs: &[String]) -> Result<Vec<(String, Option<Issue>)>, String> {
        refs.iter().map(|r| Ok((r.clone(), self.get(r)?))).collect()
    }
    /// `query`'s tickets updated since `since`, open or closed: a saved
    /// query's poll, which must see a ticket close.
    fn changed_since(&self, query: &str, since: &str) -> Result<Vec<Issue>, String>;
    /// Of `refs`, the tickets updated since `since`: a linked task's poll.
    fn updated(&self, refs: &[String], since: &str) -> Result<Vec<Issue>, String> {
        let since = epoch(since);
        Ok(self
            .get_many(refs)?
            .into_iter()
            .filter_map(|(_, i)| i)
            .filter(|i| match (since, i.updated.as_deref().and_then(epoch)) {
                (Some(s), Some(u)) => u >= s,
                _ => true,
            })
            .collect())
    }
    /// The states a ticket can be moved to, for the mapping in Settings.
    fn states(&self) -> Result<Vec<String>, String>;
    fn set_state(&self, reference: &str, state: &str) -> Result<(), String>;
    fn comment(&self, reference: &str, markdown: &str) -> Result<(), String>;
}

// ------------------------------------------------------------------ http ---

/// A JSON client for one tracker: errors in words, a retry on 429.
pub(crate) struct Http {
    agent: ureq::Agent,
    who: &'static str,
}

/// A request's answer: 2xx, or 404/410 for the adapter to read as "gone".
pub(crate) struct Answer {
    pub status: u16,
    pub body: Value,
}

impl Answer {
    pub fn found(&self) -> bool {
        self.status != 404 && self.status != 410
    }
}

impl Http {
    pub fn new(who: &'static str) -> Http {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .build()
            .new_agent();
        Http { agent, who }
    }

    pub fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Answer, String> {
        for attempt in 0..3 {
            let sent = match method {
                "GET" | "DELETE" => {
                    let mut rb = if method == "GET" { self.agent.get(url) } else { self.agent.delete(url) };
                    for (k, v) in headers {
                        rb = rb.header(*k, *v);
                    }
                    for (k, v) in query {
                        rb = rb.query(*k, *v);
                    }
                    rb.call()
                }
                _ => {
                    let mut rb = match method {
                        "POST" => self.agent.post(url),
                        "PUT" => self.agent.put(url),
                        _ => self.agent.patch(url),
                    };
                    for (k, v) in headers {
                        rb = rb.header(*k, *v);
                    }
                    for (k, v) in query {
                        rb = rb.query(*k, *v);
                    }
                    match body {
                        Some(b) => rb.send_json(b),
                        None => rb.send_empty(),
                    }
                }
            };
            let mut resp = sent.map_err(|e| format!("Couldn't reach {}: {e}", self.who))?;
            let status = resp.status().as_u16();
            if status == 429 && attempt < 2 {
                // Back off as asked, within reason: a refresh must not hang.
                let wait = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .unwrap_or(5)
                    .min(20);
                std::thread::sleep(Duration::from_secs(wait));
                continue;
            }
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            let body: Value = if text.trim().is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&text).unwrap_or(Value::String(text))
            };
            return match status {
                200..=299 | 404 | 410 => Ok(Answer { status, body }),
                401 => Err(format!(
                    "{} rejected the credentials (HTTP 401). Reconnect it in Settings › Integrations.",
                    self.who
                )),
                429 => Err(format!("{} is rate limiting Aditor; it tries again on the next refresh.", self.who)),
                _ => Err(match error_message(&body) {
                    Some(m) => format!("{} (HTTP {status}): {m}", self.who),
                    None => format!("{} answered HTTP {status}.", self.who),
                }),
            };
        }
        unreachable!("the loop returns on its last attempt")
    }

    /// `send`, with anything but 2xx an error.
    pub fn ok(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Value, String> {
        let a = self.send(method, url, headers, query, body)?;
        if !a.found() {
            return Err(match error_message(&a.body) {
                Some(m) => format!("{}: {m}", self.who),
                None => format!("{}: not found ({url}).", self.who),
            });
        }
        Ok(a.body)
    }
}

/// The message in an error body, in the shapes these APIs use.
fn error_message(v: &Value) -> Option<String> {
    let s = v["message"]
        .as_str()
        .or_else(|| v["errorMessages"][0].as_str())
        .or_else(|| v["errors"][0]["message"].as_str())
        .or_else(|| v["detail"].as_str())
        .or_else(|| v["error"].as_str())
        .or_else(|| v["error"]["message"].as_str())
        .or_else(|| v.as_str())?;
    let s = s.trim();
    (!s.is_empty()).then(|| s.chars().take(300).collect())
}

/// `s` for a URL's path segment.
pub(crate) fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ------------------------------------------------------------------ time ---

/// Seconds since the epoch for an RFC 3339 timestamp, in the forms these
/// APIs write: `Z` or an offset with or without its colon, fractions or not.
pub(crate) fn epoch(s: &str) -> Option<i64> {
    let b = s.trim();
    let num = |r: std::ops::Range<usize>| b.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut rest = b.get(19..)?;
    if let Some(r) = rest.strip_prefix('.') {
        rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let offset = match rest.chars().next() {
        None | Some('Z') | Some('z') => 0,
        Some(sign @ ('+' | '-')) => {
            let digits: String = rest[1..].chars().filter(|c| c.is_ascii_digit()).collect();
            let h = digits.get(0..2)?.parse::<i64>().ok()?;
            let mi = digits.get(2..4).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
            let o = h * 3600 + mi * 60;
            if sign == '-' {
                -o
            } else {
                o
            }
        }
        _ => return None,
    };
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss - offset)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Now, less a margin for the tracker's clock and a poll's own length: the
/// next poll's `since`.
fn poll_mark() -> String {
    iso(now_secs() - 120)
}

// ---------------------------------------------------------------- query ---

/// A query's `key:value` and `key:"two words"` tokens, and the words left.
pub(crate) fn tokens(query: &str) -> (Vec<(String, String)>, String) {
    let mut pairs = Vec::new();
    let mut words = Vec::new();
    let chars = query.chars();
    let mut cur = String::new();
    let flush = |cur: &mut String, pairs: &mut Vec<(String, String)>, words: &mut Vec<String>| {
        if cur.is_empty() {
            return;
        }
        let t = std::mem::take(cur);
        match t.split_once(':') {
            Some((k, v)) if !k.is_empty() && !v.is_empty() && !v.starts_with('/') && k.chars().all(|c| c.is_ascii_alphabetic()) => {
                pairs.push((k.to_ascii_lowercase(), v.trim_matches('"').to_string()))
            }
            _ => words.push(t.trim_matches('"').to_string()),
        }
    };
    let mut quoted = false;
    for c in chars {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            c if c.is_whitespace() && !quoted => flush(&mut cur, &mut pairs, &mut words),
            c => cur.push(c),
        }
    }
    flush(&mut cur, &mut pairs, &mut words);
    (pairs, words.join(" "))
}

/// HTML to plain text, for descriptions that come only as HTML.
pub(crate) fn html_text(html: &str) -> String {
    let mut out = String::new();
    let mut tag = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => {
                in_tag = true;
                tag.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                let name = tag.trim_start_matches('/').split_whitespace().next().unwrap_or("").to_ascii_lowercase();
                match name.as_str() {
                    "br" | "br/" => out.push('\n'),
                    "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "pre" | "blockquote" => {
                        if tag.starts_with('/') {
                            out.push_str("\n\n");
                        }
                    }
                    "li" if !tag.starts_with('/') => out.push_str("\n- "),
                    _ => {}
                }
            }
            c if in_tag => tag.push(c),
            c => out.push(c),
        }
    }
    let text = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let mut lines: Vec<&str> = Vec::new();
    for l in text.lines().map(str::trim_end) {
        if l.trim().is_empty() && lines.last().is_some_and(|p| p.trim().is_empty()) {
            continue;
        }
        lines.push(l);
    }
    lines.join("\n").trim().to_string()
}

/// Markdown to the small HTML a comment needs: paragraphs, line breaks, links.
pub(crate) fn comment_html(md: &str) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    md.split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| format!("<p>{}</p>", p.lines().map(esc).collect::<Vec<_>>().join("<br>")))
        .collect()
}

// ------------------------------------------------------------- secrets ---

const KEYCHAIN_SERVICE: &str = "Aditor";

fn entry(provider: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYCHAIN_SERVICE, &format!("tracker:{provider}"))
        .map_err(|e| format!("The keychain is not available: {e}"))
}

/// The secret saved for `provider`, from memory once read from the keychain.
fn secret(app: &AppHandle, provider: &str) -> Result<Option<String>, String> {
    let state = app.state::<TrackerState>();
    if let Some(s) = state.secrets.lock().unwrap().get(provider) {
        return Ok(Some(s.clone()));
    }
    match entry(provider)?.get_password() {
        Ok(s) => {
            state.secrets.lock().unwrap().insert(provider.to_string(), s.clone());
            Ok(Some(s))
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("The keychain would not give Aditor the {} token: {e}", tasks::provider_name(provider))),
    }
}

fn save_secret(app: &AppHandle, provider: &str, value: &str) -> Result<(), String> {
    entry(provider)?
        .set_password(value)
        .map_err(|e| format!("The token could not be saved in the keychain: {e}"))?;
    app.state::<TrackerState>()
        .secrets
        .lock()
        .unwrap()
        .insert(provider.to_string(), value.to_string());
    Ok(())
}

fn forget_secret(app: &AppHandle, provider: &str) -> Result<(), String> {
    app.state::<TrackerState>().secrets.lock().unwrap().remove(provider);
    app.state::<TrackerState>().gh_token.lock().unwrap().take();
    match entry(provider)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("The token could not be removed from the keychain: {e}")),
    }
}

/// GitHub's token: one saved in the keychain, else the GitHub CLI's login,
/// so someone with `gh` set up has nothing to connect.
fn github_token(app: &AppHandle) -> Result<Option<(String, &'static str)>, String> {
    if let Some(t) = secret(app, "github")? {
        return Ok(Some((t, "token")));
    }
    let state = app.state::<TrackerState>();
    if let Some((t, at)) = state.gh_token.lock().unwrap().clone() {
        if at.elapsed() < Duration::from_secs(600) {
            return Ok(Some((t, "gh")));
        }
    }
    if crate::pty::find_program("gh").is_none() {
        return Ok(None);
    }
    let home = crate::platform::home_dir().unwrap_or_else(std::env::temp_dir);
    match crate::git::run_gh(&home, &["auth", "token"], None) {
        Ok(out) if !out.trim().is_empty() => {
            let t = out.trim().to_string();
            *state.gh_token.lock().unwrap() = Some((t.clone(), Instant::now()));
            Ok(Some((t, "gh")))
        }
        _ => Ok(None),
    }
}

// --------------------------------------------------------------- state ---

#[derive(Default)]
pub struct TrackerState {
    /// Provider -> its secret, once read from the keychain: one prompt, if the
    /// keychain asks at all, not one per request.
    secrets: Mutex<HashMap<String, String>>,
    /// `gh auth token`, and when it was read.
    gh_token: Mutex<Option<(String, Instant)>>,
    /// Projects a refresh or a flush is going for: one at a time each.
    busy: Mutex<HashSet<PathBuf>>,
    /// When each project last refreshed on its own -- focus, the timer -- so
    /// several tabs and windows on it ask the trackers once.
    last_auto: Mutex<HashMap<PathBuf, Instant>>,
    /// Tasks a refresh is pulling now, for the row's ⟳.
    syncing: Mutex<HashSet<(PathBuf, String)>>,
}

/// Holds a project's refresh slot; frees it, and its tasks' ⟳, when dropped.
struct Busy<'a> {
    state: &'a TrackerState,
    root: PathBuf,
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.state.busy.lock().unwrap().remove(&self.root);
        self.state.syncing.lock().unwrap().retain(|(r, _)| *r != self.root);
    }
}

fn claim<'a>(state: &'a TrackerState, root: &Path) -> Option<Busy<'a>> {
    state
        .busy
        .lock()
        .unwrap()
        .insert(root.to_path_buf())
        .then(|| Busy { state, root: root.to_path_buf() })
}

// ---------------------------------------------------------- sync store ---

/// A transition waiting to reach a ticket.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct Push {
    /// in_progress | review | done
    event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    comment: Option<String>,
    queued: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default)]
    tries: u32,
}

#[derive(Serialize, Deserialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
struct SyncStore {
    /// Query key -> when it was last polled: the next poll's `since`.
    #[serde(default)]
    polled: BTreeMap<String, String>,
    /// Task id -> transitions not pushed yet, oldest first.
    #[serde(default)]
    pending: BTreeMap<String, Vec<Push>>,
    /// Task id -> what its row should warn of: a ticket gone, or closed
    /// upstream while a run was going.
    #[serde(default)]
    warnings: BTreeMap<String, String>,
}

static SYNC_GATE: Mutex<()> = Mutex::new(());

fn sync_path(root: &Path) -> Result<PathBuf, String> {
    Ok(tasks::project_dir(root)?.join("trackers.json"))
}

fn read_sync(root: &Path) -> SyncStore {
    sync_path(root)
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn with_sync<T>(root: &Path, f: impl FnOnce(&mut SyncStore) -> T) -> Result<T, String> {
    let _gate = SYNC_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let path = sync_path(root)?;
    let mut store = read_sync(root);
    let before = serde_json::to_string(&store).unwrap_or_default();
    let out = f(&mut store);
    if serde_json::to_string(&store).unwrap_or_default() != before {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(&store).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(out)
}

/// Queue transition `event` for task `id`'s ticket. Pushed on the next flush,
/// if the user has pushing on for its tracker; dropped there otherwise.
pub(crate) fn enqueue(root: &Path, id: &str, event: &str, comment: Option<String>) {
    let _ = with_sync(root, |s| {
        s.pending.entry(id.to_string()).or_default().push(Push {
            event: event.to_string(),
            comment,
            queued: now_iso(),
            error: None,
            tries: 0,
        })
    });
}

/// A linked task's sync, as its row shows it.
#[derive(Serialize, Clone, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SyncView {
    /// Transitions waiting to be pushed.
    pending: usize,
    /// Some have not been tried yet: the frontend flushes them.
    fresh: bool,
    /// Why the last push failed.
    error: Option<String>,
    warning: Option<String>,
    /// A refresh is pulling it now.
    syncing: bool,
}

/// Every task with something to say about its sync, and whether a refresh is
/// going for the project.
pub(crate) fn sync_view(app: &AppHandle, root: &Path) -> (HashMap<String, SyncView>, bool) {
    let store = read_sync(root);
    let mut out: HashMap<String, SyncView> = HashMap::new();
    for (id, pushes) in &store.pending {
        if pushes.is_empty() {
            continue;
        }
        let v = out.entry(id.clone()).or_default();
        v.pending = pushes.len();
        v.fresh = pushes.iter().any(|p| p.tries == 0);
        v.error = pushes.iter().find_map(|p| p.error.clone());
    }
    for (id, w) in &store.warnings {
        out.entry(id.clone()).or_default().warning = Some(w.clone());
    }
    let state = app.state::<TrackerState>();
    for (r, id) in state.syncing.lock().unwrap().iter() {
        if r == root {
            out.entry(id.clone()).or_default().syncing = true;
        }
    }
    let refreshing = state.busy.lock().unwrap().contains(root);
    (out, refreshing)
}

// ------------------------------------------------------------- adapters ---

fn not_connected(provider: &str) -> String {
    format!(
        "{} is not connected. Connect it in Settings › Integrations.",
        tasks::provider_name(provider)
    )
}

/// The `owner/repo` of the project's GitHub remote.
fn github_repo_of(root: &Path) -> Result<(String, String), String> {
    let repo = git2::Repository::open(root).map_err(|_| "This project is not a git repository.".to_string())?;
    let remote = crate::git::default_remote(&repo)?;
    let url = repo
        .find_remote(&remote)
        .ok()
        .and_then(|r| r.url().ok().map(str::to_string))
        .unwrap_or_default();
    let web = tasks::github_repo(&url).ok_or("This project has no GitHub remote to take issues from.")?;
    let path = web.trim_start_matches("https://github.com/");
    let (owner, name) = path.split_once('/').ok_or("This project has no GitHub remote.")?;
    Ok((owner.to_string(), name.to_string()))
}

/// The adapter for `conn`, with `secret` in place of the keychain's when the
/// user is connecting. `root` is the project, for GitHub's repository.
fn adapter(app: &AppHandle, conn: &Conn, root: Option<&Path>, secret_in: Option<&str>) -> Result<Box<dyn Tracker>, String> {
    let secret_for = |p: &str| -> Result<String, String> {
        match secret_in.filter(|s| !s.trim().is_empty()) {
            Some(s) => Ok(s.trim().to_string()),
            None => secret(app, p)?.ok_or_else(|| not_connected(p)),
        }
    };
    match conn.provider.as_str() {
        "github" => {
            let token = match secret_in.filter(|s| !s.trim().is_empty()) {
                Some(s) => s.trim().to_string(),
                None => github_token(app)?.map(|(t, _)| t).ok_or_else(|| {
                    "GitHub is not connected: log in with the GitHub CLI (gh auth login), or save a token in Settings › Integrations.".to_string()
                })?,
            };
            let repo = match root {
                Some(r) => Some(github_repo_of(r)?),
                None => None,
            };
            Ok(Box::new(github::GitHub::new(token, repo, conn)))
        }
        "linear" => Ok(Box::new(linear::Linear::new(secret_for("linear")?))),
        "jira" => Ok(Box::new(jira::Jira::new(conn, secret_for("jira")?)?)),
        "plane" => Ok(Box::new(plane::Plane::new(conn, secret_for("plane")?)?)),
        other => Err(format!("{other} is not a tracker Aditor knows.")),
    }
}

/// Adapters made once per refresh, failures and all.
struct Adapters<'a> {
    app: &'a AppHandle,
    root: &'a Path,
    conns: HashMap<String, Conn>,
    made: HashMap<String, Result<Box<dyn Tracker>, String>>,
}

impl<'a> Adapters<'a> {
    fn new(app: &'a AppHandle, root: &'a Path, conns: Vec<Conn>) -> Self {
        let conns = conns.into_iter().map(|c| (c.provider.clone(), c)).collect();
        Adapters { app, root, conns, made: HashMap::new() }
    }

    fn get(&mut self, provider: &str) -> Option<Result<&dyn Tracker, String>> {
        let conn = self.conns.get(provider)?;
        let (app, root) = (self.app, self.root);
        let made = self
            .made
            .entry(provider.to_string())
            .or_insert_with(|| adapter(app, conn, Some(root), None));
        Some(made.as_ref().map(|t| t.as_ref()).map_err(Clone::clone))
    }
}

// ------------------------------------------------------------- refresh ---

/// What a refresh did.
#[derive(Serialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// Titles of the tasks new matches of saved queries became.
    imported: Vec<String>,
    /// Linked tasks whose ticket had changed.
    updated: usize,
    /// Tasks marked done because their ticket closed.
    closed: usize,
    /// Transitions pushed to their tickets.
    pushed: usize,
    errors: Vec<String>,
    /// Another refresh had it, or one ran less than a minute ago.
    skipped: bool,
}

fn add_error(report: &mut Report, e: String) {
    if !report.errors.contains(&e) {
        report.errors.push(e);
    }
}

const LOST: &str = "The ticket was deleted, or this account can no longer see it.";
const CLOSED_LIVE: &str = "Closed upstream while a run of it is going.";

/// Pull every linked task's ticket, import new matches of the saved queries,
/// then push what is waiting. `full` asks for every ticket, not only those
/// updated since the last poll, so a deleted one shows; `only` limits it to one
/// task, as its row's Refresh does.
fn refresh(
    app: &AppHandle,
    root: &Path,
    conns: Vec<Conn>,
    queries: Vec<SavedQuery>,
    auto: bool,
    full: bool,
    only: Option<String>,
) -> Result<Report, String> {
    let state = app.state::<TrackerState>();
    let mut report = Report::default();
    if auto {
        let mut last = state.last_auto.lock().unwrap();
        if last.get(root).is_some_and(|at| at.elapsed() < Duration::from_secs(60)) {
            report.skipped = true;
            return Ok(report);
        }
        last.insert(root.to_path_buf(), Instant::now());
    }
    let Some(_busy) = claim(&state, root) else {
        report.skipped = true;
        return Ok(report);
    };
    let linked: Vec<tasks::Linked> = tasks::linked_tasks(root)
        .into_iter()
        .filter(|l| only.as_ref().is_none_or(|o| *o == l.id))
        .collect();
    {
        let mut syncing = state.syncing.lock().unwrap();
        for l in &linked {
            if conns.iter().any(|c| c.provider == l.provider) {
                syncing.insert((root.to_path_buf(), l.id.clone()));
            }
        }
    }
    emit_changed(app, root);

    let polled = read_sync(root).polled;
    let mut adapters = Adapters::new(app, root, conns);
    let mut marks: Vec<(String, String)> = Vec::new();
    let mut warn: Vec<(String, Option<&'static str>)> = Vec::new();
    let mut pulled: HashSet<String> = HashSet::new();

    let apply = |id: &str, issue: &Issue, report: &mut Report, warn: &mut Vec<(String, Option<&'static str>)>| {
        match tasks::pull(app, root, id, issue) {
            Ok(p) => {
                if p.changed {
                    report.updated += 1;
                }
                if p.marked_done {
                    report.closed += 1;
                }
                warn.push((id.to_string(), p.closed_while_live.then_some(CLOSED_LIVE)));
            }
            Err(e) => add_error(report, e),
        }
    };

    // Linked tasks, provider by provider.
    let mut by_provider: BTreeMap<String, Vec<&tasks::Linked>> = BTreeMap::new();
    for l in &linked {
        by_provider.entry(l.provider.clone()).or_default().push(l);
    }
    for (provider, items) in &by_provider {
        let tracker = match adapters.get(provider) {
            None => continue,
            Some(Err(e)) => {
                add_error(&mut report, e);
                continue;
            }
            Some(Ok(t)) => t,
        };
        let key = format!("linked:{provider}");
        let mark = poll_mark();
        let refs: Vec<String> = items.iter().map(|l| l.reference.clone()).collect();
        let id_of = |r: &str| items.iter().find(|l| l.reference.eq_ignore_ascii_case(r)).map(|l| l.id.clone());
        let since = polled.get(&key).filter(|_| !full && only.is_none());
        let done = match since {
            Some(since) => tracker.updated(&refs, since).map(|issues| {
                for issue in &issues {
                    if let Some(id) = id_of(&issue.reference) {
                        apply(&id, issue, &mut report, &mut warn);
                        pulled.insert(id);
                    }
                }
            }),
            None => tracker.get_many(&refs).map(|results| {
                for (r, issue) in &results {
                    let Some(id) = id_of(r) else { continue };
                    match issue {
                        Some(issue) => apply(&id, issue, &mut report, &mut warn),
                        None => warn.push((id.clone(), Some(LOST))),
                    }
                    pulled.insert(id);
                }
            }),
        };
        match done {
            Ok(()) if only.is_none() => marks.push((key, mark)),
            Ok(()) => {}
            Err(e) => add_error(&mut report, e),
        }
    }

    // Saved queries: new matches become tasks.
    if only.is_none() {
        for q in &queries {
            let tracker = match adapters.get(&q.provider) {
                None => continue,
                Some(Err(e)) => {
                    add_error(&mut report, e);
                    continue;
                }
                Some(Ok(t)) => t,
            };
            let key = format!("query:{}:{}", q.provider, q.query.trim());
            let mark = poll_mark();
            let found = match polled.get(&key).filter(|_| !full) {
                Some(since) => tracker.changed_since(&q.query, since),
                None => tracker.search(&q.query, true),
            };
            let issues = match found {
                Ok(i) => i,
                Err(e) => {
                    add_error(&mut report, format!("“{}”: {e}", q.query.trim()));
                    continue;
                }
            };
            for issue in &issues {
                match tasks::find_linked(root, &issue.provider, &issue.reference) {
                    Some(id) if pulled.contains(&id) => {}
                    Some(id) => {
                        apply(&id, issue, &mut report, &mut warn);
                        pulled.insert(id);
                    }
                    None if !issue.closed => match tasks::create_linked(root, issue) {
                        Ok(_) => report.imported.push(issue.title.clone()),
                        Err(e) => add_error(&mut report, e),
                    },
                    None => {}
                }
            }
            marks.push((key, mark));
        }
    }

    let live: HashSet<String> = tasks::linked_tasks(root).into_iter().map(|l| l.id).collect();
    with_sync(root, |s| {
        for (k, v) in marks {
            s.polled.insert(k, v);
        }
        for (id, w) in warn {
            match w {
                Some(w) => {
                    s.warnings.insert(id, w.to_string());
                }
                None => {
                    s.warnings.remove(&id);
                }
            }
        }
        // Warnings of tasks no longer linked, or no longer here.
        s.warnings.retain(|id, _| live.contains(id));
    })?;

    flush_with(root, &mut adapters, &mut report)?;
    drop(_busy);
    emit_changed(app, root);
    Ok(report)
}

/// Push every waiting transition its tracker can take now. One that fails
/// stays, with its error for the row's ⚠, and is tried again next time; the
/// task's later ones wait behind it, so a ticket never goes back a step.
fn flush_with(root: &Path, adapters: &mut Adapters, report: &mut Report) -> Result<(), String> {
    let pending = read_sync(root).pending;
    if pending.is_empty() {
        return Ok(());
    }
    let linked: HashMap<String, tasks::Linked> =
        tasks::linked_tasks(root).into_iter().map(|l| (l.id.clone(), l)).collect();
    for (id, pushes) in pending {
        let Some(task) = linked.get(&id) else {
            // The task is gone, or no longer linked: nothing to tell.
            with_sync(root, |s| s.pending.remove(&id))?;
            continue;
        };
        // Not connected here, or pushing off: this machine tells the ticket
        // nothing, and a later connection must not replay old moves.
        let conn = adapters.conns.get(&task.provider).cloned();
        let Some(conn) = conn.filter(|c| c.push) else {
            with_sync(root, |s| s.pending.remove(&id))?;
            continue;
        };
        let tracker = match adapters.get(&task.provider) {
            None => continue,
            Some(Err(e)) => {
                add_error(report, e);
                continue;
            }
            Some(Ok(t)) => t,
        };
        for push in pushes {
            let state = conn.mapping.get(&push.event).map(|s| s.trim()).filter(|s| !s.is_empty());
            let sent = (|| -> Result<(), String> {
                if let Some(s) = state {
                    tracker.set_state(&task.reference, s)?;
                }
                if let Some(c) = push.comment.as_deref().filter(|c| !c.trim().is_empty()) {
                    tracker.comment(&task.reference, c)?;
                }
                Ok(())
            })();
            let same = |p: &Push| p.queued == push.queued && p.event == push.event;
            match sent {
                Ok(()) => {
                    report.pushed += 1;
                    with_sync(root, |s| {
                        if let Some(list) = s.pending.get_mut(&id) {
                            list.retain(|p| !same(p));
                            if list.is_empty() {
                                s.pending.remove(&id);
                            }
                        }
                    })?;
                }
                Err(e) => {
                    add_error(report, e.clone());
                    with_sync(root, |s| {
                        if let Some(p) = s.pending.get_mut(&id).and_then(|l| l.iter_mut().find(|p| same(p))) {
                            p.error = Some(e);
                            p.tries += 1;
                        }
                    })?;
                    break;
                }
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------ commands ---

fn root_of(ws: &Workspace, root: &str) -> Result<PathBuf, String> {
    tasks::task_root(ws, root)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnStatus {
    provider: String,
    /// Credentials are there to use.
    connected: bool,
    /// "token" (the keychain) or "gh" (the GitHub CLI's login).
    via: Option<String>,
}

/// Which trackers have credentials on this machine. Asks no tracker anything.
#[tauri::command]
pub async fn tracker_status(app: AppHandle) -> Result<Vec<ConnStatus>, String> {
    crate::fs::off_thread(move || {
        Ok(PROVIDERS
            .iter()
            .map(|p| {
                let via = if *p == "github" {
                    github_token(&app).ok().flatten().map(|(_, via)| via.to_string())
                } else {
                    secret(&app, p).ok().flatten().map(|_| "token".to_string())
                };
                ConnStatus { provider: p.to_string(), connected: via.is_some(), via }
            })
            .collect())
    })
    .await
}

/// Check `conn` with `secret` -- or, without one, with what is saved -- and
/// save the secret once it works. Answers the account's name.
#[tauri::command]
pub async fn tracker_connect(app: AppHandle, conn: Conn, secret: Option<String>) -> Result<String, String> {
    crate::fs::off_thread(move || {
        let who = adapter(&app, &conn, None, secret.as_deref())?.whoami()?;
        if let Some(s) = secret.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            save_secret(&app, &conn.provider, s)?;
        }
        Ok(who)
    })
    .await
}

#[tauri::command]
pub async fn tracker_disconnect(app: AppHandle, provider: String) -> Result<(), String> {
    crate::fs::off_thread(move || forget_secret(&app, &provider)).await
}

/// The states a ticket can be moved to, for the mapping. GitHub's need a
/// project, for its repository's labels.
#[tauri::command]
pub async fn tracker_states(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: Option<String>,
    conn: Conn,
) -> Result<Vec<String>, String> {
    let root = match root {
        Some(r) => Some(root_of(&ws, &r)?),
        None => None,
    };
    crate::fs::off_thread(move || adapter(&app, &conn, root.as_deref(), None)?.states()).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    issue: Issue,
    /// The task already linked to it.
    task: Option<String>,
}

/// The import picker's search.
#[tauri::command]
pub async fn tracker_search(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    conn: Conn,
    query: String,
) -> Result<Vec<Hit>, String> {
    let root = root_of(&ws, &root)?;
    crate::fs::off_thread(move || {
        let issues = adapter(&app, &conn, Some(&root), None)?.search(&query, true)?;
        Ok(issues
            .into_iter()
            .map(|issue| {
                let task = tasks::find_linked(&root, &issue.provider, &issue.reference);
                Hit { issue, task }
            })
            .collect())
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Imported {
    id: String,
    title: String,
    /// It had a task already, which is opened instead.
    existed: bool,
}

/// Import tickets `refs` as tasks; one already imported is its task.
#[tauri::command]
pub async fn tracker_import(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    conn: Conn,
    refs: Vec<String>,
) -> Result<Vec<Imported>, String> {
    let root = root_of(&ws, &root)?;
    crate::fs::off_thread(move || {
        let tracker = adapter(&app, &conn, Some(&root), None)?;
        let mut out = Vec::new();
        for r in refs {
            if let Some(id) = tasks::find_linked(&root, &conn.provider, &r) {
                out.push(Imported { id, title: r, existed: true });
                continue;
            }
            let issue = tracker
                .get(&r)?
                .ok_or_else(|| format!("{} has no ticket {r} this account can see.", tasks::provider_name(&conn.provider)))?;
            let t = tasks::create_linked(&root, &issue)?;
            let (id, title) = tasks::id_and_title(&t);
            out.push(Imported { id, title, existed: false });
        }
        emit_changed(&app, &root);
        Ok(out)
    })
    .await
}

/// Refresh the project's linked tasks and saved queries, then push what is
/// waiting. `auto` is a refresh nobody asked for -- focus, the timer -- which
/// gives way to one less than a minute old.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn tracker_refresh(
    app: AppHandle,
    ws: State<'_, Workspace>,
    root: String,
    conns: Vec<Conn>,
    queries: Vec<SavedQuery>,
    auto: bool,
    full: bool,
    only: Option<String>,
) -> Result<Report, String> {
    let root = root_of(&ws, &root)?;
    crate::fs::off_thread(move || refresh(&app, &root, conns, queries, auto, full, only)).await
}

/// Push the transitions waiting, without pulling anything.
#[tauri::command]
pub async fn tracker_flush(app: AppHandle, ws: State<'_, Workspace>, root: String, conns: Vec<Conn>) -> Result<Report, String> {
    let root = root_of(&ws, &root)?;
    crate::fs::off_thread(move || {
        let state = app.state::<TrackerState>();
        let mut report = Report::default();
        let Some(busy) = claim(&state, &root) else {
            report.skipped = true;
            return Ok(report);
        };
        let mut adapters = Adapters::new(&app, &root, conns);
        flush_with(&root, &mut adapters, &mut report)?;
        drop(busy);
        emit_changed(&app, &root);
        Ok(report)
    })
    .await
}

/// Drop a task's waiting pushes and its warning: the user has seen to it.
#[tauri::command]
pub async fn tracker_dismiss(app: AppHandle, ws: State<'_, Workspace>, root: String, id: String) -> Result<(), String> {
    let root = root_of(&ws, &root)?;
    crate::fs::off_thread(move || {
        with_sync(&root, |s| {
            s.pending.remove(&id);
            s.warnings.remove(&id);
        })?;
        emit_changed(&app, &root);
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_in_every_form() {
        assert_eq!(epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(epoch("2026-12-02T10:14:00Z"), Some(1_796_206_440));
        assert_eq!(epoch("2026-12-02T10:14:00.123Z"), Some(1_796_206_440));
        assert_eq!(epoch("2026-12-02T11:14:00.000+0100"), Some(1_796_206_440));
        assert_eq!(epoch("2026-12-02T05:14:00-05:00"), Some(1_796_206_440));
        assert_eq!(epoch("2026-12-02T10:14:00.123456+00:00"), Some(1_796_206_440));
        assert_eq!(epoch("yesterday"), None);
        assert_eq!(epoch(&iso(1_796_206_440)), Some(1_796_206_440));
    }

    #[test]
    fn queries_split_into_tokens_and_words() {
        let (pairs, words) = tokens(r#"assignee:me label:aditor state:"In Progress" flaky   test"#);
        assert_eq!(
            pairs,
            vec![
                ("assignee".to_string(), "me".to_string()),
                ("label".to_string(), "aditor".to_string()),
                ("state".to_string(), "In Progress".to_string()),
            ]
        );
        assert_eq!(words, "flaky test");
        let (pairs, words) = tokens("https://x.y/z 10:30");
        assert!(pairs.is_empty());
        assert_eq!(words, "https://x.y/z 10:30");
    }

    #[test]
    fn html_reads_as_text() {
        assert_eq!(
            html_text("<p>Feeds that <strong>429</strong> fail.</p><ul><li>one</li><li>two &amp; three</li></ul>"),
            "Feeds that 429 fail.\n\n- one\n- two & three"
        );
        assert_eq!(comment_html("Done: a < b\nnext\n\nPara"), "<p>Done: a &lt; b<br>next</p><p>Para</p>");
    }

    #[test]
    fn path_segments_are_encoded() {
        assert_eq!(enc("in progress/x"), "in%20progress%2Fx");
        assert_eq!(enc("ENG-412"), "ENG-412");
    }
}
