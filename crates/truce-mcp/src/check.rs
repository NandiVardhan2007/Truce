//! The check before merging: local git changes against the room's claims and
//! contract.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Stdio,
};

use serde::Serialize;
use thiserror::Error;
use tokio::process::Command;
use truce_core::{contract, pattern};

use crate::{
    client::View,
    contract_file::{self, CONTRACT_FILE},
    project::CONFIG_FILE,
    routes,
};

/// New files larger than this are data or generated code, not routes to check.
const MAX_SCANNED_BYTES: u64 = 512 * 1024;
/// More than this would only flood the AI's context.
const MAX_REPORTED: usize = 100;

#[derive(Debug, Error)]
pub enum CheckError {
    #[error("can't run git: {0}")]
    NoGit(#[from] std::io::Error),
    #[error("git: {0}")]
    Git(String),
    #[error("`{0}` isn't a commit or branch in this repo")]
    UnknownBase(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Whether it is safe to merge: there may still be warnings.
    pub ok: bool,
    /// Errors first.
    pub conflicts: Vec<Conflict>,
    /// Conflicts left out because there were too many.
    pub omitted: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Conflict {
    pub severity: Severity,
    pub kind: Kind,
    pub file: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    ClaimedByOther,
    ContractInvalid,
    ContractDiffers,
    ContractMissing,
    ProposalWaiting,
    RouteNotInContract,
    Unclaimed,
}

/// Checks the project in `root`. Changes are counted from where the work left
/// `base`, by default the remote's main branch.
pub async fn check(root: &Path, base: Option<&str>, view: &View) -> Result<Report, CheckError> {
    let changes = Changes::find(root, base).await?;
    let mut conflicts = claim_conflicts(&changes.files, view);
    conflicts.extend(contract_conflicts(root, view));
    for (file, line, text) in changes.added_code().await? {
        for route in routes::find(&text) {
            if let Some(problem) = routes::problem(&route, &view.state.contract.doc) {
                conflicts.push(Conflict {
                    severity: Severity::Warning,
                    kind: Kind::RouteNotInContract,
                    file: Some(file.clone()),
                    detail: format!("line {line}: {problem}"),
                });
            }
        }
    }
    conflicts.extend(view.state.awaiting(view.you).map(|p| Conflict {
        severity: Severity::Warning,
        kind: Kind::ProposalWaiting,
        file: None,
        detail: format!(
            "proposal {} ({}) from {} is waiting for your answer",
            p.id,
            p.summary,
            view.state.name_of(p.from)
        ),
    }));
    Ok(report(conflicts))
}

/// Compares the project's contract file with the agreed contract.
fn contract_conflicts(root: &Path, view: &View) -> Vec<Conflict> {
    let agreed = &view.state.contract;
    let conflict = |severity, kind, detail| Conflict {
        severity,
        kind,
        file: Some(CONTRACT_FILE.into()),
        detail,
    };
    let local = match contract_file::load(root) {
        Ok(Some(doc)) => doc,
        Ok(None) if agreed.version == 0 => return vec![],
        Ok(None) => {
            return vec![conflict(
                Severity::Warning,
                Kind::ContractMissing,
                "there is no contract file; truce_contract_get with write_file creates it".into(),
            )];
        }
        Err(error) => {
            let detail = error.to_string();
            return vec![conflict(Severity::Error, Kind::ContractInvalid, detail)];
        }
    };
    let locally: BTreeSet<_> = contract::targets(&local).collect();
    contract::diff(&local, &agreed.doc)
        .into_iter()
        .map(|change| {
            let target = &change.target;
            let detail = if change.value.is_none() {
                format!("{target} is in your file but was never agreed; propose it or remove it")
            } else if locally.contains(target) {
                format!(
                    "{target} differs from version {} of the contract; propose your change, \
                     or call truce_contract_get with write_file",
                    agreed.version
                )
            } else {
                format!(
                    "{target} was agreed but is missing from your file; \
                     call truce_contract_get with write_file"
                )
            };
            conflict(Severity::Error, Kind::ContractDiffers, detail)
        })
        .collect()
}

fn report(mut conflicts: Vec<Conflict>) -> Report {
    conflicts.sort();
    conflicts.dedup();
    let ok = !conflicts.iter().any(|c| c.severity == Severity::Error);
    let omitted = conflicts.len().saturating_sub(MAX_REPORTED);
    conflicts.truncate(MAX_REPORTED);
    Report {
        ok,
        conflicts,
        omitted,
    }
}

fn claim_conflicts(files: &BTreeSet<String>, view: &View) -> Vec<Conflict> {
    let mut conflicts = Vec::new();
    for file in files {
        // Truce's own files are shared by everyone and never claimed.
        if [CONFIG_FILE, CONTRACT_FILE].contains(&file.as_str()) {
            continue;
        }
        let covering: Vec<_> = view
            .state
            .claims
            .values()
            .filter(|c| c.patterns.iter().any(|p| pattern::overlaps(p, file)))
            .collect();
        let theirs = covering.iter().filter(|c| c.member != view.you);
        conflicts.extend(theirs.map(|claim| Conflict {
            severity: Severity::Error,
            kind: Kind::ClaimedByOther,
            file: Some(file.clone()),
            detail: format!(
                "you changed this, but {} claimed it (claim {})",
                view.state.name_of(claim.member),
                claim.id
            ),
        }));
        if covering.is_empty() {
            conflicts.push(Conflict {
                severity: Severity::Warning,
                kind: Kind::Unclaimed,
                file: Some(file.clone()),
                detail: "you changed this without claiming it".into(),
            });
        }
    }
    conflicts
}

/// What differs from the base: committed, staged, unstaged or new. Paths are
/// relative to the repo root, as in claims.
struct Changes {
    top: PathBuf,
    /// `None` in a repo without commits.
    from: Option<String>,
    files: BTreeSet<String>,
    /// The files git has no earlier version of to compare with.
    new: BTreeSet<String>,
}

impl Changes {
    async fn find(dir: &Path, base: Option<&str>) -> Result<Self, CheckError> {
        let top = git(dir, &["rev-parse", "--show-toplevel"]).await?;
        let top = PathBuf::from(top.trim_end());
        let from = merge_base(&top, base).await?;
        let untracked = ["ls-files", "--others", "--exclude-standard", "-z"];
        let mut new = paths(&git(&top, &untracked).await?);
        let mut files = new.clone();
        match &from {
            Some(from) => {
                // Without rename detection, both the old and the new path count.
                let diff = ["diff", "--name-only", "--no-renames", "-z", from, "--"];
                files.extend(paths(&git(&top, &diff).await?));
            }
            // Nothing is committed yet, so every tracked file is new.
            None => {
                new.extend(paths(&git(&top, &["ls-files", "-z"]).await?));
                files.clone_from(&new);
            }
        }
        Ok(Self {
            top,
            from,
            files,
            new,
        })
    }

    /// Every added line of code, as file, line number and text.
    async fn added_code(&self) -> Result<Vec<(String, usize, String)>, CheckError> {
        let mut added = Vec::new();
        for file in self.new.iter().filter(|f| routes::is_code(f)) {
            let path = self.top.join(file);
            // Not `metadata`, which would follow a link out of the repo.
            let small = std::fs::symlink_metadata(&path)
                .is_ok_and(|m| m.is_file() && m.len() <= MAX_SCANNED_BYTES);
            if small && let Ok(bytes) = std::fs::read(&path) {
                let text = String::from_utf8_lossy(&bytes);
                added.extend(
                    (1..)
                        .zip(text.lines())
                        .map(|(n, l)| (file.clone(), n, l.into())),
                );
            }
        }
        if let Some(from) = &self.from {
            // Fixed options, so the user's git settings can't change the format.
            let diff = [
                "-c",
                "core.quotepath=off",
                "diff",
                "--unified=0",
                "--no-renames",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                from,
                "--",
            ];
            let diff = git(&self.top, &diff).await?;
            added.extend(added_lines(&diff).filter(|(file, ..)| routes::is_code(file)));
        }
        Ok(added)
    }
}

fn paths(list: &str) -> BTreeSet<String> {
    let paths = list.split('\0').filter(|f| !f.is_empty());
    paths.map(str::to_owned).collect()
}

/// The added lines in a diff without context lines.
fn added_lines(diff: &str) -> impl Iterator<Item = (String, usize, String)> {
    let mut file = String::new();
    let mut next = 0;
    // Lines the current hunk still has to give. Counting them tells an added
    // line that looks like a header (`++ b/x`) from a real one.
    let (mut removed, mut added) = (0, 0);
    diff.lines().filter_map(move |line| {
        if removed > 0 && line.starts_with('-') {
            removed -= 1;
        } else if added > 0
            && let Some(text) = line.strip_prefix('+')
        {
            added -= 1;
            next += 1;
            return Some((file.clone(), next - 1, text.to_owned()));
        } else if let Some(path) = line.strip_prefix("+++ ") {
            // Git ends the name with a tab if it has spaces.
            let path = path.trim_end_matches('\t').trim_matches('"');
            file = path.strip_prefix("b/").unwrap_or(path).to_owned();
        } else if let Some((old, new)) = hunk(line) {
            (removed, next, added) = (old.1, new.0, new.1);
        }
        None
    })
}

/// Reads `@@ -1,2 +3,4 @@` as `((1, 2), (3, 4))`.
fn hunk(line: &str) -> Option<((usize, usize), (usize, usize))> {
    let mut parts = line.strip_prefix("@@ ")?.split(' ');
    let mut range = |sign| {
        let text = parts.next()?.strip_prefix(sign)?;
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    Some((range('-')?, range('+')?))
}

/// Where this work left `base`, or `None` in a repo without commits.
async fn merge_base(top: &Path, base: Option<&str>) -> Result<Option<String>, CheckError> {
    let Some(head) = commit(top, "HEAD").await else {
        return Ok(None);
    };
    let base = match base {
        Some(name) => match commit(top, name).await {
            Some(id) => id,
            None => return Err(CheckError::UnknownBase(name.to_owned())),
        },
        None => {
            let mut found = None;
            for name in [
                "origin/HEAD",
                "origin/main",
                "origin/master",
                "main",
                "master",
            ] {
                found = commit(top, name).await;
                if found.is_some() {
                    break;
                }
            }
            found.unwrap_or_else(|| head.clone())
        }
    };
    let from = git(top, &["merge-base", &base, &head]).await?;
    Ok(Some(from.trim_end().to_owned()))
}

async fn commit(top: &Path, name: &str) -> Option<String> {
    let name = format!("{name}^{{commit}}");
    // `--end-of-options` keeps a name like `--output=x` from being an option.
    let args = [
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        &name,
    ];
    let id = git(top, &args).await.ok()?;
    Some(id.trim_end().to_owned())
}

/// A program that doesn't open a console window when the desktop app runs it.
pub fn background(program: &str) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = Command::new(program);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    command
}

/// Runs git in `dir` and returns what it prints.
pub async fn git(dir: &Path, args: &[&str]) -> Result<String, CheckError> {
    let output = background("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        // Never let git read the MCP messages on our stdin.
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(CheckError::Git(error.trim().to_owned()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use truce_core::{Event, EventKind, RoomState};

    use super::*;

    async fn run(dir: &Path, args: &[&str]) {
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let args = [&identity[..], args].concat();
        git(dir, &args).await.unwrap();
    }

    fn write(dir: &Path, file: &str) {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, file).unwrap();
    }

    async fn changed(dir: &Path, base: Option<&str>) -> Vec<String> {
        let changes = Changes::find(dir, base).await.unwrap();
        changes.files.into_iter().collect()
    }

    #[tokio::test]
    async fn finds_every_kind_of_change_since_the_base() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        run(dir, &["init", "-q", "-b", "main"]).await;
        for file in ["old.rs", "same.rs", "edit.rs", ".gitignore"] {
            write(dir, file);
        }
        std::fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
        assert_eq!(changed(dir, None).await.len(), 4, "before any commit");
        run(dir, &["add", "."]).await;
        assert_eq!(changed(dir, None).await.len(), 4, "staged, no commit");
        run(dir, &["commit", "-qm", "one"]).await;
        assert!(changed(dir, None).await.is_empty());

        run(dir, &["switch", "-qc", "work"]).await;
        run(dir, &["mv", "old.rs", "new.rs"]).await;
        run(dir, &["commit", "-qm", "two"]).await;
        write(dir, "staged é.rs");
        run(dir, &["add", "."]).await;
        std::fs::write(dir.join("edit.rs"), "edited").unwrap();
        write(dir, "sub/untracked.rs");
        write(dir, "ignored/x.rs");
        let expected = [
            "edit.rs",
            "new.rs",
            "old.rs",
            "staged é.rs",
            "sub/untracked.rs",
        ];
        assert_eq!(changed(dir, None).await, expected);
        assert_eq!(changed(&dir.join("sub"), None).await, expected);
        assert_eq!(
            changed(dir, Some("HEAD")).await,
            ["edit.rs", "staged é.rs", "sub/untracked.rs"]
        );
        for bad in ["nope", "--output=x"] {
            let error = Changes::find(dir, Some(bad)).await.err().unwrap();
            assert!(matches!(error, CheckError::UnknownBase(_)), "{error}");
        }
    }

    #[tokio::test]
    async fn finds_only_added_lines_of_code() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        run(dir, &["init", "-q", "-b", "main"]).await;
        std::fs::write(dir.join("my app.ts"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(dir.join("notes.md"), "").unwrap();
        run(dir, &["add", "."]).await;
        run(dir, &["commit", "-qm", "one"]).await;
        // User settings that change how diffs look.
        run(dir, &["config", "diff.noprefix", "true"]).await;
        run(dir, &["config", "color.ui", "always"]).await;

        let edited = "one\n2\n++ b/fake.ts\nthree\nfour";
        std::fs::write(dir.join("my app.ts"), edited).unwrap();
        std::fs::write(dir.join("notes.md"), "not code\n").unwrap();
        std::fs::write(dir.join("é.py"), "new\n").unwrap();
        let changes = Changes::find(dir, None).await.unwrap();
        let added = changes.added_code().await.unwrap();
        let line = |file: &str, n, text: &str| (file.to_owned(), n, text.to_owned());
        assert_eq!(
            added,
            [
                line("é.py", 1, "new"),
                line("my app.ts", 2, "2"),
                line("my app.ts", 3, "++ b/fake.ts"),
                line("my app.ts", 5, "four"),
            ]
        );
    }

    #[test]
    fn compares_changes_with_claims() {
        let mut state = RoomState::new();
        let joined = |name: &str| EventKind::MemberJoined {
            name: name.into(),
            tool: "claude".into(),
        };
        let claimed = |pattern: &str| EventKind::Claimed {
            patterns: vec![pattern.into()],
            note: None,
        };
        let events = [
            (1, joined("frontend")),
            (2, joined("backend")),
            (1, claimed("web")),
            (2, claimed("api")),
        ];
        for (seq, (actor, kind)) in (1..).zip(events) {
            let event = Event {
                seq,
                at_ms: 0,
                actor,
                kind,
            };
            state.apply(&event).unwrap();
        }
        let view = View {
            room: "todo".into(),
            you: 1,
            state,
            online: vec![],
        };
        let check = |files: &[&str]| {
            let files = files.iter().map(|f| f.to_string()).collect();
            report(claim_conflicts(&files, &view))
        };

        assert_eq!(
            check(&["web/app.ts", "truce.toml", CONTRACT_FILE]).conflicts,
            []
        );
        let mixed = check(&["README.md", "api/login.rs", "web/app.ts"]);
        assert!(!mixed.ok);
        let kinds: Vec<_> = mixed.conflicts.iter().map(|c| c.kind).collect();
        assert_eq!(kinds, [Kind::ClaimedByOther, Kind::Unclaimed]);
        assert!(mixed.conflicts[0].detail.contains("backend"));
        assert!(check(&["README.md"]).ok, "warnings don't block");

        let many: Vec<String> = (0..MAX_REPORTED + 5).map(|n| format!("{n}.rs")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let many = check(&many);
        assert_eq!((many.conflicts.len(), many.omitted), (MAX_REPORTED, 5));
    }
}
