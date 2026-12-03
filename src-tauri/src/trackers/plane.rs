//! Plane, cloud or self-hosted, through its REST API with an API key.
//!
//! A ticket is `<PROJECT>-<sequence>`, as Plane shows it. A query is plain
//! words matched against titles, with `project:<IDENTIFIER>` and
//! `state:"<name>"` filters; without a project it looks in every project.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use serde_json::{json, Value};

use super::{comment_html, enc, epoch, html_text, tokens, Conn, Http, Issue, Tracker};

/// What a listing looks at in each project: its most recently updated issues.
const PER_PROJECT: &str = "100";
/// Projects a query without one looks in.
const MAX_PROJECTS: usize = 12;

/// A project's states: id -> (name, group).
type States = HashMap<String, (String, String)>;

#[derive(Clone)]
struct Project {
    id: String,
    identifier: String,
}

pub(super) struct Plane {
    http: Http,
    api: String,
    web: String,
    workspace: String,
    key: String,
    projects: RefCell<Option<Vec<Project>>>,
    /// Project id -> its states.
    states: RefCell<HashMap<String, States>>,
}

impl Plane {
    pub fn new(conn: &Conn, key: String) -> Result<Plane, String> {
        let site = conn.site.trim().trim_end_matches('/');
        let api = if site.is_empty() { "https://api.plane.so".to_string() } else { site.to_string() };
        let api = if api.starts_with("http://") || api.starts_with("https://") { api } else { format!("https://{api}") };
        let web = if api.contains("api.plane.so") { "https://app.plane.so".to_string() } else { api.clone() };
        let workspace = conn.workspace.trim().trim_matches('/').to_string();
        if workspace.is_empty() {
            return Err("Enter your Plane workspace's slug: the part after the host in its URL.".into());
        }
        Ok(Plane {
            http: Http::new("Plane"),
            api,
            web,
            workspace,
            key,
            projects: RefCell::new(None),
            states: RefCell::new(HashMap::new()),
        })
    }

    fn call(&self, method: &str, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<super::Answer, String> {
        let headers = [("X-API-Key", self.key.as_str()), ("Content-Type", "application/json")];
        self.http.send(method, &format!("{}/api/v1{path}", self.api), &headers, query, body)
    }

    fn ok(&self, method: &str, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<Value, String> {
        let a = self.call(method, path, query, body)?;
        if !a.found() {
            return Err(format!("Plane: {path} was not found. Check the workspace slug."));
        }
        Ok(a.body)
    }

    fn ws(&self) -> String {
        format!("/workspaces/{}", enc(&self.workspace))
    }

    fn projects(&self) -> Result<Vec<Project>, String> {
        if let Some(p) = self.projects.borrow().as_ref() {
            return Ok(p.clone());
        }
        let v = self.ok("GET", &format!("{}/projects/", self.ws()), &[("per_page", "100")], None)?;
        let list: Vec<Project> = results(&v)
            .iter()
            .filter_map(|p| {
                Some(Project { id: p["id"].as_str()?.to_string(), identifier: p["identifier"].as_str()?.to_string() })
            })
            .collect();
        *self.projects.borrow_mut() = Some(list.clone());
        Ok(list)
    }

    fn project_by_key(&self, key: &str) -> Result<Project, String> {
        self.projects()?
            .into_iter()
            .find(|p| p.identifier.eq_ignore_ascii_case(key))
            .ok_or_else(|| format!("Plane has no project {key} in {} that this key can see.", self.workspace))
    }

    fn states_of(&self, project: &str) -> Result<States, String> {
        if let Some(s) = self.states.borrow().get(project) {
            return Ok(s.clone());
        }
        let v = self.ok("GET", &format!("{}/projects/{}/states/", self.ws(), enc(project)), &[], None)?;
        let map: States = results(&v)
            .iter()
            .filter_map(|s| {
                Some((
                    s["id"].as_str()?.to_string(),
                    (s["name"].as_str()?.to_string(), s["group"].as_str().unwrap_or_default().to_string()),
                ))
            })
            .collect();
        self.states.borrow_mut().insert(project.to_string(), map.clone());
        Ok(map)
    }

    fn issue(&self, v: &Value, project: &Project) -> Issue {
        let (state, group) = match &v["state"] {
            Value::Object(s) => (
                s.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                s.get("group").and_then(Value::as_str).unwrap_or_default().to_string(),
            ),
            Value::String(id) => self
                .states_of(&project.id)
                .ok()
                .and_then(|m| m.get(id).cloned())
                .unwrap_or_default(),
            _ => Default::default(),
        };
        let reference = format!("{}-{}", project.identifier, v["sequence_id"].as_u64().unwrap_or(0));
        let body = match v["description_html"].as_str().filter(|h| !h.trim().is_empty()) {
            Some(h) => html_text(h),
            None => v["description_stripped"].as_str().unwrap_or_default().to_string(),
        };
        Issue {
            provider: "plane".into(),
            url: format!("{}/{}/browse/{reference}/", self.web, self.workspace),
            reference,
            title: v["name"].as_str().unwrap_or_default().to_string(),
            body,
            state,
            closed: group == "completed" || group == "cancelled",
            updated: v["updated_at"].as_str().map(str::to_string),
        }
    }

    /// A project's most recently updated issues.
    fn recent(&self, project: &Project) -> Result<Vec<Issue>, String> {
        let v = self.ok(
            "GET",
            &format!("{}/projects/{}/issues/", self.ws(), enc(&project.id)),
            &[("per_page", PER_PROJECT), ("order_by", "-updated_at"), ("expand", "state")],
            None,
        )?;
        Ok(results(&v).iter().map(|i| self.issue(i, project)).collect())
    }

    /// Issues in the query's projects -- or every project -- that match it.
    fn matching(&self, query: &str, open_only: bool) -> Result<Vec<Issue>, String> {
        let (pairs, words) = tokens(query);
        let mut projects = Vec::new();
        let mut state: Option<String> = None;
        for (k, v) in &pairs {
            match k.as_str() {
                "project" => projects.push(self.project_by_key(v)?),
                "state" | "status" => state = Some(v.to_ascii_lowercase()),
                _ => {}
            }
        }
        if projects.is_empty() {
            projects = self.projects()?.into_iter().take(MAX_PROJECTS).collect();
        }
        let words = words.to_ascii_lowercase();
        let mut out = Vec::new();
        for p in &projects {
            out.extend(self.recent(p)?.into_iter().filter(|i| {
                (words.is_empty() || i.title.to_ascii_lowercase().contains(&words) || i.reference.eq_ignore_ascii_case(&words))
                    && state.as_ref().is_none_or(|s| i.state.to_ascii_lowercase() == *s)
                    && !(open_only && state.is_none() && i.closed)
            }));
        }
        out.sort_by(|a, b| b.updated.cmp(&a.updated));
        Ok(out)
    }

    /// The issue behind `reference`: its id and its project.
    fn raw(&self, reference: &str) -> Result<Option<(Value, Project)>, String> {
        let (key, _) = reference.rsplit_once('-').ok_or_else(|| format!("{reference} is not a Plane issue id."))?;
        let project = self.project_by_key(key)?;
        let a = self.call("GET", &format!("{}/issues/{}/", self.ws(), enc(&reference.to_ascii_uppercase())), &[("expand", "state")], None)?;
        Ok(a.found().then_some((a.body, project)))
    }
}

/// A listing's items: Plane pages some answers and not others.
fn results(v: &Value) -> Vec<Value> {
    v.as_array().cloned().or_else(|| v["results"].as_array().cloned()).unwrap_or_default()
}

impl Tracker for Plane {
    fn whoami(&self) -> Result<String, String> {
        let v = self.ok("GET", "/users/me/", &[], None)?;
        // And the workspace is one this key can see.
        self.projects()?;
        Ok(v["display_name"].as_str().or_else(|| v["email"].as_str()).unwrap_or("Plane").to_string())
    }

    fn search(&self, query: &str, open_only: bool) -> Result<Vec<Issue>, String> {
        let q = query.trim();
        if q.rsplit_once('-').is_some_and(|(k, n)| !k.is_empty() && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) {
            if let Ok(Some(i)) = self.get(q) {
                return Ok(vec![i]);
            }
        }
        let mut found = self.matching(q, open_only)?;
        found.truncate(50);
        Ok(found)
    }

    fn get(&self, reference: &str) -> Result<Option<Issue>, String> {
        Ok(self.raw(reference)?.map(|(v, p)| self.issue(&v, &p)))
    }

    fn changed_since(&self, query: &str, since: &str) -> Result<Vec<Issue>, String> {
        let since = epoch(since);
        Ok(self
            .matching(query, false)?
            .into_iter()
            .filter(|i| match (since, i.updated.as_deref().and_then(epoch)) {
                (Some(s), Some(u)) => u >= s,
                _ => true,
            })
            .collect())
    }

    /// Each project's recent issues, not a request per ticket.
    fn updated(&self, refs: &[String], since: &str) -> Result<Vec<Issue>, String> {
        let since = epoch(since);
        let keys: BTreeSet<String> =
            refs.iter().filter_map(|r| r.rsplit_once('-').map(|(k, _)| k.to_ascii_uppercase())).collect();
        let mut out = Vec::new();
        for k in keys {
            let p = self.project_by_key(&k)?;
            out.extend(self.recent(&p)?.into_iter().filter(|i| {
                refs.iter().any(|r| r.eq_ignore_ascii_case(&i.reference))
                    && match (since, i.updated.as_deref().and_then(epoch)) {
                        (Some(s), Some(u)) => u >= s,
                        _ => true,
                    }
            }));
        }
        Ok(out)
    }

    fn states(&self) -> Result<Vec<String>, String> {
        let mut names = BTreeSet::new();
        for p in self.projects()?.iter().take(MAX_PROJECTS) {
            names.extend(self.states_of(&p.id)?.into_values().map(|(n, _)| n));
        }
        Ok(names.into_iter().collect())
    }

    fn set_state(&self, reference: &str, state: &str) -> Result<(), String> {
        let (v, project) = self.raw(reference)?.ok_or_else(|| format!("Plane has no issue {reference}."))?;
        let id = v["id"].as_str().ok_or("Plane gave no issue id.")?;
        let states = self.states_of(&project.id)?;
        let sid = states
            .iter()
            .find(|(_, (name, _))| name.eq_ignore_ascii_case(state.trim()))
            .map(|(id, _)| id.clone())
            .ok_or_else(|| format!("Project {} has no state “{state}”. Pick another in Settings › Integrations.", project.identifier))?;
        let path = format!("{}/projects/{}/issues/{}/", self.ws(), enc(&project.id), enc(id));
        self.ok("PATCH", &path, &[], Some(&json!({ "state": sid })))?;
        Ok(())
    }

    fn comment(&self, reference: &str, markdown: &str) -> Result<(), String> {
        let (v, project) = self.raw(reference)?.ok_or_else(|| format!("Plane has no issue {reference}."))?;
        let id = v["id"].as_str().ok_or("Plane gave no issue id.")?;
        let path = format!("{}/projects/{}/issues/{}/comments/", self.ws(), enc(&project.id), enc(id));
        self.ok("POST", &path, &[], Some(&json!({ "comment_html": comment_html(markdown) })))?;
        Ok(())
    }
}
