//! Jira Cloud, through its REST API with an email and an API token.
//!
//! A query is JQL. Plain words search the text, and an issue key on its own
//! finds that issue. Descriptions come as Atlassian Document Format and are
//! read as markdown; comments go back the same way.

use std::collections::BTreeSet;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde_json::{json, Value};

use super::{enc, epoch, now_secs, Conn, Http, Issue, Tracker};

const FIELDS: &str = "summary,description,status,updated";

pub(super) struct Jira {
    http: Http,
    site: String,
    auth: String,
}

impl Jira {
    pub fn new(conn: &Conn, token: String) -> Result<Jira, String> {
        let site = site_url(&conn.site).ok_or("Enter your Jira site, like https://acme.atlassian.net.")?;
        if conn.email.trim().is_empty() {
            return Err("Enter the email your Jira API token belongs to.".into());
        }
        let auth = format!("Basic {}", B64.encode(format!("{}:{}", conn.email.trim(), token)));
        Ok(Jira { http: Http::new("Jira"), site, auth })
    }

    fn call(&self, method: &str, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<super::Answer, String> {
        let headers = [
            ("Authorization", self.auth.as_str()),
            ("Accept", "application/json"),
            ("Content-Type", "application/json"),
        ];
        self.http.send(method, &format!("{}{path}", self.site), &headers, query, body)
    }

    fn ok(&self, method: &str, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<Value, String> {
        let a = self.call(method, path, query, body)?;
        if !a.found() {
            return Err(format!("Jira: {path} was not found."));
        }
        Ok(a.body)
    }

    fn issue(&self, v: &Value) -> Issue {
        let f = &v["fields"];
        let key = v["key"].as_str().unwrap_or_default().to_string();
        Issue {
            provider: "jira".into(),
            url: format!("{}/browse/{key}", self.site),
            reference: key,
            title: f["summary"].as_str().unwrap_or_default().to_string(),
            body: adf_markdown(&f["description"]),
            state: f["status"]["name"].as_str().unwrap_or_default().to_string(),
            closed: f["status"]["statusCategory"]["key"].as_str() == Some("done"),
            updated: f["updated"].as_str().map(str::to_string),
        }
    }

    /// Run `jql`, at most `pages` pages of 100.
    fn jql(&self, jql: &str, pages: usize) -> Result<Vec<Issue>, String> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..pages {
            let mut q = vec![("jql", jql), ("fields", FIELDS), ("maxResults", "100")];
            if let Some(t) = &token {
                q.push(("nextPageToken", t.as_str()));
            }
            let v = self.ok("GET", "/rest/api/3/search/jql", &q, None)?;
            if let Some(a) = v["issues"].as_array() {
                out.extend(a.iter().map(|i| self.issue(i)));
            }
            match v["nextPageToken"].as_str() {
                Some(t) if v["isLast"].as_bool() != Some(true) => token = Some(t.to_string()),
                _ => break,
            }
        }
        Ok(out)
    }
}

/// `acme.atlassian.net` or a full URL -> `https://acme.atlassian.net`.
fn site_url(site: &str) -> Option<String> {
    let s = site.trim().trim_end_matches('/');
    if s.is_empty() {
        return None;
    }
    Some(if s.starts_with("http://") || s.starts_with("https://") { s.to_string() } else { format!("https://{s}") })
}

/// `ENG-412`.
fn is_key(s: &str) -> bool {
    let Some((p, n)) = s.split_once('-') else { return false };
    !p.is_empty()
        && p.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !n.is_empty()
        && n.chars().all(|c| c.is_ascii_digit())
}

/// A query as JQL: JQL as written, a key as that issue, words as a text search.
fn to_jql(query: &str) -> String {
    let q = query.trim();
    if q.is_empty() {
        return "assignee = currentUser()".into();
    }
    if is_key(q) {
        return format!("key = {}", q.to_ascii_uppercase());
    }
    let lower = q.to_ascii_lowercase();
    let jqlish = ["=", "~", " in ", " is ", "order by", " was ", " changed"]
        .iter()
        .any(|op| lower.contains(op));
    if jqlish {
        q.to_string()
    } else {
        format!("text ~ \"{}\"", q.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// `jql` and `extra` both, with its ORDER BY kept at the end.
fn and(jql: &str, extra: &str) -> String {
    let lower = jql.to_ascii_lowercase();
    let (filter, order) = match lower.rfind("order by") {
        Some(at) => (jql[..at].trim(), jql[at..].trim()),
        None => (jql.trim(), "ORDER BY updated DESC"),
    };
    if filter.is_empty() {
        format!("{extra} {order}")
    } else {
        format!("({filter}) AND {extra} {order}")
    }
}

/// `updated >= -Nm`: relative, so the user's timezone in Jira does not matter.
fn updated_since(since: &str) -> String {
    let mins = epoch(since).map_or(24 * 60, |s| ((now_secs() - s) / 60).max(0) + 2);
    format!("updated >= -{mins}m")
}

// ------------------------------------------------------------------ ADF ---

/// Atlassian Document Format as markdown, for `## Upstream`.
pub(super) fn adf_markdown(doc: &Value) -> String {
    if let Some(s) = doc.as_str() {
        return s.to_string();
    }
    let mut out = String::new();
    blocks(doc["content"].as_array().map(Vec::as_slice).unwrap_or_default(), "", &mut out);
    out.trim().to_string()
}

fn blocks(nodes: &[Value], indent: &str, out: &mut String) {
    for n in nodes {
        let content = n["content"].as_array().map(Vec::as_slice).unwrap_or_default();
        match n["type"].as_str().unwrap_or_default() {
            "paragraph" => {
                out.push_str(indent);
                out.push_str(&inline(content).replace('\n', &format!("\n{indent}")));
                out.push_str("\n\n");
            }
            "heading" => {
                let level = n["attrs"]["level"].as_u64().unwrap_or(2).clamp(1, 6) as usize;
                out.push_str(&format!("{} {}\n\n", "#".repeat(level), inline(content)));
            }
            "bulletList" | "orderedList" | "taskList" => {
                let ordered = n["type"] == "orderedList";
                for (i, item) in content.iter().enumerate() {
                    let marker = if n["type"] == "taskList" {
                        if item["attrs"]["state"] == "DONE" { "- [x] ".to_string() } else { "- [ ] ".to_string() }
                    } else if ordered {
                        format!("{}. ", i + 1)
                    } else {
                        "- ".to_string()
                    };
                    let inner = item["content"].as_array().map(Vec::as_slice).unwrap_or_default();
                    let mut text = String::new();
                    if item["type"] == "taskItem" {
                        text = inline(inner);
                    } else {
                        blocks(inner, "", &mut text);
                    }
                    let text = text.trim().replace('\n', &format!("\n{indent}  "));
                    out.push_str(&format!("{indent}{marker}{}\n", text.replace("\n  \n", "\n")));
                }
                out.push('\n');
            }
            "codeBlock" => {
                let lang = n["attrs"]["language"].as_str().unwrap_or_default();
                out.push_str(&format!("```{lang}\n{}\n```\n\n", inline(content)));
            }
            "blockquote" | "panel" => {
                let mut inner = String::new();
                blocks(content, "", &mut inner);
                for l in inner.trim().lines() {
                    out.push_str(&format!("> {l}\n"));
                }
                out.push('\n');
            }
            "rule" => out.push_str("---\n\n"),
            "table" => {
                for (i, row) in content.iter().enumerate() {
                    let cells: Vec<String> = row["content"]
                        .as_array()
                        .map(|cs| {
                            cs.iter()
                                .map(|c| {
                                    let mut t = String::new();
                                    blocks(c["content"].as_array().map(Vec::as_slice).unwrap_or_default(), "", &mut t);
                                    t.trim().replace('\n', " ")
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    out.push_str(&format!("| {} |\n", cells.join(" | ")));
                    if i == 0 {
                        out.push_str(&format!("|{}\n", " --- |".repeat(cells.len().max(1))));
                    }
                }
                out.push('\n');
            }
            "mediaSingle" | "mediaGroup" => out.push_str("_(attachment)_\n\n"),
            _ if !content.is_empty() => blocks(content, indent, out),
            _ => {
                let t = inline(std::slice::from_ref(n));
                if !t.is_empty() {
                    out.push_str(&t);
                    out.push_str("\n\n");
                }
            }
        }
    }
}

fn inline(nodes: &[Value]) -> String {
    let mut out = String::new();
    for n in nodes {
        match n["type"].as_str().unwrap_or_default() {
            "text" => {
                let mut t = n["text"].as_str().unwrap_or_default().to_string();
                for m in n["marks"].as_array().map(Vec::as_slice).unwrap_or_default() {
                    t = match m["type"].as_str().unwrap_or_default() {
                        "code" => format!("`{t}`"),
                        "strong" => format!("**{t}**"),
                        "em" => format!("_{t}_"),
                        "strike" => format!("~~{t}~~"),
                        "link" => format!("[{t}]({})", m["attrs"]["href"].as_str().unwrap_or_default()),
                        _ => t,
                    };
                }
                out.push_str(&t);
            }
            "hardBreak" => out.push('\n'),
            "mention" | "emoji" | "status" => {
                out.push_str(n["attrs"]["text"].as_str().or_else(|| n["attrs"]["shortName"].as_str()).unwrap_or_default())
            }
            "inlineCard" | "blockCard" => out.push_str(n["attrs"]["url"].as_str().unwrap_or_default()),
            "date" => out.push_str(n["attrs"]["timestamp"].as_str().unwrap_or_default()),
            _ => out.push_str(&inline(n["content"].as_array().map(Vec::as_slice).unwrap_or_default())),
        }
    }
    out
}

/// Markdown as ADF, for a comment: paragraphs, line breaks, and links.
fn markdown_adf(md: &str) -> Value {
    let paragraphs: Vec<Value> = md
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut content = Vec::new();
            for (i, line) in p.lines().enumerate() {
                if i > 0 {
                    content.push(json!({ "type": "hardBreak" }));
                }
                let mut words = String::new();
                for (j, w) in line.split(' ').enumerate() {
                    let sep = if j > 0 { " " } else { "" };
                    if w.starts_with("https://") || w.starts_with("http://") {
                        words.push_str(sep);
                        if !words.is_empty() {
                            content.push(json!({ "type": "text", "text": std::mem::take(&mut words) }));
                        }
                        content.push(json!({ "type": "text", "text": w, "marks": [{ "type": "link", "attrs": { "href": w } }] }));
                    } else {
                        words.push_str(sep);
                        words.push_str(w);
                    }
                }
                if !words.is_empty() {
                    content.push(json!({ "type": "text", "text": words }));
                }
            }
            json!({ "type": "paragraph", "content": content })
        })
        .collect();
    json!({ "type": "doc", "version": 1, "content": paragraphs })
}

impl Tracker for Jira {
    fn whoami(&self) -> Result<String, String> {
        let v = self.ok("GET", "/rest/api/3/myself", &[], None)?;
        Ok(v["displayName"].as_str().or_else(|| v["emailAddress"].as_str()).unwrap_or("Jira").to_string())
    }

    fn search(&self, query: &str, open_only: bool) -> Result<Vec<Issue>, String> {
        let jql = to_jql(query);
        let lower = jql.to_ascii_lowercase();
        let jql = if open_only && !lower.contains("status") && !lower.starts_with("key =") {
            and(&jql, "statusCategory != Done")
        } else if !lower.contains("order by") {
            format!("{jql} ORDER BY updated DESC")
        } else {
            jql
        };
        let mut found = self.jql(&jql, 1)?;
        found.truncate(50);
        Ok(found)
    }

    fn get(&self, reference: &str) -> Result<Option<Issue>, String> {
        let a = self.call("GET", &format!("/rest/api/3/issue/{}", enc(reference)), &[("fields", FIELDS)], None)?;
        Ok(a.found().then(|| self.issue(&a.body)))
    }

    fn changed_since(&self, query: &str, since: &str) -> Result<Vec<Issue>, String> {
        self.jql(&and(&to_jql(query), &updated_since(since)), 3)
    }

    /// The projects the tickets are in, updated since: one search, not one
    /// request per ticket.
    fn updated(&self, refs: &[String], since: &str) -> Result<Vec<Issue>, String> {
        let projects: BTreeSet<String> = refs
            .iter()
            .filter(|r| is_key(r))
            .filter_map(|r| r.split_once('-').map(|(p, _)| p.to_ascii_uppercase()))
            .collect();
        if projects.is_empty() {
            return Ok(Vec::new());
        }
        let list: Vec<String> = projects.iter().map(|p| format!("\"{p}\"")).collect();
        let jql = format!("project in ({}) AND {} ORDER BY updated DESC", list.join(", "), updated_since(since));
        Ok(self
            .jql(&jql, 3)?
            .into_iter()
            .filter(|i| refs.iter().any(|r| r.eq_ignore_ascii_case(&i.reference)))
            .collect())
    }

    fn states(&self) -> Result<Vec<String>, String> {
        let v = self.ok("GET", "/rest/api/3/status", &[], None)?;
        let names: BTreeSet<String> = v
            .as_array()
            .map(|a| a.iter().filter_map(|s| s["name"].as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        Ok(names.into_iter().collect())
    }

    /// Jira moves an issue by a transition, not to a state: the one leading to it.
    fn set_state(&self, reference: &str, state: &str) -> Result<(), String> {
        let want = state.trim();
        let path = format!("/rest/api/3/issue/{}", enc(reference));
        let now = self.ok("GET", &path, &[("fields", "status")], None)?;
        let current = now["fields"]["status"]["name"].as_str().unwrap_or_default().to_string();
        if current.eq_ignore_ascii_case(want) {
            return Ok(());
        }
        let v = self.ok("GET", &format!("{path}/transitions"), &[], None)?;
        let transitions = v["transitions"].as_array().cloned().unwrap_or_default();
        let t = transitions
            .iter()
            .find(|t| t["to"]["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(want)))
            .or_else(|| transitions.iter().find(|t| t["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(want))))
            .ok_or_else(|| format!("Jira offers no way to move {reference} from “{current}” to “{want}”."))?;
        let id = t["id"].as_str().unwrap_or_default();
        self.ok("POST", &format!("{path}/transitions"), &[], Some(&json!({ "transition": { "id": id } })))?;
        Ok(())
    }

    fn comment(&self, reference: &str, markdown: &str) -> Result<(), String> {
        let path = format!("/rest/api/3/issue/{}/comment", enc(reference));
        self.ok("POST", &path, &[], Some(&json!({ "body": markdown_adf(markdown) })))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_become_jql() {
        assert_eq!(to_jql("eng-12"), "key = ENG-12");
        assert_eq!(to_jql("project = ENG AND labels = aditor"), "project = ENG AND labels = aditor");
        assert_eq!(to_jql("flaky \"test\""), "text ~ \"flaky \\\"test\\\"\"");
        assert_eq!(to_jql(""), "assignee = currentUser()");
        assert_eq!(
            and("project = ENG ORDER BY created", "statusCategory != Done"),
            "(project = ENG) AND statusCategory != Done ORDER BY created"
        );
        assert_eq!(and("", "x = 1"), "x = 1 ORDER BY updated DESC");
    }

    #[test]
    fn sites() {
        assert_eq!(site_url("acme.atlassian.net/").as_deref(), Some("https://acme.atlassian.net"));
        assert_eq!(site_url(" "), None);
    }

    #[test]
    fn adf_reads_as_markdown() {
        let doc = json!({ "type": "doc", "version": 1, "content": [
            { "type": "heading", "attrs": { "level": 2 }, "content": [{ "type": "text", "text": "Why" }] },
            { "type": "paragraph", "content": [
                { "type": "text", "text": "Feeds that " },
                { "type": "text", "text": "429", "marks": [{ "type": "code" }] },
                { "type": "text", "text": " fail." },
            ] },
            { "type": "bulletList", "content": [
                { "type": "listItem", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "one" }] }] },
                { "type": "listItem", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "two" }] }] },
            ] },
            { "type": "codeBlock", "attrs": { "language": "rust" }, "content": [{ "type": "text", "text": "let x = 1;" }] },
        ] });
        assert_eq!(adf_markdown(&doc), "## Why\n\nFeeds that `429` fail.\n\n- one\n- two\n\n```rust\nlet x = 1;\n```");
        assert_eq!(adf_markdown(&Value::Null), "");
    }

    #[test]
    fn comments_become_adf_with_links() {
        let v = markdown_adf("Merged `x`.\nPR: https://github.com/a/b/pull/1\n\nDone");
        let p = &v["content"][0]["content"];
        assert_eq!(p[0]["text"], "Merged `x`.");
        assert_eq!(p[1]["type"], "hardBreak");
        assert_eq!(p[2]["text"], "PR: ");
        assert_eq!(p[3]["marks"][0]["attrs"]["href"], "https://github.com/a/b/pull/1");
        assert_eq!(v["content"][1]["content"][0]["text"], "Done");
    }
}
