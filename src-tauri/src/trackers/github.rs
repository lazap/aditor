//! GitHub Issues, in the project's own repository (its default remote).
//!
//! GitHub has two states, open and closed, so the mapping speaks in actions:
//! `close`, `open`, or `label:<name>`, which adds the label and takes off the
//! other labels the mapping uses -- an issue is "in progress" or "in review",
//! not both.

use serde_json::{json, Value};

use super::{enc, Conn, Http, Issue, Tracker};

const API: &str = "https://api.github.com";

pub(super) struct GitHub {
    http: Http,
    token: String,
    /// owner, name. None only while connecting, which needs no repository.
    repo: Option<(String, String)>,
    /// Every `label:` the mapping uses.
    mapped_labels: Vec<String>,
}

impl GitHub {
    pub fn new(token: String, repo: Option<(String, String)>, conn: &Conn) -> GitHub {
        let mapped_labels = conn
            .mapping
            .values()
            .filter_map(|v| v.trim().strip_prefix("label:").map(|l| l.trim().to_string()))
            .filter(|l| !l.is_empty())
            .collect();
        GitHub { http: Http::new("GitHub"), token, repo, mapped_labels }
    }

    fn repo(&self) -> Result<(&str, &str), String> {
        self.repo
            .as_ref()
            .map(|(o, n)| (o.as_str(), n.as_str()))
            .ok_or_else(|| "Open a project with a GitHub remote first.".to_string())
    }

    fn call(&self, method: &str, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<super::Answer, String> {
        let auth = format!("Bearer {}", self.token);
        let headers = [
            ("Authorization", auth.as_str()),
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
            ("User-Agent", "Aditor"),
        ];
        self.http.send(method, &format!("{API}{path}"), &headers, query, body)
    }

    fn ok(&self, method: &str, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<Value, String> {
        let a = self.call(method, path, query, body)?;
        if !a.found() {
            return Err(format!("GitHub: {path} was not found."));
        }
        Ok(a.body)
    }

    fn issue_path(&self, reference: &str) -> Result<String, String> {
        let (o, n) = self.repo()?;
        let number = reference.trim().trim_start_matches('#');
        if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!("{reference} is not a GitHub issue number."));
        }
        Ok(format!("/repos/{}/{}/issues/{number}", enc(o), enc(n)))
    }

    /// The search API, at most `pages` pages of 100.
    fn search_raw(&self, q: &str, pages: usize) -> Result<Vec<Issue>, String> {
        let mut out = Vec::new();
        for page in 1..=pages {
            let p = page.to_string();
            let v = self.ok(
                "GET",
                "/search/issues",
                &[("q", q), ("per_page", "100"), ("page", &p), ("sort", "updated"), ("order", "desc")],
                None,
            )?;
            let items = v["items"].as_array().cloned().unwrap_or_default();
            let n = items.len();
            out.extend(items.iter().map(issue));
            if n < 100 {
                break;
            }
        }
        Ok(out)
    }
}

fn issue(v: &Value) -> Issue {
    let closed = v["state"].as_str() == Some("closed");
    Issue {
        provider: "github".into(),
        reference: v["number"].as_u64().map(|n| n.to_string()).unwrap_or_default(),
        url: v["html_url"].as_str().unwrap_or_default().to_string(),
        title: v["title"].as_str().unwrap_or_default().to_string(),
        body: v["body"].as_str().unwrap_or_default().to_string(),
        state: if closed { "closed".into() } else { "open".into() },
        closed,
        updated: v["updated_at"].as_str().map(str::to_string),
    }
}

/// `query` without what says open or closed: a poll must see both.
fn without_state(query: &str) -> String {
    query
        .split_whitespace()
        .filter(|t| !matches!(t.to_ascii_lowercase().as_str(), "is:open" | "is:closed" | "state:open" | "state:closed"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn says_state(query: &str) -> bool {
    without_state(query).split_whitespace().count() != query.split_whitespace().count()
}

impl Tracker for GitHub {
    fn whoami(&self) -> Result<String, String> {
        let v = self.ok("GET", "/user", &[], None)?;
        Ok(v["login"].as_str().unwrap_or("GitHub").to_string())
    }

    fn search(&self, query: &str, open_only: bool) -> Result<Vec<Issue>, String> {
        let (o, n) = self.repo()?;
        let mut q = format!("repo:{o}/{n} is:issue {}", query.trim());
        if open_only && !says_state(query) {
            q.push_str(" is:open");
        }
        let mut found = self.search_raw(&q, 1)?;
        // A number typed on its own is that issue, whatever its text says.
        let t = query.trim().trim_start_matches('#');
        if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) && !found.iter().any(|i| i.reference == t) {
            if let Some(i) = self.get(t)? {
                found.insert(0, i);
            }
        }
        found.truncate(50);
        Ok(found)
    }

    fn get(&self, reference: &str) -> Result<Option<Issue>, String> {
        let a = self.call("GET", &self.issue_path(reference)?, &[], None)?;
        Ok(a.found().then(|| issue(&a.body)))
    }

    fn changed_since(&self, query: &str, since: &str) -> Result<Vec<Issue>, String> {
        let (o, n) = self.repo()?;
        let q = format!("repo:{o}/{n} is:issue {} updated:>={since}", without_state(query));
        self.search_raw(&q, 3)
    }

    fn updated(&self, refs: &[String], since: &str) -> Result<Vec<Issue>, String> {
        let (o, n) = self.repo()?;
        let q = format!("repo:{o}/{n} is:issue updated:>={since}");
        Ok(self
            .search_raw(&q, 3)?
            .into_iter()
            .filter(|i| refs.iter().any(|r| r.trim_start_matches('#') == i.reference))
            .collect())
    }

    fn states(&self) -> Result<Vec<String>, String> {
        let (o, n) = self.repo()?;
        let v = self.ok("GET", &format!("/repos/{}/{}/labels", enc(o), enc(n)), &[("per_page", "100")], None)?;
        let mut out = vec!["close".to_string(), "open".to_string()];
        let mut labels: Vec<String> = v
            .as_array()
            .map(|a| a.iter().filter_map(|l| l["name"].as_str()).map(|l| format!("label:{l}")).collect())
            .unwrap_or_default();
        for want in ["label:in-progress", "label:in-review"] {
            if !labels.iter().any(|l| l == want) {
                labels.push(want.to_string());
            }
        }
        labels.sort();
        out.extend(labels);
        Ok(out)
    }

    fn set_state(&self, reference: &str, state: &str) -> Result<(), String> {
        let path = self.issue_path(reference)?;
        match state.trim() {
            "close" | "closed" => {
                self.ok("PATCH", &path, &[], Some(&json!({ "state": "closed", "state_reason": "completed" })))?;
            }
            "open" | "reopen" => {
                self.ok("PATCH", &path, &[], Some(&json!({ "state": "open" })))?;
            }
            s => {
                let Some(label) = s.strip_prefix("label:").map(str::trim).filter(|l| !l.is_empty()) else {
                    return Err(format!("GitHub has no state “{s}”: use close, open or label:<name>."));
                };
                // GitHub makes the label if the repository has none by that name.
                self.ok("POST", &format!("{path}/labels"), &[], Some(&json!({ "labels": [label] })))?;
                for other in self.mapped_labels.iter().filter(|l| l.as_str() != label) {
                    // Not on the issue is fine: that is the point.
                    self.call("DELETE", &format!("{path}/labels/{}", enc(other)), &[], None)?;
                }
            }
        }
        Ok(())
    }

    fn comment(&self, reference: &str, markdown: &str) -> Result<(), String> {
        let path = self.issue_path(reference)?;
        self.ok("POST", &format!("{path}/comments"), &[], Some(&json!({ "body": markdown })))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polls_see_open_and_closed() {
        assert_eq!(without_state("label:agent-ready is:open assignee:@me"), "label:agent-ready assignee:@me");
        assert!(says_state("is:closed bug"));
        assert!(!says_state("label:bug"));
    }

    #[test]
    fn reads_an_issue() {
        let v = json!({
            "number": 142, "html_url": "https://github.com/a/b/issues/142", "title": "Export",
            "body": null, "state": "closed", "updated_at": "2026-12-03T09:10:00Z"
        });
        let i = issue(&v);
        assert_eq!(i.reference, "142");
        assert!(i.closed);
        assert_eq!(i.body, "");
    }
}
