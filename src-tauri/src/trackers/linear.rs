//! Linear, through its GraphQL API with a personal API key.
//!
//! A query is plain words matched against titles, with filters:
//! `assignee:me`, `label:<name>`, `team:<KEY>`, `state:"<name>"`,
//! `project:"<name>"`, `is:open`, `is:closed`.

use serde_json::{json, Map, Value};

use super::{tokens, Http, Issue, Tracker};

const API: &str = "https://api.linear.app/graphql";
const FIELDS: &str = "identifier title description url updatedAt state { name type }";

pub(super) struct Linear {
    http: Http,
    key: String,
}

impl Linear {
    pub fn new(key: String) -> Linear {
        Linear { http: Http::new("Linear"), key }
    }

    /// One GraphQL request: its data, and its errors' messages.
    fn raw(&self, query: &str, variables: Value) -> Result<(Value, Vec<String>), String> {
        let headers = [("Authorization", self.key.as_str()), ("Content-Type", "application/json")];
        let v = self.http.ok("POST", API, &headers, &[], Some(&json!({ "query": query, "variables": variables })))?;
        let errors = v["errors"]
            .as_array()
            .map(|a| a.iter().filter_map(|e| e["message"].as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        Ok((v["data"].clone(), errors))
    }

    fn gql(&self, query: &str, variables: Value) -> Result<Value, String> {
        let (data, errors) = self.raw(query, variables)?;
        match errors.first() {
            Some(e) => Err(format!("Linear: {e}")),
            None => Ok(data),
        }
    }

    fn list(&self, filter: Value) -> Result<Vec<Issue>, String> {
        let q = format!(
            "query($filter: IssueFilter) {{ issues(filter: $filter, first: 50, orderBy: updatedAt) {{ nodes {{ {FIELDS} }} }} }}"
        );
        let data = self.gql(&q, json!({ "filter": filter }))?;
        Ok(data["issues"]["nodes"].as_array().map(|a| a.iter().map(issue).collect()).unwrap_or_default())
    }

    /// The issue's own id, and its team's states, for a move.
    fn resolve(&self, reference: &str) -> Result<(String, Vec<(String, String)>), String> {
        let data = self.gql(
            "query($id: String!) { issue(id: $id) { id team { states(first: 100) { nodes { id name } } } } }",
            json!({ "id": reference }),
        )?;
        let id = data["issue"]["id"].as_str().ok_or_else(|| format!("Linear has no issue {reference}."))?;
        let states = data["issue"]["team"]["states"]["nodes"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| Some((s["id"].as_str()?.to_string(), s["name"].as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        Ok((id.to_string(), states))
    }
}

fn issue(v: &Value) -> Issue {
    let kind = v["state"]["type"].as_str().unwrap_or_default();
    Issue {
        provider: "linear".into(),
        reference: v["identifier"].as_str().unwrap_or_default().to_string(),
        url: v["url"].as_str().unwrap_or_default().to_string(),
        title: v["title"].as_str().unwrap_or_default().to_string(),
        body: v["description"].as_str().unwrap_or_default().to_string(),
        state: v["state"]["name"].as_str().unwrap_or_default().to_string(),
        closed: kind == "completed" || kind == "canceled",
        updated: v["updatedAt"].as_str().map(str::to_string),
    }
}

const CLOSED_TYPES: [&str; 2] = ["completed", "canceled"];

/// A query as an `IssueFilter`: every token a clause, all of them to match.
fn filter(query: &str, open_only: bool) -> Value {
    let (pairs, words) = tokens(query);
    let mut and: Vec<Value> = Vec::new();
    let mut says_state = false;
    for (k, v) in &pairs {
        match k.as_str() {
            "assignee" if v == "me" || v == "@me" => and.push(json!({ "assignee": { "isMe": { "eq": true } } })),
            "assignee" if v.contains('@') => and.push(json!({ "assignee": { "email": { "eq": v } } })),
            "assignee" => and.push(json!({ "assignee": { "displayName": { "eqIgnoreCase": v } } })),
            "label" => and.push(json!({ "labels": { "some": { "name": { "eqIgnoreCase": v } } } })),
            "team" => and.push(json!({ "team": { "key": { "eqIgnoreCase": v } } })),
            "project" => and.push(json!({ "project": { "name": { "eqIgnoreCase": v } } })),
            "state" | "status" => {
                says_state = true;
                and.push(json!({ "state": { "name": { "eqIgnoreCase": v } } }));
            }
            "is" if v == "open" => {
                says_state = true;
                and.push(json!({ "state": { "type": { "nin": CLOSED_TYPES } } }));
            }
            "is" if v == "closed" => {
                says_state = true;
                and.push(json!({ "state": { "type": { "in": CLOSED_TYPES } } }));
            }
            // Anything else reads as words.
            _ => and.push(json!({ "title": { "containsIgnoreCase": format!("{k}:{v}") } })),
        }
    }
    if !words.is_empty() {
        and.push(json!({ "or": [
            { "title": { "containsIgnoreCase": words } },
            { "description": { "containsIgnoreCase": words } },
        ] }));
    }
    if open_only && !says_state {
        and.push(json!({ "state": { "type": { "nin": CLOSED_TYPES } } }));
    }
    let mut f = Map::new();
    if !and.is_empty() {
        f.insert("and".into(), Value::Array(and));
    }
    Value::Object(f)
}

/// `ENG-412`: a ticket's identifier, typed to find that one ticket.
fn is_identifier(s: &str) -> bool {
    let Some((team, n)) = s.split_once('-') else { return false };
    !team.is_empty() && team.chars().all(|c| c.is_ascii_alphanumeric()) && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())
}

impl Tracker for Linear {
    fn whoami(&self) -> Result<String, String> {
        let data = self.gql("query { viewer { name email } }", json!({}))?;
        Ok(data["viewer"]["name"]
            .as_str()
            .or_else(|| data["viewer"]["email"].as_str())
            .unwrap_or("Linear")
            .to_string())
    }

    fn search(&self, query: &str, open_only: bool) -> Result<Vec<Issue>, String> {
        let q = query.trim();
        if is_identifier(q) {
            return Ok(self.get(&q.to_ascii_uppercase())?.into_iter().collect());
        }
        self.list(filter(q, open_only))
    }

    fn get(&self, reference: &str) -> Result<Option<Issue>, String> {
        Ok(self.get_many(&[reference.to_string()])?.pop().and_then(|(_, i)| i))
    }

    /// One request for up to 50 tickets, each under an alias of its own; one
    /// that is gone comes back null, beside an error naming it.
    fn get_many(&self, refs: &[String]) -> Result<Vec<(String, Option<Issue>)>, String> {
        let mut out = Vec::new();
        for chunk in refs.chunks(50) {
            let fields: String = chunk
                .iter()
                .enumerate()
                .map(|(i, _)| format!("i{i}: issue(id: $r{i}) {{ {FIELDS} }} "))
                .collect();
            let params: Vec<String> = (0..chunk.len()).map(|i| format!("$r{i}: String!")).collect();
            let q = format!("query({}) {{ {fields}}}", params.join(", "));
            let vars: Map<String, Value> =
                chunk.iter().enumerate().map(|(i, r)| (format!("r{i}"), Value::String(r.clone()))).collect();
            let (data, errors) = self.raw(&q, Value::Object(vars))?;
            if data.is_null() {
                return Err(format!("Linear: {}", errors.first().map(String::as_str).unwrap_or("no answer")));
            }
            for (i, r) in chunk.iter().enumerate() {
                let v = &data[format!("i{i}")];
                out.push((r.clone(), (!v.is_null()).then(|| issue(v))));
            }
        }
        Ok(out)
    }

    fn changed_since(&self, query: &str, since: &str) -> Result<Vec<Issue>, String> {
        let mut f = filter(query, false);
        let clause = json!({ "updatedAt": { "gte": since } });
        match f.get_mut("and").and_then(Value::as_array_mut) {
            Some(and) => and.push(clause),
            None => {
                f["and"] = json!([clause]);
            }
        }
        self.list(f)
    }

    fn states(&self) -> Result<Vec<String>, String> {
        let data = self.gql("query { workflowStates(first: 250) { nodes { name } } }", json!({}))?;
        let mut names: Vec<String> = data["workflowStates"]["nodes"]
            .as_array()
            .map(|a| a.iter().filter_map(|s| s["name"].as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        names.sort();
        names.dedup();
        Ok(names)
    }

    fn set_state(&self, reference: &str, state: &str) -> Result<(), String> {
        let (id, states) = self.resolve(reference)?;
        let target = states
            .iter()
            .find(|(_, name)| name.eq_ignore_ascii_case(state.trim()))
            .ok_or_else(|| format!("{reference}'s team has no state “{state}”. Pick another in Settings › Integrations."))?;
        let data = self.gql(
            "mutation($id: String!, $state: String!) { issueUpdate(id: $id, input: { stateId: $state }) { success } }",
            json!({ "id": id, "state": target.0 }),
        )?;
        if data["issueUpdate"]["success"].as_bool() != Some(true) {
            return Err(format!("Linear did not move {reference}."));
        }
        Ok(())
    }

    fn comment(&self, reference: &str, markdown: &str) -> Result<(), String> {
        let (id, _) = self.resolve(reference)?;
        let data = self.gql(
            "mutation($id: String!, $body: String!) { commentCreate(input: { issueId: $id, body: $body }) { success } }",
            json!({ "id": id, "body": markdown }),
        )?;
        if data["commentCreate"]["success"].as_bool() != Some(true) {
            return Err(format!("Linear did not take the comment on {reference}."));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_becomes_a_filter() {
        let f = filter(r#"assignee:me label:aditor flaky"#, true);
        let and = f["and"].as_array().unwrap();
        assert_eq!(and[0], json!({ "assignee": { "isMe": { "eq": true } } }));
        assert_eq!(and[1]["labels"]["some"]["name"]["eqIgnoreCase"], "aditor");
        assert_eq!(and[2]["or"][0]["title"]["containsIgnoreCase"], "flaky");
        assert_eq!(and[3]["state"]["type"]["nin"][0], "completed");
        // Saying the state leaves open-only out.
        let f = filter("is:closed", true);
        assert_eq!(f["and"].as_array().unwrap().len(), 1);
        assert_eq!(filter("", false), json!({}));
    }

    #[test]
    fn identifiers() {
        assert!(is_identifier("ENG-412"));
        assert!(!is_identifier("ENG-"));
        assert!(!is_identifier("flaky test"));
    }
}
