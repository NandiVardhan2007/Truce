//! The check before merging: local git changes against the room.

use std::{collections::BTreeSet, path::Path, process::Stdio};

use serde::Serialize;
use thiserror::Error;
use tokio::process::Command;
use truce_core::pattern;

use crate::{client::View, project::CONFIG_FILE};

pub const CONTRACT_FILE: &str = "truce.contract.yaml";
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
    ProposalWaiting,
    Unclaimed,
}

/// Checks the repo that contains `dir`. Changes are counted from where the work
/// left `base`, by default the remote's main branch.
pub async fn check(dir: &Path, base: Option<&str>, view: &View) -> Result<Report, CheckError> {
    let files = changed_files(dir, base).await?;
    let mut conflicts = claim_conflicts(&files, view);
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

fn report(mut conflicts: Vec<Conflict>) -> Report {
    conflicts.sort();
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

/// Every file that differs from `base`: committed, staged, unstaged or new.
/// Paths are relative to the repo root, as in claims.
async fn changed_files(dir: &Path, base: Option<&str>) -> Result<BTreeSet<String>, CheckError> {
    let top = git(dir, &["rev-parse", "--show-toplevel"]).await?;
    let top = Path::new(top.trim_end());
    let mut lists = vec![git(top, &["ls-files", "--others", "--exclude-standard", "-z"]).await?];
    match merge_base(top, base).await? {
        Some(from) => {
            // Without rename detection, both the old and the new path count.
            let diff = ["diff", "--name-only", "--no-renames", "-z", &from, "--"];
            lists.push(git(top, &diff).await?);
        }
        // Nothing is committed yet, so every tracked file is new.
        None => lists.push(git(top, &["ls-files", "-z"]).await?),
    }
    let files = lists.iter().flat_map(|list| list.split('\0'));
    Ok(files.filter(|f| !f.is_empty()).map(str::to_owned).collect())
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

async fn git(dir: &Path, args: &[&str]) -> Result<String, CheckError> {
    let output = Command::new("git")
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
        let files = changed_files(dir, base).await.unwrap();
        files.into_iter().collect()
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
            let error = changed_files(dir, Some(bad)).await.unwrap_err();
            assert!(matches!(error, CheckError::UnknownBase(_)), "{error}");
        }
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
