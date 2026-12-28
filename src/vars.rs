//! GitHub Actions variables and secrets of a repository or organization.

use crate::gh::{self, Scope};
use crate::i18n::tr;
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Clone, Serialize)]
pub struct Variable {
    pub name: String,
    pub value: String,
    pub updated: String,
    pub visibility: String,
}

#[derive(Clone, Serialize)]
pub struct Secret {
    pub name: String,
    pub updated: String,
    pub visibility: String,
}

pub fn valid_name(n: &str) -> bool {
    let up = n.to_ascii_uppercase();
    !n.is_empty()
        && !n.chars().next().unwrap().is_ascii_digit()
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !up.starts_with("GITHUB_")
}

fn paged(scope: &Scope, what: &str) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut page = 1;
    loop {
        let v = gh::get(&format!("{}/actions/{what}?per_page=30&page={page}", scope.api()))?;
        let arr = v[what].as_array().cloned().unwrap_or_default();
        let n = arr.len();
        out.extend(arr);
        let total = v["total_count"].as_u64().unwrap_or(0) as usize;
        if n < 30 || out.len() >= total || page > 50 {
            break;
        }
        page += 1;
    }
    Ok(out)
}

pub fn list_variables(scope: &Scope) -> Result<Vec<Variable>, String> {
    Ok(paged(scope, "variables")?
        .iter()
        .map(|v| Variable {
            name: v["name"].as_str().unwrap_or("").into(),
            value: v["value"].as_str().unwrap_or("").into(),
            updated: v["updated_at"].as_str().unwrap_or("").into(),
            visibility: v["visibility"].as_str().unwrap_or("").into(),
        })
        .collect())
}

pub fn list_secrets(scope: &Scope) -> Result<Vec<Secret>, String> {
    Ok(paged(scope, "secrets")?
        .iter()
        .map(|v| Secret {
            name: v["name"].as_str().unwrap_or("").into(),
            updated: v["updated_at"].as_str().unwrap_or("").into(),
            visibility: v["visibility"].as_str().unwrap_or("").into(),
        })
        .collect())
}

/// Creates or updates a variable. `old_name` is the name it had (empty for a new one).
pub fn set_variable(scope: &Scope, old_name: &str, name: &str, value: &str, visibility: &str) -> Result<(), String> {
    let name = name.trim();
    if !valid_name(name) {
        return Err(tr("vars.bad_name"));
    }
    let mut body = json!({ "name": name, "value": value });
    if scope.kind == "org" {
        body["visibility"] = json!(if visibility.is_empty() { "all" } else { visibility });
    }
    if old_name.is_empty() {
        gh::api("POST", &format!("{}/actions/variables", scope.api()), Some(&body))?;
    } else {
        gh::api("PATCH", &format!("{}/actions/variables/{old_name}", scope.api()), Some(&body))?;
    }
    Ok(())
}

pub fn delete_variable(scope: &Scope, name: &str) -> Result<(), String> {
    if !valid_name(name) {
        return Err(tr("common.bad_name"));
    }
    gh::api("DELETE", &format!("{}/actions/variables/{name}", scope.api()), None).map(|_| ())
}

pub fn set_secret(scope: &Scope, name: &str, value: &str, visibility: &str) -> Result<(), String> {
    let name = name.trim();
    if !valid_name(name) {
        return Err(tr("vars.bad_name"));
    }
    gh::set_secret(scope, name, value, visibility)
}

pub fn delete_secret(scope: &Scope, name: &str) -> Result<(), String> {
    if !valid_name(name) {
        return Err(tr("common.bad_name"));
    }
    gh::api("DELETE", &format!("{}/actions/secrets/{name}", scope.api()), None).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_names() {
        assert!(valid_name("LOCAL_RUNNER"));
        assert!(valid_name("a1"));
        assert!(!valid_name("1A"));
        assert!(!valid_name("GITHUB_TOKEN"));
        assert!(!valid_name("A-B"));
        assert!(!valid_name(""));
    }
}
