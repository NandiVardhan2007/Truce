//! Finds API routes in lines of code, by looking for calls such as
//! `app.post("/login")` and `fetch("/login")`.
//!
//! This is a hint, not a parser: it sees one line at a time, so routes that are
//! built up in variables or split over lines are missed.

use serde_json::Value;
use truce_core::{Target, contract};

const CODE: [&str; 17] = [
    "js", "jsx", "mjs", "cjs", "ts", "tsx", "vue", "svelte", "py", "rs", "go", "java", "kt", "rb",
    "php", "cs", "dart",
];
/// Calls that take a route without saying its method on the same line.
const ANY_METHOD: [&str; 7] = [
    "fetch",
    "axios",
    "route",
    "request",
    "requestmapping",
    "handlefunc",
    "handle",
];
const METHODS: [&str; 7] = ["get", "put", "post", "delete", "patch", "options", "head"];

#[derive(Debug, PartialEq, Eq)]
pub struct Route {
    /// Lower case, or `None` if the line doesn't show it.
    pub method: Option<String>,
    /// As written in the code.
    pub path: String,
    segments: Vec<String>,
}

pub fn is_code(file: &str) -> bool {
    file.rsplit_once('.')
        .is_some_and(|(_, extension)| CODE.contains(&extension.to_ascii_lowercase().as_str()))
}

/// The routes in one line of code.
pub fn find(line: &str) -> Vec<Route> {
    let trimmed = line.trim_start();
    let comment = ["//", "/*", "*", "# "]
        .iter()
        .any(|c| trimmed.starts_with(c));
    if comment {
        return vec![];
    }
    let mut routes = Vec::new();
    let mut rest = line;
    let mut before = String::new();
    while let Some(start) = rest.find(['"', '\'', '`']) {
        let quote = rest.as_bytes()[start] as char;
        before.push_str(&rest[..start]);
        let inside = &rest[start + 1..];
        let Some(end) = inside.find(quote) else {
            break;
        };
        let after = &inside[end + 1..];
        if let Some(method) = called_method(&before) {
            routes.extend(route(method, &inside[..end], after));
        }
        before.clear();
        rest = after;
    }
    routes
}

/// If `before` ends in a call that takes a route, returns its method, which is
/// itself `None` when the call doesn't say.
fn called_method(before: &str) -> Option<Option<String>> {
    // Python's f-strings put a letter before the quote.
    let before = before.strip_suffix('f').unwrap_or(before);
    let mut call = before.trim_end().strip_suffix('(')?.trim_end();
    // TypeScript type arguments: `axios.get<User>(`.
    if call.ends_with('>') {
        call = &call[..call.find('<')?];
    }
    let name = call
        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
        .next()?
        .to_ascii_lowercase();
    if ANY_METHOD.contains(&name.as_str()) {
        return Some(None);
    }
    // Spring: `@PostMapping("/login")`.
    let name = name.strip_suffix("mapping").unwrap_or(&name);
    METHODS.contains(&name).then(|| Some(name.to_owned()))
}

fn route(method: Option<String>, literal: &str, after: &str) -> Option<Route> {
    // Go: `HandleFunc("POST /login", ...)`.
    let (method, url) = match literal.split_once(' ') {
        Some((verb, path)) if METHODS.contains(&verb.to_ascii_lowercase().as_str()) => {
            (Some(verb.to_ascii_lowercase()), path)
        }
        _ => (method, literal),
    };
    let path = without_host(url)?;
    let path = path.split(['?', '#']).next()?;
    let mut segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(segment)
        .collect();
    // `"/users/" + id`
    if path.ends_with('/') && after.trim_start().starts_with('+') {
        segments.push("{}".into());
    }
    let is_path = path.starts_with('/') && !path.contains(char::is_whitespace);
    (is_path && !segments.is_empty()).then(|| Route {
        method,
        path: path.to_owned(),
        segments,
    })
}

/// Strips `${API}` or a local address. Other hosts are other people's APIs.
fn without_host(url: &str) -> Option<&str> {
    if url.starts_with('/') {
        return Some(url);
    }
    if let Some(rest) = url.strip_prefix("${").or(url.strip_prefix('{')) {
        return rest.split_once('}').map(|(_, path)| path);
    }
    let host_and_path = url.strip_prefix("http://")?;
    let slash = host_and_path.find('/')?;
    let host = host_and_path[..slash].split(':').next()?;
    ["localhost", "127.0.0.1"]
        .contains(&host)
        .then(|| &host_and_path[slash..])
}

/// Turns every style of parameter (`{id}`, `:id`, `<int:id>`, `${id}`) into `{}`.
fn segment(text: &str) -> String {
    if text.starts_with([':', '<', '*']) || text.contains('{') {
        "{}".into()
    } else {
        text.to_owned()
    }
}

/// What is wrong with a route, or `None` if the contract has it.
pub fn problem(route: &Route, contract: &Value) -> Option<String> {
    let mut methods = Vec::new();
    for target in contract::targets(contract) {
        let Target::Operation { method, path } = target else {
            continue;
        };
        let agreed: Vec<_> = path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(segment)
            .collect();
        if same_route(&route.segments, &agreed) {
            if route.method.as_ref().is_none_or(|m| *m == method) {
                return None;
            }
            methods.push(method.to_uppercase());
        }
    }
    let path = &route.path;
    let name = match &route.method {
        Some(method) => format!("{} {path}", method.to_uppercase()),
        None => path.clone(),
    };
    Some(if methods.is_empty() {
        format!("{name} isn't in the contract")
    } else {
        methods.sort_unstable();
        format!(
            "{name} isn't in the contract, which has only {} there",
            methods.join(", ")
        )
    })
}

/// Compares from the end, because one side may leave out a prefix such as
/// `/api` that a router or a base URL adds.
fn same_route(code: &[String], agreed: &[String]) -> bool {
    let shared = code.len().min(agreed.len());
    let (code_end, agreed_end) = (
        &code[code.len() - shared..],
        &agreed[agreed.len() - shared..],
    );
    // Without this, `/signin` would match the end of `/todos/{id}`.
    let aligned = code.len() == agreed.len() || code_end.first() == agreed_end.first();
    // A literal in code may be a value for a parameter: `/todos/42`.
    let mut pairs = code_end.iter().zip(agreed_end);
    shared > 0 && aligned && pairs.all(|(code, agreed)| agreed == "{}" || code == agreed)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn finds_routes_in_common_frameworks() {
        for (line, method, path) in [
            (r#"app.post("/login", handler)"#, "post", "/login"),
            ("  router.get('/todos/:id', show);", "get", "/todos/:id"),
            (r#"@app.get("/todos/{id}")"#, "get", "/todos/{id}"),
            (r#"@app.route("/login", methods=["POST"])"#, "", "/login"),
            (r#".route("/login", post(login))"#, "", "/login"),
            (r#"#[get("/login")]"#, "get", "/login"),
            (r#"@PostMapping("/login")"#, "post", "/login"),
            (r#"mux.HandleFunc("POST /login", login)"#, "post", "/login"),
            (r#"r.GET("/login", login)"#, "get", "/login"),
            (r#"await fetch("/login", { method: "POST" })"#, "", "/login"),
            ("fetch(`${API}/todos/${id}`)", "", "/todos/${id}"),
            ("axios.get<User>('/me')", "get", "/me"),
            (r#"requests.get(f"{BASE}/me")"#, "get", "/me"),
            (r#"fetch("http://localhost:3000/me?x=1")"#, "", "/me"),
        ] {
            let found = find(line);
            assert_eq!(found.len(), 1, "{line}");
            assert_eq!(found[0].method.as_deref().unwrap_or(""), method, "{line}");
            assert_eq!(found[0].path, path, "{line}");
        }
    }

    #[test]
    fn ignores_everything_else() {
        for line in [
            r#"// app.post("/login")"#,
            r#"const path = "/login";"#,
            r#"fetch("https://api.example.com/login")"#,
            r#"app.get("/", home)"#,
            r#"map.get("key")"#,
            r#"open("/etc/hosts")"#,
            r#"app.get("/unclosed"#,
            r#"é.get("é")"#,
            "it's",
            "",
        ] {
            assert_eq!(find(line), [], "{line}");
        }
    }

    #[test]
    fn compares_routes_with_the_contract() {
        let operation = json!({ "responses": { "200": { "description": "x" } } });
        let contract = json!({ "paths": {
            "/login": { "post": operation },
            "/todos/{id}": { "get": operation, "delete": operation },
        } });
        let check = |line: &str| problem(&find(line)[0], &contract);
        for fine in [
            r#"app.post("/login")"#,
            r#"fetch("/login")"#,
            r#"fetch("/api/login")"#,
            r#"app.get("/todos/:todoId")"#,
            r#"axios.delete("/todos/" + id)"#,
            r#"axios.get("/todos/42")"#,
            r#"axios.get("/api/todos/42")"#,
            r#"todos.get("/:id")"#,
        ] {
            assert_eq!(check(fine), None, "{fine}");
        }
        assert_eq!(
            check(r#"app.post("/signin")"#).unwrap(),
            "POST /signin isn't in the contract"
        );
        let wrong_method = check(r#"app.post("/todos/:id")"#).unwrap();
        assert!(
            wrong_method.ends_with("only DELETE, GET there"),
            "{wrong_method}"
        );
        for unknown in ["/todos", "/signin", "/users/42", "/todos/42/done"] {
            let line = format!("app.get({unknown:?})");
            assert!(check(&line).is_some(), "{line}");
        }
    }
}
