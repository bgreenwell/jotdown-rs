//! Read-only diagnostics: never use the initialization/migration helpers here.
use crate::{cli::DoctorFormat, helpers};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Output},
};

#[derive(Serialize)]
struct Finding {
    code: &'static str,
    severity: &'static str,
    path: PathBuf,
    message: String,
}

#[derive(Default, Serialize)]
struct Report {
    findings: Vec<Finding>,
    notes_checked: usize,
    /// Git inspection uses local tracking references; it never fetches.
    remote_state: &'static str,
}

impl Report {
    fn problem(&mut self, code: &'static str, path: &Path, message: impl Into<String>) {
        self.findings.push(Finding {
            code,
            severity: "problem",
            path: path.into(),
            message: message.into(),
        });
    }
    fn failed(&mut self, path: &Path) {
        self.findings.push(Finding {
            code: "inspection_failed",
            severity: "error",
            path: path.into(),
            message: "Could not inspect this path; check access permissions and file types.".into(),
        });
    }
}

pub fn command_doctor(format: DoctorFormat) -> i32 {
    let mut report = Report {
        remote_state: "not inspected",
        ..Report::default()
    };
    match helpers::resolve_jd_dir_root() {
        Ok(root) => {
            if inspect(&root, &mut report).is_err() {
                report.failed(&root);
            }
        }
        Err(_) => report.failed(Path::new("JD_DIR")),
    }
    let status = if report.findings.iter().any(|f| f.severity == "error") {
        2
    } else if report.findings.is_empty() {
        0
    } else {
        1
    };
    if format == DoctorFormat::Json {
        // This report contains only strings, paths, and integers.
        match serde_json::to_string_pretty(&report) {
            Ok(json) => println!("{json}"),
            Err(_) => return 2,
        }
    } else {
        for finding in &report.findings {
            println!(
                "{} [{}]: {} ({})",
                finding.severity,
                finding.code,
                finding.message,
                finding.path.display()
            );
        }
        println!(
            "Checked {} notes; {} problems. Git: {}.",
            report.notes_checked,
            report.findings.len(),
            report.remote_state
        );
    }
    status
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn inspect(root: &Path, report: &mut Report) -> Result<()> {
    if !root.exists() {
        report.problem(
            "missing_journal",
            root,
            "Journal does not exist; no files were created.",
        );
        return Ok(());
    }
    let config_path = root.join("config.toml");
    let config = read_optional(&config_path)?;
    let recipient = match config {
        Some(text) => match toml::from_str::<toml::Table>(&text) {
            Ok(table) => match table.get("recipient") {
                Some(toml::Value::String(key)) => {
                    if key.parse::<age::x25519::Recipient>().is_err() {
                        report.problem(
                            "invalid_recipient",
                            &config_path,
                            "Invalid encryption recipient.",
                        );
                    }
                    Some(key.clone())
                }
                Some(_) => {
                    report.problem(
                        "invalid_config",
                        &config_path,
                        "Recipient must be a string.",
                    );
                    None
                }
                None => None,
            },
            Err(_) => {
                report.problem(
                    "invalid_config",
                    &config_path,
                    "Configuration is not valid TOML.",
                );
                None
            }
        },
        None => None,
    };
    let identity_path = root.join("identity.txt");
    let identity = match read_optional(&identity_path)? {
        Some(text) => match text.parse::<age::x25519::Identity>() {
            Ok(key) => Some(key),
            Err(_) => {
                report.problem(
                    "invalid_identity",
                    &identity_path,
                    "Invalid encryption identity.",
                );
                None
            }
        },
        None => None,
    };
    match (&recipient, &identity) {
        (Some(recipient), Some(identity)) if *recipient != identity.to_public().to_string() => {
            report.problem(
                "key_mismatch",
                &config_path,
                "Recipient does not match the saved identity.",
            )
        }
        (Some(_), None) => report.problem(
            "missing_identity",
            &identity_path,
            "Encryption is configured but no usable identity is available.",
        ),
        (None, Some(_)) => report.problem(
            "missing_recipient",
            &config_path,
            "An identity exists but writes are not configured for encryption.",
        ),
        _ => {}
    }
    if root.join("entries").exists() {
        report.problem(
            "legacy_layout",
            &root.join("entries"),
            "Legacy notes need migration; doctor has not moved them.",
        );
    }
    if root.join("tmp").is_dir() && fs::read_dir(root.join("tmp"))?.next().is_some() {
        report.problem(
            "plaintext_temporary_files",
            &root.join("tmp"),
            "Legacy editor files may contain plaintext; review them before removing them.",
        );
    }
    if recipient.is_some()
        && root
            .join("history.txt")
            .metadata()
            .map(|m| m.len() > 0)
            .unwrap_or(false)
    {
        report.problem(
            "plaintext_history",
            &root.join("history.txt"),
            "Existing shell history is plaintext; encrypted sessions do not load or update it.",
        );
    }
    let notebooks = root.join("notebooks");
    if notebooks.exists() {
        for notebook in sorted_entries(&notebooks)? {
            if notebook.is_dir() {
                if notebook.is_symlink() {
                    report.problem(
                        "linked_notebook",
                        &notebook,
                        "Notebook is a symlink; it was not followed.",
                    );
                    continue;
                }
                for path in sorted_entries(&notebook)? {
                    if path.extension().and_then(|s| s.to_str()) != Some("md") || !path.is_file() {
                        continue;
                    }
                    report.notes_checked += 1;
                    if path.is_symlink() {
                        report.problem(
                            "linked_note",
                            &path,
                            "Note is a symlink; it was not followed.",
                        );
                        continue;
                    }
                    let bytes = match fs::read(&path) {
                        Ok(bytes) => bytes,
                        Err(_) => {
                            report.failed(&path);
                            continue;
                        }
                    };
                    let encrypted = bytes.starts_with(b"age-encryption.org");
                    let text = if encrypted {
                        decrypt(&bytes, identity.as_ref())
                    } else {
                        String::from_utf8(bytes).map_err(Into::into)
                    };
                    match text {
                        Err(_) => report.problem(
                            "unreadable_note",
                            &path,
                            "Note cannot be decoded or decrypted with the current identity.",
                        ),
                        Ok(text) => {
                            if recipient.is_some() && !encrypted {
                                report.problem(
                                    "plaintext_note",
                                    &path,
                                    "Note remains plaintext despite configured encryption.",
                                );
                            }
                            let opens_fence = text
                                .lines()
                                .next()
                                .is_some_and(|line| line == "+++" || line == "---");
                            if (opens_fence && helpers::frontmatter_body_offset(&text).is_none())
                                || helpers::parse_note_text(
                                    &path,
                                    &helpers::notebook_name(&notebook),
                                    &text,
                                )
                                .is_err()
                            {
                                report.problem(
                                    "malformed_note",
                                    &path,
                                    "Invalid or unterminated TOML frontmatter.",
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    inspect_git(root, report)
}

fn sorted_entries(path: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(path)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

fn decrypt(bytes: &[u8], identity: Option<&age::x25519::Identity>) -> Result<String> {
    let identity = identity.context("Missing identity")?;
    let age::Decryptor::Recipients(reader) = age::Decryptor::new(bytes)? else {
        bail!("Unsupported encryption");
    };
    let mut content = String::new();
    reader
        .decrypt(std::iter::once(identity as &dyn age::Identity))?
        .read_to_string(&mut content)?;
    Ok(content)
}

fn git(root: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new("git")
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()?)
}

fn inspect_git(root: &Path, report: &mut Report) -> Result<()> {
    if !root.join(".git").exists() {
        report.remote_state = "Git not enabled";
        return Ok(());
    }
    report.remote_state = "local tracking references only; no fetch performed";
    let tracked = git(root, &["ls-files", "-z"])?;
    if !tracked.status.success() {
        bail!("Cannot inspect index");
    }
    for path in String::from_utf8(tracked.stdout)?.split('\0') {
        if super::git::is_private_git_path(path) {
            report.problem("sensitive_tracked_file", &root.join(path), "Sensitive file is tracked by Git; sync will remove it from the index, but existing history is unchanged.");
        }
    }
    if !git(root, &["rev-parse", "--verify", "HEAD"])?
        .status
        .success()
    {
        return Ok(());
    }
    let upstream = git(root, &["rev-parse", "--verify", "@{upstream}"])?;
    let remote_oid = if upstream.status.success() {
        String::from_utf8(upstream.stdout)?
    } else {
        let branch = git(root, &["branch", "--show-current"])?;
        if !branch.status.success() {
            bail!("Cannot inspect branch");
        }
        let branch = String::from_utf8(branch.stdout)?;
        let reference = format!("refs/remotes/origin/{}", branch.trim());
        let remote = git(root, &["rev-parse", "--verify", &reference])?;
        if !remote.status.success() {
            report.problem("unknown_remote_state", root, "No local upstream/origin tracking reference; pending pushes cannot be verified without contacting the remote.");
            return Ok(());
        }
        String::from_utf8(remote.stdout)?
    };
    let range = format!("{}..HEAD", remote_oid.trim());
    let ahead = git(root, &["rev-list", "--count", &range])?;
    if !ahead.status.success() {
        bail!("Cannot inspect pending commits");
    }
    let count: usize = String::from_utf8(ahead.stdout)?.trim().parse()?;
    if count > 0 {
        report.problem(
            "unpushed_commits",
            root,
            format!("{count} commits ahead of the locally known remote; run jd sync."),
        );
    }
    Ok(())
}
