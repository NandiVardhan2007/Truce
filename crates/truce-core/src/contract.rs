//! The shared API contract: an OpenAPI 3 document that changes one operation
//! or schema at a time, so unrelated proposals don't get in each other's way.

use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{RoomError, error::invalid};

const MAX_CONTRACT_BYTES: usize = 128 * 1024;
const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Contract {
    /// 0 until the first change is accepted.
    pub version: u64,
    pub doc: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub target: Target,
    /// The full new operation or schema, or `None` to remove it.
    pub value: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Operation { method: String, path: String },
    Schema { name: String },
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Operation { method, path } => write!(f, "{} {path}", method.to_uppercase()),
            Self::Schema { name } => write!(f, "schema {name}"),
        }
    }
}

impl Contract {
    pub fn empty(title: &str) -> Self {
        Self {
            version: 0,
            doc: json!({
                "openapi": "3.1.0",
                "info": { "title": title, "version": "0.1.0" },
                "paths": {},
            }),
        }
    }
}

/// Checks that a document is a contract Truce can share in full. Anything it
/// could not send as a [`Change`] is refused here rather than silently dropped.
pub fn validate(doc: &Value) -> Result<(), RoomError> {
    if doc.to_string().len() > MAX_CONTRACT_BYTES {
        return invalid(format!("contract is over {MAX_CONTRACT_BYTES} bytes"));
    }
    if !doc["openapi"].as_str().is_some_and(|v| v.starts_with("3.")) {
        return invalid("`openapi` must be a version 3 string, such as \"3.1.0\"");
    }
    let root = object(doc, "contract")?;
    allow_keys(
        root,
        "contract",
        &["openapi", "info", "servers", "tags", "paths", "components"],
    )?;
    if !doc["info"]["title"].is_string() || !doc["info"]["version"].is_string() {
        return invalid("`info` needs a `title` and a `version`");
    }

    let mut shapes = HashSet::new();
    for (path, item) in object(&doc["paths"], "`paths`")? {
        // Paths are printed in terminals, so no escape codes.
        if !path.starts_with('/') || path.chars().any(char::is_control) {
            return invalid(format!(
                "path {path:?} must start with `/` and be plain text"
            ));
        }
        // `/users/{id}` and `/users/{userId}` are the same route.
        let shape: Vec<&str> = path
            .split('/')
            .map(|s| if s.starts_with('{') { "{}" } else { s })
            .collect();
        if !shapes.insert(shape) {
            return invalid(format!(
                "path `{path}` differs from another path only in its parameter names"
            ));
        }
        let item = object(item, path)?;
        allow_keys(item, path, &METHODS)?;
        for (method, operation) in item {
            let responses = operation["responses"].as_object();
            if responses.is_none_or(Map::is_empty) {
                return invalid(format!(
                    "{} {path} needs at least one entry in `responses`",
                    method.to_uppercase()
                ));
            }
        }
    }

    if let Some(components) = root.get("components") {
        allow_keys(
            object(components, "`components`")?,
            "components",
            &["schemas"],
        )?;
        if let Some(schemas) = components.get("schemas") {
            for (name, schema) in object(schemas, "`schemas`")? {
                if !schema.is_object() && !schema.is_boolean() {
                    return invalid(format!("schema `{name}` must be an object"));
                }
            }
        }
    }
    check_refs(doc, doc)
}

fn object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>, RoomError> {
    match value.as_object() {
        Some(map) => Ok(map),
        None => invalid(format!("{what} must be an object")),
    }
}

fn allow_keys(map: &Map<String, Value>, place: &str, allowed: &[&str]) -> Result<(), RoomError> {
    match map.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(key) => invalid(format!(
            "`{key}` in {place} is not supported; use only: {}",
            allowed.join(", ")
        )),
        None => Ok(()),
    }
}

/// Every `$ref` must point to something inside this document.
fn check_refs(node: &Value, doc: &Value) -> Result<(), RoomError> {
    match node {
        Value::Object(map) => {
            if let Some(Value::String(target)) = map.get("$ref") {
                let found = target.strip_prefix('#').and_then(|p| doc.pointer(p));
                if found.is_none() {
                    return invalid(format!(
                        "`$ref: {target}` points to nothing in the contract"
                    ));
                }
            }
            map.values().try_for_each(|v| check_refs(v, doc))
        }
        Value::Array(items) => items.iter().try_for_each(|v| check_refs(v, doc)),
        _ => Ok(()),
    }
}

/// Puts targets in their normal form and refuses duplicates.
pub fn normalize(changes: Vec<Change>) -> Result<Vec<Change>, RoomError> {
    let mut seen = BTreeSet::new();
    let mut normalized = Vec::with_capacity(changes.len());
    for mut change in changes {
        match &mut change.target {
            Target::Operation { method, .. } => {
                *method = method.to_ascii_lowercase();
                if !METHODS.contains(&method.as_str()) {
                    return invalid(format!("`{method}` is not an HTTP method"));
                }
            }
            Target::Schema { name } => {
                let valid = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
                if name.is_empty() || !name.chars().all(valid) {
                    return invalid(format!("`{name}` is not a valid schema name"));
                }
            }
        }
        if !seen.insert(change.target.clone()) {
            return invalid(format!("{} is changed twice", change.target));
        }
        normalized.push(change);
    }
    Ok(normalized)
}

/// Returns `doc` with the changes made. The result still needs [`validate`].
pub fn apply(doc: &Value, changes: &[Change]) -> Value {
    let mut doc = doc.clone();
    for Change { target, value } in changes {
        match (target, value) {
            (Target::Operation { method, path }, Some(value)) => {
                doc["paths"][path][method] = value.clone();
            }
            (Target::Schema { name }, Some(value)) => {
                doc["components"]["schemas"][name] = value.clone();
            }
            (Target::Operation { method, path }, None) => {
                if let Some(paths) = doc["paths"].as_object_mut()
                    && let Some(Value::Object(item)) = paths.get_mut(path)
                {
                    item.remove(method);
                    if item.is_empty() {
                        paths.remove(path);
                    }
                }
            }
            (Target::Schema { name }, None) => {
                if let Some(Value::Object(schemas)) = doc.pointer_mut("/components/schemas") {
                    schemas.remove(name);
                }
            }
        }
    }
    doc
}

/// The changes that turn `old` into `new`. Both must have passed [`validate`].
/// `info`, `servers` and `tags` are descriptive, so they are not compared.
pub fn diff(old: &Value, new: &Value) -> Vec<Change> {
    let targets: BTreeSet<Target> = targets(old).chain(targets(new)).collect();
    targets
        .into_iter()
        .filter_map(|target| {
            let value = get(new, &target);
            (get(old, &target) != value).then(|| Change {
                value: value.cloned(),
                target,
            })
        })
        .collect()
}

fn get<'a>(doc: &'a Value, target: &Target) -> Option<&'a Value> {
    match target {
        Target::Operation { method, path } => doc["paths"].get(path)?.get(method),
        Target::Schema { name } => doc["components"]["schemas"].get(name),
    }
}

/// Every operation and schema in a validated document.
pub fn targets(doc: &Value) -> impl Iterator<Item = Target> {
    let entries = |v: &Value| v.as_object().cloned().unwrap_or_default().into_iter();
    let operations = entries(&doc["paths"]).flat_map(move |(path, item)| {
        entries(&item).map(move |(method, _)| Target::Operation {
            method,
            path: path.clone(),
        })
    });
    let schemas = entries(&doc["components"]["schemas"]).map(|(name, _)| Target::Schema { name });
    operations.chain(schemas)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(response: &str) -> Value {
        json!({ "responses": { "200": { "description": response } } })
    }

    fn operation(method: &str, path: &str, value: Option<Value>) -> Change {
        Change {
            target: Target::Operation {
                method: method.into(),
                path: path.into(),
            },
            value,
        }
    }

    fn schema(name: &str, value: Option<Value>) -> Change {
        Change {
            target: Target::Schema { name: name.into() },
            value,
        }
    }

    #[test]
    fn diff_finds_added_changed_and_removed_parts() {
        let empty = Contract::empty("todo").doc;
        let old = apply(
            &empty,
            &[
                operation("get", "/todos", Some(login("list"))),
                operation("post", "/login", Some(login("token"))),
                schema("User", Some(json!({ "type": "object" }))),
            ],
        );
        let changes = vec![
            operation("get", "/me", Some(login("user"))),
            operation("get", "/todos", None),
            operation("post", "/login", Some(login("userId"))),
            schema("User", None),
        ];
        let new = apply(&old, &changes);
        validate(&old).unwrap();
        validate(&new).unwrap();
        assert_eq!(diff(&old, &new), changes);
        assert_eq!(diff(&new, &new), vec![]);
        assert_eq!(apply(&old, &diff(&old, &new)), new);
        assert!(new["paths"].get("/todos").is_none(), "no empty path left");
    }

    #[test]
    fn diff_ignores_key_order_and_descriptive_parts() {
        let a =
            json!({ "info": { "title": "a" }, "paths": { "/x": { "get": { "a": 1, "b": 2 } } } });
        let b =
            json!({ "info": { "title": "b" }, "paths": { "/x": { "get": { "b": 2, "a": 1 } } } });
        assert_eq!(diff(&a, &b), vec![]);
    }

    #[test]
    fn validate_refuses_broken_contracts() {
        let empty = Contract::empty("todo").doc;
        validate(&empty).unwrap();
        let with = |changes: &[Change]| apply(&empty, changes);
        let mut swagger = empty.clone();
        swagger["openapi"] = json!("2.0");
        let mut security = empty.clone();
        security["security"] = json!([]);
        let dangling = json!({ "$ref": "#/components/schemas/Nope" });
        let external = json!({ "$ref": "https://example.com/x.json" });
        for (doc, reason) in [
            (json!(null), "openapi"),
            (json!([]), "openapi"),
            (swagger, "openapi"),
            (security, "`security`"),
            (
                with(&[operation("get", "todos", Some(login("x")))]),
                "start with",
            ),
            (
                with(&[operation("get", "/x\u{1b}[2J", Some(login("x")))]),
                "plain text",
            ),
            (
                with(&[operation("get", "/x", Some(json!({})))]),
                "responses",
            ),
            (
                with(&[operation("get", "/x", Some(json!("text")))]),
                "responses",
            ),
            (
                with(&[operation("parameters", "/x", Some(login("x")))]),
                "`parameters`",
            ),
            (with(&[schema("A", Some(json!(1)))]), "must be an object"),
            (with(&[schema("A", Some(dangling))]), "points to nothing"),
            (with(&[schema("A", Some(external))]), "points to nothing"),
            (
                with(&[
                    operation("get", "/users/{id}", Some(login("x"))),
                    operation("get", "/users/{userId}", Some(login("x"))),
                ]),
                "parameter names",
            ),
            (
                with(&[schema(
                    "A",
                    Some(json!({ "description": "x".repeat(MAX_CONTRACT_BYTES) })),
                )]),
                "over",
            ),
        ] {
            let error = validate(&doc).unwrap_err().to_string();
            assert!(error.contains(reason), "expected {reason:?} in {error:?}");
        }
    }

    #[test]
    fn normalize_fixes_method_case_and_refuses_bad_targets() {
        let fixed = normalize(vec![operation("POST", "/login", None)]).unwrap();
        assert_eq!(fixed, vec![operation("post", "/login", None)]);
        for bad in [
            vec![operation("fetch", "/login", None)],
            vec![schema("a/b", None)],
            vec![schema("", None)],
            vec![operation("POST", "/x", None), operation("post", "/x", None)],
        ] {
            assert!(normalize(bad).is_err());
        }
    }
}
