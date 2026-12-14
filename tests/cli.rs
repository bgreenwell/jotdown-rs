use assert_cmd::Command;
use jiff::ZonedDateTime;
use predicates::prelude::*;
use std::fs;
use std::path::PathBuf;
use tempfile::{tempdir, TempDir};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[cfg(unix)]
mod selector_terminal {
    use super::*;
    use anyhow::{bail, Context, Result};
    use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
    use std::io::{Read, Write};
    use std::sync::mpsc::{self, Receiver};
    use std::time::{Duration, Instant};

    struct Selector {
        child: Box<dyn Child + Send + Sync>,
        _master: Box<dyn MasterPty + Send>,
        input: Box<dyn Write + Send>,
        output: Receiver<Vec<u8>>,
        transcript: String,
    }

    impl Selector {
        fn start(jd_dir: &std::path::Path) -> Result<Self> {
            let pair = native_pty_system()
                .openpty(PtySize {
                    rows: 30,
                    cols: 120,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .context("Could not create selector test terminal")?;
            let mut command = CommandBuilder::new("sh");
            // portable-pty otherwise starts in the account's home directory,
            // which does not exist for Nix's isolated build user.
            command.cwd(jd_dir);
            // Keep the selected ID separate from the terminal UI on stderr.
            command.args(["-c", "exec \"$1\" select > \"$2\"", "jd-selector-test"]);
            command.arg(assert_cmd::cargo::cargo_bin("jd"));
            command.arg(jd_dir.join("selection.txt"));
            command.env("JD_DIR", jd_dir);
            command.env("TERM", "xterm-256color");
            command.env("SKIM_DEFAULT_OPTIONS", "");
            command.env_remove("JD_ACTIVE_NOTEBOOK");
            let child = pair
                .slave
                .spawn_command(command)
                .context("Could not start selector test process")?;
            drop(pair.slave);
            let mut reader = pair.master.try_clone_reader()?;
            let input = pair.master.take_writer()?;
            let (tx, output) = mpsc::channel();
            std::thread::spawn(move || {
                let mut buffer = [0; 8192];
                while let Ok(count) = reader.read(&mut buffer) {
                    if count == 0 || tx.send(buffer[..count].to_vec()).is_err() {
                        break;
                    }
                }
            });
            Ok(Self {
                child,
                _master: pair.master,
                input,
                output,
                transcript: String::new(),
            })
        }

        fn send(&mut self, keys: &[u8]) -> Result<()> {
            self.input.write_all(keys)?;
            self.input.flush()?;
            Ok(())
        }

        fn wait_for(&mut self, expected: &str) -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !self.transcript.contains(expected) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let bytes = self.output.recv_timeout(remaining).with_context(|| {
                    format!("Selector did not display {expected:?}: {}", self.transcript)
                })?;
                self.transcript.push_str(&String::from_utf8_lossy(&bytes));
                // Act as a terminal when the backend requests cursor position.
                if self.transcript.contains("\x1b[6n") {
                    self.send(b"\x1b[1;1R")?;
                    self.transcript = self.transcript.replace("\x1b[6n", "");
                }
            }
            self.transcript.clear();
            Ok(())
        }

        fn finish(&mut self) -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if let Some(status) = self.child.try_wait()? {
                    anyhow::ensure!(status.success(), "Selector failed: {status:?}");
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    bail!("Selector did not exit after accept/abort");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    impl Drop for Selector {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn notes(jd_dir: &std::path::Path) -> Result<()> {
        let entries = jd_dir.join("notebooks/default");
        fs::write(
            entries.join("2025-01-01-120000.md"),
            "needle café\nTARGET_PREVIEW\n",
        )?;
        fs::write(
            entries.join("2025-01-02-120000.md"),
            "other\nOTHER_PREVIEW\n",
        )?;
        Ok(())
    }

    #[test]
    fn select_filters_unicode_notes_and_prints_only_the_id() -> Result<()> {
        let (_temp, jd_dir) = setup();
        notes(&jd_dir)?;
        let mut selector = Selector::start(&jd_dir)?;
        selector.wait_for("OTHER_PREVIEW")?;
        selector.send("café".as_bytes())?;
        selector.wait_for("TARGET_PREVIEW")?;
        selector.send(b"\r")?;
        selector.finish()?;
        assert_eq!(
            fs::read_to_string(jd_dir.join("selection.txt"))?,
            "2025-01-01-120000\n"
        );
        Ok(())
    }

    #[test]
    fn select_accepts_an_empty_notebook_without_printing_an_id() -> Result<()> {
        let (_temp, jd_dir) = setup();
        let mut selector = Selector::start(&jd_dir)?;
        selector.wait_for(">")?;
        selector.send(b"\r")?;
        selector.finish()?;
        assert!(fs::read(jd_dir.join("selection.txt"))?.is_empty());
        Ok(())
    }

    #[test]
    fn select_supports_arrow_navigation_and_cancellation() -> Result<()> {
        let (_temp, jd_dir) = setup();
        notes(&jd_dir)?;
        let mut selector = Selector::start(&jd_dir)?;
        selector.wait_for("OTHER_PREVIEW")?;
        selector.send(b"\x1b[B")?;
        selector.wait_for("TARGET_PREVIEW")?;
        selector.send(b"\x1b")?;
        selector.finish()?;
        assert!(fs::read(jd_dir.join("selection.txt"))?.is_empty());
        Ok(())
    }
}

// Helper function to set up a test environment
// This creates the `notebooks/default` structure to ensure all
// existing tests run in the default notebook context.
fn setup() -> (TempDir, PathBuf) {
    let temp_dir = tempdir().expect("Failed to create temp dir");
    let jd_dir = temp_dir.path().to_path_buf();
    // All tests will now run inside the 'default' notebook by default.
    fs::create_dir_all(jd_dir.join("notebooks").join("default"))
        .expect("Failed to create default notebook dir");
    (temp_dir, jd_dir)
}

#[test]
fn test_default_jot_creation() -> TestResult {
    let (_temp_dir, jd_dir) = setup();

    let mut cmd = Command::cargo_bin("jd")?;
    cmd.arg("a default note")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("Jotting down:"));

    // Verify the note was created in the `default` notebook.
    let entries_dir = jd_dir.join("notebooks").join("default");
    assert_eq!(fs::read_dir(entries_dir)?.count(), 1);
    Ok(())
}

#[test]
fn test_misspelled_command_is_a_note() -> TestResult {
    let (_temp_dir, jd_dir) = setup();

    let mut cmd = Command::cargo_bin("jd")?;
    cmd.arg("lisy")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("Jotting down: \"lisy\""));

    let entries_dir = jd_dir.join("notebooks").join("default");
    assert_eq!(
        fs::read_dir(entries_dir)?.count(),
        1,
        "Expected a note to be created from the typo"
    );

    Ok(())
}

#[test]
fn test_tagged_jot_creation() -> TestResult {
    let (_temp_dir, jd_dir) = setup();

    let mut cmd = Command::cargo_bin("jd")?;
    cmd.arg("a tagged note")
        .args(["--tags", "rust,project"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    let entries_dir = jd_dir.join("notebooks").join("default");
    let entry_path = fs::read_dir(entries_dir)?.next().unwrap()?.path();
    let content = fs::read_to_string(entry_path)?;

    assert!(content.contains("tags ="));
    assert!(content.contains("\"rust\""));
    assert!(content.contains("\"project\""));
    Ok(())
}

#[test]
fn test_list_and_find() -> TestResult {
    let (_temp_dir, jd_dir) = setup();

    Command::cargo_bin("jd")?
        .arg("note about a unique_keyword")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    Command::cargo_bin("jd")?
        .arg("list")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("unique_keyword"));

    Command::cargo_bin("jd")?
        .arg("find")
        .arg("unique_keyword")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("unique_keyword"));

    Ok(())
}

#[test]
fn test_show_edit_delete() -> TestResult {
    let (temp_dir, jd_dir) = setup();

    // Create notes and get the first one's ID
    Command::cargo_bin("jd")?
        .arg("first note")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();
    std::thread::sleep(std::time::Duration::from_secs(1));
    Command::cargo_bin("jd")?
        .arg("second note")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    let mut entries: Vec<_> = fs::read_dir(jd_dir.join("notebooks").join("default"))?
        .map(|r| r.unwrap().path())
        .collect();
    entries.sort();
    let first_note_id = entries[0].file_stem().unwrap().to_str().unwrap();

    // Test edit with ID prefix
    let script_path;
    #[cfg(unix)]
    {
        script_path = temp_dir.path().join("editor.sh");
        fs::write(&script_path, "#!/bin/sh\necho 'edited content' > \"$1\"")?;
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(windows)]
    {
        script_path = temp_dir.path().join("editor.bat");
        fs::write(&script_path, "@echo edited content > %1")?;
    }

    Command::cargo_bin("jd")?
        .arg("edit")
        .arg(first_note_id)
        .env("JD_DIR", &jd_dir)
        .env("EDITOR", &script_path)
        .assert()
        .success();

    // Verify edit
    let first_note_content = fs::read_to_string(&entries[0])?;
    assert!(first_note_content.contains("edited content"));

    // Test delete with --last
    Command::cargo_bin("jd")?
        .arg("delete")
        .arg("--last")
        .arg("--force")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    assert_eq!(
        fs::read_dir(jd_dir.join("notebooks").join("default"))?.count(),
        1,
        "Expected one jot to remain."
    );

    Ok(())
}

#[test]
fn test_info_command() -> TestResult {
    let (_temp_dir, jd_dir) = setup();

    Command::cargo_bin("jd")?
        .arg("info")
        .arg("--paths")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("Active Notebook:  default"))
        .stdout(predicate::str::contains("Entries:"));

    Command::cargo_bin("jd")?
        .arg("info")
        .arg("--stats")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Stats for active notebook: 'default'",
        ))
        .stdout(predicate::str::contains("Total jots: 0"));

    Ok(())
}

#[test]
fn test_tag_management() -> TestResult {
    let (_temp_dir, jd_dir) = setup();
    let entries_dir = jd_dir.join("notebooks").join("default");

    Command::cargo_bin("jd")?
        .arg("note for tags")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    // add — bare --last (no =1) must work the same as --last=1
    Command::cargo_bin("jd")?
        .args(["tag", "add", "--last", "rust,testing"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    let note_path = fs::read_dir(&entries_dir)?.next().unwrap()?.path();
    let content = fs::read_to_string(&note_path)?;
    assert!(content.contains("\"rust\""), "rust tag should be present");
    assert!(
        content.contains("\"testing\""),
        "testing tag should be present"
    );

    // rm — bare --last removes one tag
    Command::cargo_bin("jd")?
        .args(["tag", "rm", "--last", "rust"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    let content = fs::read_to_string(&note_path)?;
    assert!(!content.contains("\"rust\""), "rust tag should be removed");
    assert!(content.contains("\"testing\""), "testing tag should remain");

    // set — bare --last overwrites all tags
    Command::cargo_bin("jd")?
        .args(["tag", "set", "--last", "archived"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    let content = fs::read_to_string(&note_path)?;
    assert!(
        !content.contains("\"testing\""),
        "testing tag should be gone after set"
    );
    assert!(
        content.contains("\"archived\""),
        "archived tag should be set"
    );

    Ok(())
}

#[test]
fn test_time_based_commands_and_compile() -> TestResult {
    let (_temp_dir, jd_dir) = setup();
    let entries_dir = jd_dir.join("notebooks").join("default");

    // Create a note for today
    let today = ZonedDateTime::now().date();
    fs::write(
        entries_dir.join(format!("{}-120000.md", today.strftime("%Y-%m-%d"))),
        "note for today",
    )?;

    // Test `today`
    Command::cargo_bin("jd")?
        .arg("today")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("note for today"));

    Ok(())
}

#[test]
fn date_filters_preserve_leap_days_and_inclusive_ranges() -> TestResult {
    let (_temp_dir, jd_dir) = setup();
    let entries = jd_dir.join("notebooks/default");
    for id in [
        "2024-02-28-120000",
        "2024-02-29",
        "2024-02-29-120000",
        "2024-03-01-120000",
        "2024-03-02-120000",
        "東京のノート",
    ] {
        fs::write(entries.join(format!("{id}.md")), id)?;
    }
    for (date_spec, expected) in [
        ("2024-02-29", vec!["2024-02-29", "2024-02-29-120000"]),
        (
            "2024-02-29..2024-03-01",
            vec!["2024-02-29", "2024-02-29-120000", "2024-03-01-120000"],
        ),
        ("2024-03-02..2024-02-28", vec![]),
    ] {
        let output = Command::cargo_bin("jd")?
            .args(["on", date_spec, "--format", "json"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let notes: Vec<serde_json::Value> = serde_json::from_slice(&output)?;
        let ids: Vec<&str> = notes
            .iter()
            .map(|note| note["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, expected);
    }
    Command::cargo_bin("jd")?
        .args(["on", "2023-02-29"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .failure();
    Ok(())
}

#[test]
fn date_commands_and_filenames_follow_the_selected_time_zone() -> TestResult {
    use jiff::{civil::DateTime, tz::TimeZone, Span};

    for zone_name in ["Etc/GMT+12", "Pacific/Kiritimati"] {
        let (_temp_dir, jd_dir) = setup();
        let entries = jd_dir.join("notebooks/default");
        let zone = TimeZone::get(zone_name)?;
        let local_now = || ZonedDateTime::now().with_time_zone(zone.clone());
        let before = local_now();
        Command::cargo_bin("jd")?
            .arg("timezone capture")
            .env("JD_DIR", &jd_dir)
            .env("TZ", zone_name)
            .assert()
            .success();
        let after = local_now();
        let path = fs::read_dir(&entries)?.next().unwrap()?.path();
        let stem = path.file_stem().unwrap().to_str().unwrap();
        let captured = DateTime::strptime("%Y-%m-%d-%H%M%S", stem)?;
        assert!(captured >= before.datetime().with().subsec_nanosecond(0).build()?);
        assert!(captured <= after.datetime());
        fs::remove_file(path)?;

        let anchor = local_now().date();
        let mut dates = Vec::new();
        for days_back in -1..=8 {
            let date = anchor.checked_sub(Span::new().days(days_back))?;
            fs::write(entries.join(format!("{date}.md")), "calendar fixture")?;
            dates.push(date);
        }
        dates.sort();
        for command in ["today", "yesterday", "week"] {
            let before = local_now().date();
            let output = Command::cargo_bin("jd")?
                .arg(command)
                .args(["--format", "json"])
                .env("JD_DIR", &jd_dir)
                .env("TZ", zone_name)
                .assert()
                .success()
                .get_output()
                .stdout
                .clone();
            let after = local_now().date();
            let notes: Vec<serde_json::Value> = serde_json::from_slice(&output)?;
            let ids: Vec<String> = notes
                .iter()
                .map(|note| note["id"].as_str().unwrap().to_owned())
                .collect();
            // Allow the subprocess to cross midnight without making the test flaky.
            let mut possibilities = Vec::new();
            for today in [before, after] {
                let start = match command {
                    "yesterday" => today.yesterday()?,
                    "week" => today
                        .checked_sub(Span::new().days(today.weekday().to_sunday_zero_offset()))?,
                    _ => today,
                };
                let end = if command == "yesterday" { start } else { today };
                possibilities.push(
                    dates
                        .iter()
                        .filter(|&&date| date >= start && date <= end)
                        .map(ToString::to_string)
                        .collect::<Vec<_>>(),
                );
            }
            assert!(
                possibilities.contains(&ids),
                "{zone_name} {command}: {ids:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn test_git_init_and_sync() -> TestResult {
    let (_temp_dir, jd_dir) = setup();

    // 1. Init with git
    Command::cargo_bin("jd")?
        .args(["init", "--git"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("Initialized a new Git repository"));

    assert!(jd_dir.join(".git").exists());
    assert!(jd_dir.join(".gitignore").exists());

    Ok(())
}

/// Regression test: `jd sync` must commit as the user's own configured git
/// identity, not silently override it with a synthetic "jd <jd@localhost>"
/// author, when the user has one configured (even just locally).
#[test]
fn test_sync_preserves_configured_git_identity() -> TestResult {
    let (temp_dir, jd_dir) = setup();

    Command::cargo_bin("jd")?
        .args(["init", "--git"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .current_dir(&jd_dir)
            .args(args)
            .output()
            .expect("git failed")
    };
    assert!(git(&["config", "user.name", "Real User"]).status.success());
    assert!(git(&["config", "user.email", "real.user@example.com"])
        .status
        .success());

    // `sync` also pushes, so it needs a remote to push to.
    let remote = temp_dir.path().join("remote.git");
    assert!(std::process::Command::new("git")
        .args(["init", "--bare"])
        .arg(&remote)
        .output()?
        .status
        .success());
    assert!(git(&["remote", "add", "origin", remote.to_str().unwrap()])
        .status
        .success());

    Command::cargo_bin("jd")?
        .arg("a synced note")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    Command::cargo_bin("jd")?
        .arg("sync")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    let author = String::from_utf8(git(&["log", "-1", "--format=%an <%ae>"]).stdout)?;
    assert_eq!(
        author.trim(),
        "Real User <real.user@example.com>",
        "sync must commit as the user's configured identity, not jd's synthetic fallback"
    );

    Ok(())
}

// Test module for notebooks
#[cfg(test)]
mod notebooks {
    use super::*;

    #[test]
    fn test_notebook_creation_and_list() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // Create a new notebook
        Command::cargo_bin("jd")?
            .args(["notebook", "new", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "Successfully created new notebook: 'work'",
            ));

        assert!(jd_dir.join("notebooks").join("work").exists());

        // List notebooks
        Command::cargo_bin("jd")?
            .args(["notebook", "list"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("* default"))
            .stdout(predicate::str::contains("  work"));

        Ok(())
    }

    #[test]
    fn test_notebook_status_and_use() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // Default status
        Command::cargo_bin("jd")?
            .args(["notebook", "status"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("Active notebook: default"));

        // Status with env var
        Command::cargo_bin("jd")?
            .args(["notebook", "status"])
            .env("JD_DIR", &jd_dir)
            .env("JD_ACTIVE_NOTEBOOK", "personal")
            .assert()
            .success()
            .stdout(predicate::str::contains("Active notebook: personal"));

        // `use` command should print the export command
        Command::cargo_bin("jd")?
            .args(["notebook", "new", "project-x"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["notebook", "use", "project-x"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "export JD_ACTIVE_NOTEBOOK='project-x'",
            ));

        // `--shell` emits shell-appropriate syntax instead of bash/zsh only.
        Command::cargo_bin("jd")?
            .args(["notebook", "use", "project-x", "--shell", "fish"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "set -gx JD_ACTIVE_NOTEBOOK 'project-x'",
            ));

        Command::cargo_bin("jd")?
            .args(["notebook", "use", "project-x", "--shell", "powershell"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "$env:JD_ACTIVE_NOTEBOOK = 'project-x'",
            ));

        Ok(())
    }

    #[test]
    fn test_jotting_in_different_notebooks() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        Command::cargo_bin("jd")?
            .args(["notebook", "new", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // Jot in default
        Command::cargo_bin("jd")?
            .arg("a personal note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // Added sleep to prevent filename collision due to second-level timestamp resolution.
        std::thread::sleep(std::time::Duration::from_millis(1200));

        // Jot in work notebook using --notebook flag
        Command::cargo_bin("jd")?
            .arg("a work note")
            .args(["--notebook", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        std::thread::sleep(std::time::Duration::from_millis(1200));

        // Jot in work notebook using env var
        Command::cargo_bin("jd")?
            .arg("another work note")
            .env("JD_DIR", &jd_dir)
            .env("JD_ACTIVE_NOTEBOOK", "work")
            .assert()
            .success();

        // Verify counts
        assert_eq!(
            fs::read_dir(jd_dir.join("notebooks").join("default"))?.count(),
            1
        );
        assert_eq!(
            fs::read_dir(jd_dir.join("notebooks").join("work"))?.count(),
            2
        );

        // Verify `list` is scoped correctly
        Command::cargo_bin("jd")?
            .arg("list")
            .env("JD_DIR", &jd_dir)
            .env("JD_ACTIVE_NOTEBOOK", "work")
            .assert()
            .success()
            .stdout(predicate::str::contains("a work note"))
            .stdout(predicate::str::contains("another work note"))
            .stdout(predicate::str::contains("a personal note").not());

        Ok(())
    }

    #[test]
    fn test_legacy_migration() -> TestResult {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let jd_dir = temp_dir.path().to_path_buf();

        // 1. Create the legacy `entries` directory structure
        let legacy_entries = jd_dir.join("entries");
        fs::create_dir_all(&legacy_entries)?;
        fs::write(legacy_entries.join("legacy_note.md"), "old note")?;

        // 2. Run any jd command, which should trigger the migration. The
        // one-time notice goes to stderr so it never pollutes machine-
        // readable stdout output (e.g. `--format json`).
        Command::cargo_bin("jd")?
            .arg("info")
            .arg("--paths")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stderr(predicate::str::contains("Migrating your existing notes"));

        // 3. Verify the new structure
        assert!(
            !jd_dir.join("entries").exists(),
            "Legacy entries dir should be gone"
        );
        let default_notebook = jd_dir.join("notebooks").join("default");
        assert!(
            default_notebook.exists(),
            "Default notebook should be created"
        );
        assert!(
            default_notebook.join("legacy_note.md").exists(),
            "Legacy note should be moved"
        );

        Ok(())
    }

    #[test]
    fn test_info_stats_all_notebooks() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        Command::cargo_bin("jd")?
            .args(["notebook", "new", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // Add one note to default, two to work
        Command::cargo_bin("jd")?
            .arg("note 1")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        Command::cargo_bin("jd")?
            .arg("note 2")
            .args(["--notebook", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        Command::cargo_bin("jd")?
            .arg("note 3")
            .args(["--notebook", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // Check stats for all
        Command::cargo_bin("jd")?
            .args(["info", "--stats", "--all"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("Stats for all notebooks combined"))
            .stdout(predicate::str::contains("Total jots: 3"));

        Ok(())
    }

    #[test]
    fn test_tags_filter_is_scoped() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        Command::cargo_bin("jd")?
            .args(["notebook", "new", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // Create two notes with the same tag in different notebooks
        Command::cargo_bin("jd")?
            .arg("personal task")
            .args(["--tags", "todo"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        Command::cargo_bin("jd")?
            .arg("work task")
            .args(["--tags", "todo", "--notebook", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // Filter in the 'work' notebook
        Command::cargo_bin("jd")?
            .args(["tags", "todo", "--notebook", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("work task"))
            .stdout(predicate::str::contains("personal task").not());

        Ok(())
    }

    #[test]
    fn test_new_with_template_in_notebook() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let templates_dir = jd_dir.join("templates");
        fs::create_dir(&templates_dir)?;
        fs::write(templates_dir.join("meeting.md"), "## Meeting Notes")?;
        Command::cargo_bin("jd")?
            .args(["notebook", "new", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["new", "--template", "meeting.md", "--notebook", "work"])
            .env("JD_DIR", &jd_dir)
            .env("EDITOR", "true") // Use `true` as a no-op editor
            .assert()
            .success();

        let work_notebook = jd_dir.join("notebooks").join("work");
        let entry_path = fs::read_dir(work_notebook)?.next().unwrap()?.path();
        let content = fs::read_to_string(entry_path)?;
        assert!(content.contains("## Meeting Notes"));

        Ok(())
    }

    #[test]
    fn test_find_is_scoped_and_global_search_works() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Create a couple of new notebooks
        Command::cargo_bin("jd")?
            .args(["notebook", "new", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["notebook", "new", "personal"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 2. Create notes with a shared keyword in different notebooks
        // Note in 'default'
        Command::cargo_bin("jd")?
            .arg("A note about a database_migration in default.")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1200));

        // Note in 'work'
        Command::cargo_bin("jd")?
            .arg("Work note on the database_migration plan.")
            .args(["--notebook", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1200));

        // A note without the keyword
        Command::cargo_bin("jd")?
            .arg("A personal note about something else.")
            .args(["--notebook", "personal"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 3. Test that a normal find is scoped to the active notebook ('default')
        Command::cargo_bin("jd")?
            .args(["find", "database_migration"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("in default"))
            .stdout(predicate::str::contains("in work").not());

        // 4. Test that `find --all` searches across all notebooks
        Command::cargo_bin("jd")?
            .args(["find", "database_migration", "--all"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("NOTEBOOK")) // Check for new header
            .stdout(predicate::str::contains("default"))
            .stdout(predicate::str::contains("work"))
            .stdout(predicate::str::contains("something else").not());

        Ok(())
    }
}

// Test module for error handling
#[cfg(test)]
mod error_handling {
    use super::*;

    #[test]
    fn test_fails_on_invalid_notebook_name() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        Command::cargo_bin("jd")?
            .args(["notebook", "new", "invalid/name"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .failure()
            .stderr(predicate::str::contains("Invalid notebook name"));
        Ok(())
    }

    #[test]
    fn test_fails_on_nonexistent_notebook_use() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        Command::cargo_bin("jd")?
            .args(["notebook", "use", "fake-notebook"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "Notebook 'fake-notebook' not found",
            ));
        Ok(())
    }

    #[test]
    fn test_fails_on_ambiguous_prefix() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let entries = jd_dir.join("notebooks").join("default");
        fs::write(entries.join("2025-01-01-100000.md"), "note 1")?;
        fs::write(entries.join("2025-01-01-200000.md"), "note 2")?;

        Command::cargo_bin("jd")?
            .args(["show", "2025-01-01"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "Prefix '2025-01-01' is not unique",
            ));
        Ok(())
    }

    #[test]
    fn test_fails_on_out_of_bounds_last() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        Command::cargo_bin("jd")?
            .arg("a single note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["show", "--last=5"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .failure()
            .stderr(predicate::str::contains("Index out of bounds"));
        Ok(())
    }
}

// Test for full encryption feature
#[test]
fn test_full_encryption_and_decryption_lifecycle_across_notebooks() -> TestResult {
    let (_temp_dir, jd_dir) = setup();

    // 1. Init with encryption
    Command::cargo_bin("jd")?
        .args(["init", "--encrypt"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    // 2. Create a second notebook
    Command::cargo_bin("jd")?
        .args(["notebook", "new", "secrets"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    // 3. Create encrypted notes in both notebooks
    Command::cargo_bin("jd")?
        .arg("default secret")
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();
    std::thread::sleep(std::time::Duration::from_millis(1200));
    Command::cargo_bin("jd")?
        .arg("special secret")
        .args(["--notebook", "secrets"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    // 4. Verify both files on disk are encrypted
    let default_note_path = fs::read_dir(jd_dir.join("notebooks").join("default"))?
        .next()
        .unwrap()?
        .path();
    let secret_note_path = fs::read_dir(jd_dir.join("notebooks").join("secrets"))?
        .next()
        .unwrap()?
        .path();
    assert!(fs::read(&default_note_path)?.starts_with(b"age-encryption.org"));
    assert!(fs::read(&secret_note_path)?.starts_with(b"age-encryption.org"));

    // 5. Verify jd can read them transparently
    Command::cargo_bin("jd")?
        .args(["show", "--last"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("default secret"));
    Command::cargo_bin("jd")?
        .args(["show", "--last", "--notebook", "secrets"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("special secret"));

    // 6. Decrypt the entire journal
    Command::cargo_bin("jd")?
        .args(["decrypt", "--force"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    // 7. Verify both files are now plaintext
    assert_eq!(fs::read_to_string(default_note_path)?, "default secret");
    assert_eq!(fs::read_to_string(secret_note_path)?, "special secret");

    // 8. Verify identity/config files are gone
    assert!(!jd_dir.join("identity.txt").exists());
    assert!(!jd_dir.join("config.toml").exists());

    Ok(())
}

// Test module for pinning feature.
#[cfg(test)]
mod pinning {
    use super::*;

    /// Tests the complete lifecycle of pinning and unpinning a note
    /// using the `--last` flag and by its ID prefix.
    #[test]
    fn test_pin_and_unpin_lifecycle() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Create a couple of notes to work with.
        Command::cargo_bin("jd")?
            .arg("an unimportant note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        std::thread::sleep(std::time::Duration::from_millis(1200));

        Command::cargo_bin("jd")?
            .arg("a very important note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 2. Pin the last note created.
        Command::cargo_bin("jd")?
            .args(["pin", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("Successfully pinned jot"));

        // 3. Verify the `pinned: true` attribute exists in the file.
        let entries_dir = jd_dir.join("notebooks").join("default");
        let mut entries: Vec<_> = fs::read_dir(entries_dir)?
            .map(|r| r.unwrap().path())
            .collect();
        entries.sort(); // Sort to get the most recent note last.
        let last_note_path = entries.last().unwrap();
        let last_note_content = fs::read_to_string(last_note_path)?;
        assert!(
            last_note_content.contains("pinned = true"),
            "The note should contain 'pinned = true' after pinning."
        );

        // 4. Unpin the same note using its ID prefix.
        let note_id = last_note_path.file_stem().unwrap().to_str().unwrap();
        Command::cargo_bin("jd")?
            .args(["unpin", note_id])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("Successfully unpinned jot"));

        // 5. Verify the `pinned` attribute is now gone from the file.
        let unpinned_content = fs::read_to_string(last_note_path)?;
        assert!(
            !unpinned_content.contains("pinned ="),
            "The 'pinned' key should be removed after unpinning."
        );

        Ok(())
    }

    /// Tests the `list --pinned` command.
    #[test]
    fn test_list_pinned_jots() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Create a mix of pinned and unpinned notes.
        Command::cargo_bin("jd")?
            .arg("unpinned note 1")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        Command::cargo_bin("jd")?
            .arg("pinned note 1")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        Command::cargo_bin("jd")?
            .args(["pin", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        Command::cargo_bin("jd")?
            .arg("unpinned note 2")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        Command::cargo_bin("jd")?
            .arg("pinned note 2")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        Command::cargo_bin("jd")?
            .args(["pin", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 2. Run `list --pinned` and verify the output.
        Command::cargo_bin("jd")?
            .args(["list", "--pinned"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("pinned note 1"))
            .stdout(predicate::str::contains("pinned note 2"))
            .stdout(predicate::str::contains("unpinned note").not());

        Ok(())
    }

    /// Tests that re-pinning an already pinned jot doesn't cause an error.
    #[test]
    fn test_pinning_is_idempotent() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("a note to be pinned repeatedly")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // Pin it once.
        Command::cargo_bin("jd")?
            .args(["pin", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // **MODIFICATION**: The assertion now correctly checks for the unique part of the confirmation message.
        // Pin it again. Should report that it's already pinned.
        Command::cargo_bin("jd")?
            .args(["pin", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("is already pinned."));

        Ok(())
    }
}

// Test module for the task feature.
#[cfg(test)]
mod tasks {
    use super::*;

    /// Tests that the `task`, `todo`, and `t` subcommands all create a
    /// correctly formatted task jot.
    #[test]
    fn test_task_creation_and_aliases() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Test the main `task` command
        Command::cargo_bin("jd")?
            .args(["task", "this is the main command"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1200));

        // 2. Test the `todo` alias
        Command::cargo_bin("jd")?
            .args(["todo", "this is the todo alias"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1200));

        // 3. Test the `t` alias
        Command::cargo_bin("jd")?
            .args(["t", "this is the t alias"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 4. Verify the contents of the created files
        let entries_dir = jd_dir.join("notebooks").join("default");
        let mut entries: Vec<_> = fs::read_dir(entries_dir)?
            .map(|r| r.unwrap().path())
            .collect();
        entries.sort();

        assert_eq!(entries.len(), 3, "Expected three task jots to be created");

        let content1 = fs::read_to_string(&entries[0])?;
        let content2 = fs::read_to_string(&entries[1])?;
        let content3 = fs::read_to_string(&entries[2])?;

        assert!(content1.contains("- [ ] this is the main command"));
        assert!(content2.contains("- [ ] this is the todo alias"));
        assert!(content3.contains("- [ ] this is the t alias"));

        Ok(())
    }

    /// Tests the `list --tasks` command to ensure it only shows jots
    /// with incomplete tasks.
    #[test]
    fn test_list_tasks() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Create a jot with no tasks.
        Command::cargo_bin("jd")?
            .arg("just a regular note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1200));

        // 2. Create a jot with only completed tasks.
        let completed_task_path = jd_dir
            .join("notebooks")
            .join("default")
            .join("2025-01-01-100000.md");
        fs::write(completed_task_path, "- [x] This task is done")?;
        std::thread::sleep(std::time::Duration::from_millis(1200));

        // 3. Create a jot with an incomplete task.
        Command::cargo_bin("jd")?
            .args(["task", "this task is pending"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 4. Run `list --tasks` and verify the output.
        Command::cargo_bin("jd")?
            .args(["list", "--tasks"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("this task is pending"))
            .stdout(predicate::str::contains("regular note").not())
            .stdout(predicate::str::contains("This task is done").not());

        Ok(())
    }

    /// Tests the `info --stats` command to verify task summary output.
    #[test]
    fn test_info_stats_with_tasks() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Create notes with a mix of pending and completed tasks.
        let entries_dir = jd_dir.join("notebooks").join("default");
        fs::write(
            entries_dir.join("tasks1.md"),
            "- [ ] pending 1\n- [x] done 1",
        )?;
        fs::write(
            entries_dir.join("tasks2.md"),
            "- [ ] pending 2\n- [ ] pending 3",
        )?;
        fs::write(entries_dir.join("tasks3.md"), "- [x] done 2")?;

        // 2. Run `info --stats` and check the summary.
        Command::cargo_bin("jd")?
            .args(["info", "--stats"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("Task Summary:"))
            .stdout(predicate::str::contains("Completed: 2"))
            .stdout(predicate::str::contains("Pending:   3"));

        Ok(())
    }
}

/// Test module for import/export feature
#[cfg(test)]
mod import_export {
    use super::*;

    #[test]
    fn test_export_and_import_zip() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let notebook_name = "zip-test-notebook";
        let output_zip = jd_dir.join("export.zip");

        // 1. Create a notebook and a note
        Command::cargo_bin("jd")?
            .args(["notebook", "new", notebook_name])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        Command::cargo_bin("jd")?
            .arg("a note for zip export")
            .args(["--notebook", notebook_name])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 2. Export the notebook to a zip file
        Command::cargo_bin("jd")?
            .args([
                "export",
                notebook_name,
                "--output",
                output_zip.to_str().unwrap(),
            ])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        assert!(output_zip.exists());

        // 3. Import the notebook from the zip file
        Command::cargo_bin("jd")?
            .args(["import", output_zip.to_str().unwrap()])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 4. Verify the imported notebook and its content
        let imported_notebook_path = jd_dir.join("notebooks").join("export"); // "export" from file stem
        assert!(imported_notebook_path.exists());
        assert_eq!(fs::read_dir(&imported_notebook_path)?.count(), 1);

        Ok(())
    }

    #[test]
    fn test_export_and_import_json() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let notebook_name = "json-test-notebook";
        let notebook_path = jd_dir.join("notebooks").join(notebook_name); // Path to the original notebook
        let output_json = jd_dir.join("export.json");

        // 1. Create a notebook and a note
        Command::cargo_bin("jd")?
            .args(["notebook", "new", notebook_name])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        Command::cargo_bin("jd")?
            .arg("a note for json export")
            .args(["--notebook", notebook_name])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 2. Export the notebook to a json file
        Command::cargo_bin("jd")?
            .args([
                "export",
                notebook_name,
                "--format",
                "json",
                "--output",
                output_json.to_str().unwrap(),
            ])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        assert!(output_json.exists());

        // 3. ✅ REMOVE the original notebook to simulate a restore
        fs::remove_dir_all(&notebook_path)?;
        assert!(
            !notebook_path.exists(),
            "Original notebook should be deleted before import"
        );

        // 4. Import the notebook from the json file. This should now succeed.
        Command::cargo_bin("jd")?
            .args(["import", output_json.to_str().unwrap()])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 5. Verify the imported notebook
        let imported_notebook_path = jd_dir.join("notebooks").join(notebook_name);
        assert!(imported_notebook_path.exists());
        assert_eq!(fs::read_dir(&imported_notebook_path)?.count(), 1);

        Ok(())
    }
}

// Test module for the templating feature.
#[cfg(test)]
mod templating {
    use super::*;
    use predicates::str::is_match;

    /// Tests the replacement of built-in variables like `{{date}}`,
    /// `{{branch}}`, `{{project_dir}}`, and `{{uuid}}`.
    #[test]
    fn test_built_in_template_variables() -> TestResult {
        let (temp_dir, jd_dir) = setup();
        let templates_dir = jd_dir.join("templates");
        fs::create_dir(&templates_dir)?;

        // 1. Initialize a git repo on branch "main" to test the {{branch}} variable.
        std::process::Command::new("git")
            .current_dir(temp_dir.path())
            .args(["init"])
            .output()?;
        std::process::Command::new("git")
            .current_dir(temp_dir.path())
            .args(["commit", "--allow-empty", "-m", "init"])
            .env("GIT_AUTHOR_NAME", "jd-test")
            .env("GIT_AUTHOR_EMAIL", "test@jd.com")
            .env("GIT_COMMITTER_NAME", "jd-test")
            .env("GIT_COMMITTER_EMAIL", "test@jd.com")
            .output()?;
        std::process::Command::new("git")
            .current_dir(temp_dir.path())
            .args(["branch", "-m", "main"])
            .output()?;

        // 2. Create a template file with all the built-in variables.
        let template_content =
            "Date: {{date}}\nBranch: {{branch}}\nProject: {{project_dir}}\nID: {{uuid}}";
        fs::write(templates_dir.join("built-in.md"), template_content)?;

        // 3. Run the `new` command with the template.
        Command::cargo_bin("jd")?
            .current_dir(&temp_dir) // Run from inside the temp dir to get project_dir
            .args(["new", "--template", "built-in.md"])
            .env("JD_DIR", &jd_dir)
            .env("EDITOR", "true") // No-op editor
            .assert()
            .success();

        // 4. Verify the output file.
        let entries_dir = jd_dir.join("notebooks").join("default");
        let entry_path = fs::read_dir(entries_dir)?.next().unwrap()?.path();
        let content = fs::read_to_string(entry_path)?;

        assert!(content.contains("Branch: main"));
        assert!(content.contains(&format!(
            "Project: {}",
            temp_dir.path().file_name().unwrap().to_str().unwrap()
        )));
        assert!(is_match(r"ID: [0-9a-f]{8}-([0-9a-f]{4}-){3}[0-9a-f]{12}")
            .unwrap()
            .eval(&content));
        assert!(!content.contains("{{date}}")); // Just check it was replaced

        Ok(())
    }

    /// Tests the replacement of custom variables passed via the `-v` flag.
    #[test]
    fn test_custom_template_variables() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let templates_dir = jd_dir.join("templates");
        fs::create_dir(&templates_dir)?;
        fs::write(
            templates_dir.join("custom.md"),
            "Ticket: {{ticket_id}}\nFeature: {{feature}}",
        )?;

        Command::cargo_bin("jd")?
            .args([
                "new",
                "--template",
                "custom.md",
                "-v",
                "ticket_id=PROJ-456",
                "-v",
                "feature=templating",
            ])
            .env("JD_DIR", &jd_dir)
            .env("EDITOR", "true")
            .assert()
            .success();

        let entries_dir = jd_dir.join("notebooks").join("default");
        let entry_path = fs::read_dir(entries_dir)?.next().unwrap()?.path();
        let content = fs::read_to_string(entry_path)?;

        assert!(content.contains("Ticket: PROJ-456"));
        assert!(content.contains("Feature: templating"));

        Ok(())
    }
}

// A module for testing the interactive shell.
#[cfg(test)]
mod shell {
    use super::*;
    use std::io::Write;
    // Use the standard library's process::Command for interactive tests.
    use std::process::{Command, Stdio};

    /// Tests the basic lifecycle of the interactive shell.
    #[test]
    fn test_shell_lifecycle_and_commands() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // Use std::process::Command to get a handle to stdin.
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_jd"));
        cmd.arg("shell")
            .env("JD_DIR", &jd_dir)
            .stdin(Stdio::piped()) // Pipe stdin so we can write to it.
            .stdout(Stdio::piped()); // Pipe stdout so we can read it.

        let mut process = cmd.spawn()?;

        {
            let stdin = process.stdin.as_mut().expect("Failed to open stdin");

            // 1. Create a jot to ensure the list command has output.
            stdin.write_all(b"a note for the shell test\n")?;

            // 2. Run the `list` command and verify its output.
            stdin.write_all(b"list\n")?;

            // 3. Exit the shell.
            stdin.write_all(b"exit\n")?;
        }

        // Wait for the process to exit and capture its output.
        let output = process.wait_with_output()?;

        // Assert that the entire process was successful.
        assert!(output.status.success());

        // Verify the output contains expected strings from the shell lifecycle.
        let stdout = String::from_utf8(output.stdout)?;

        // Check that the output from the `list` command is present.
        assert!(stdout.contains("a note for the shell test"));
        assert!(stdout.contains("Exiting jd shell."));

        Ok(())
    }
}

#[cfg(test)]
mod manipulation {
    use super::*;

    #[test]
    fn test_append_and_prepend() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Create a note
        Command::cargo_bin("jd")?
            .arg("Initial content")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 2. Append text
        Command::cargo_bin("jd")?
            .args(["append", "--last=1", "Appended line"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 3. Prepend text
        Command::cargo_bin("jd")?
            .args(["prepend", "--last=1", "Prepended line"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 4. Verify content
        Command::cargo_bin("jd")?
            .args(["show", "--last", "--raw"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "Prepended line\nInitial content\nAppended line",
            ));

        Ok(())
    }

    #[test]
    fn test_move_jot() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Create a note and a new notebook
        Command::cargo_bin("jd")?
            .arg("Moving this note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["notebook", "new", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 2. Move the note
        Command::cargo_bin("jd")?
            .args(["move", "--last=1", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 3. Verify it's in the new notebook
        Command::cargo_bin("jd")?
            .args(["list", "--notebook", "work"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("Moving this note"));

        // 4. Verify it's gone from the default notebook
        Command::cargo_bin("jd")?
            .arg("list")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("Moving this note").not());

        Ok(())
    }

    #[test]
    fn test_rename_jot() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Create a note
        Command::cargo_bin("jd")?
            .arg("Original")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 2. Rename it
        Command::cargo_bin("jd")?
            .args(["rename", "renamed-note", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 3. Verify the file exists with the new name
        assert!(jd_dir
            .join("notebooks")
            .join("default")
            .join("renamed-note.md")
            .exists());

        Ok(())
    }

    #[test]
    fn test_rename_daily_note_updates_title() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Create a daily note
        Command::cargo_bin("jd")?
            .arg("daily")
            .arg("Daily message")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        let today = jiff::ZonedDateTime::now().strftime("%Y-%m-%d").to_string();
        let old_path = jd_dir
            .join("notebooks")
            .join("default")
            .join(format!("{}.md", today));
        assert!(old_path.exists());

        // 2. Rename it
        Command::cargo_bin("jd")?
            .args(["rename", "new-daily-title", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 3. Verify the file exists with the new name
        let new_path = jd_dir
            .join("notebooks")
            .join("default")
            .join("new-daily-title.md");
        assert!(new_path.exists());

        // 4. Verify the title was updated in the frontmatter
        let content = std::fs::read_to_string(new_path)?;
        assert!(content.contains("title = \"new-daily-title\""));

        Ok(())
    }

    #[test]
    fn test_stdin_piping() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // Use the cargo_bin helper from assert_cmd to get the path to the jd binary
        use assert_cmd::cargo::cargo_bin;
        let mut cmd = std::process::Command::new(cargo_bin("jd"));
        cmd.env("JD_DIR", &jd_dir)
            .stdin(std::process::Stdio::piped());

        let mut child = cmd.spawn()?;
        let mut stdin = child.stdin.take().expect("Failed to open stdin");
        std::io::Write::write_all(&mut stdin, b"line 1\nline 2")?;
        drop(stdin);

        let output = child.wait_with_output()?;
        assert!(output.status.success());

        // Verify a note was created with the multiline content
        let entries = std::fs::read_dir(jd_dir.join("notebooks").join("default"))?;
        let mut found = false;
        for entry in entries {
            let content = std::fs::read_to_string(entry?.path())?;
            if content.contains("line 1\nline 2") {
                found = true;
                break;
            }
        }
        assert!(found);

        Ok(())
    }

    #[test]
    fn test_multiline_task_indentation() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Create a multiline task
        Command::cargo_bin("jd")?
            .arg("task")
            .arg("line 1\nline 2")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 2. Verify the task was indented correctly
        let entries = std::fs::read_dir(jd_dir.join("notebooks").join("default"))?;
        let mut found = false;
        for entry in entries {
            let content = std::fs::read_to_string(entry?.path())?;
            if content.contains("- [ ] line 1\n      line 2") {
                found = true;
                break;
            }
        }
        assert!(found);

        Ok(())
    }

    #[test]
    fn test_property_management() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        // 1. Create a note
        Command::cargo_bin("jd")?
            .arg("Property test")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 2. Set a property
        Command::cargo_bin("jd")?
            .args(["property", "set", "--last=1", "status", "in-progress"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 3. Get the property
        Command::cargo_bin("jd")?
            .args(["property", "get", "--last=1", "status"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("in-progress"));

        // 4. Delete the property
        Command::cargo_bin("jd")?
            .args(["property", "delete", "--last=1", "status"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 5. Verify it's gone
        Command::cargo_bin("jd")?
            .args(["property", "get", "--last=1", "status"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .failure();

        Ok(())
    }

    #[test]
    fn test_json_output() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("JSON test note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["list", "1", "--format", "json"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("\"content\": \"JSON test note\""));

        Ok(())
    }

    #[test]
    fn test_csv_output() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("CSV test note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["list", "1", "--format", "csv"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("CSV test note"));

        Ok(())
    }

    #[test]
    fn test_find_with_context() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("This is a line with a keyword.\nThis line is different.")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["find", "keyword", "--context"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "1: This is a line with a keyword.",
            ))
            .stdout(predicate::str::contains("This line is different.").not());

        Ok(())
    }
}

#[cfg(test)]
mod daily {
    use super::*;

    #[test]
    fn test_daily_note_lifecycle() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let today = jiff::ZonedDateTime::now().strftime("%Y-%m-%d").to_string();
        let filename = format!("{}.md", today);

        // 1. Create daily note
        Command::cargo_bin("jd")?
            .args(["daily", "First entry"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 2. Append to daily note
        Command::cargo_bin("jd")?
            .args(["daily", "Second entry"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // 3. Verify file exists and has content
        let daily_path = jd_dir.join("notebooks").join("default").join(&filename);
        assert!(daily_path.exists());

        let content = std::fs::read_to_string(daily_path)?;
        assert!(content.contains("First entry"));
        assert!(content.contains("Second entry"));

        Ok(())
    }
}

#[test]
fn test_same_second_no_collision() -> TestResult {
    let (_temp_dir, jd_dir) = setup();
    let entries_dir = jd_dir.join("notebooks").join("default");

    // Create multiple notes without sleeping — all land in the same second.
    for i in 0..5 {
        Command::cargo_bin("jd")?
            .arg(format!("rapid note {i}"))
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
    }

    let count = fs::read_dir(&entries_dir)?.count();
    assert_eq!(count, 5, "expected 5 distinct note files, got {count}");

    // All 5 messages must be findable.
    for i in 0..5 {
        Command::cargo_bin("jd")?
            .args(["find", &format!("rapid note {i}")])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!("rapid note {i}")));
    }

    Ok(())
}

#[test]
fn test_clean_aborts_on_no() -> TestResult {
    let (_temp_dir, jd_dir) = setup();
    let entries_dir = jd_dir.join("notebooks").join("default");

    Command::cargo_bin("jd")?
        .args(["note one"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    Command::cargo_bin("jd")?
        .arg("clean")
        .env("JD_DIR", &jd_dir)
        .write_stdin("n\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("Aborted"));

    assert_eq!(
        fs::read_dir(&entries_dir)?.count(),
        1,
        "note should still exist after abort"
    );
    Ok(())
}

#[test]
fn test_clean_deletes_on_double_confirm() -> TestResult {
    let (_temp_dir, jd_dir) = setup();
    let entries_dir = jd_dir.join("notebooks").join("default");

    for msg in ["note one", "note two", "note three"] {
        Command::cargo_bin("jd")?
            .args([msg])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
    }
    assert_eq!(fs::read_dir(&entries_dir)?.count(), 3);

    Command::cargo_bin("jd")?
        .arg("clean")
        .env("JD_DIR", &jd_dir)
        .write_stdin("y\ny\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("Deleted 3 notes"));

    assert_eq!(
        fs::read_dir(&entries_dir)?.count(),
        0,
        "all notes should be gone"
    );
    Ok(())
}

#[test]
fn test_clean_all_clears_every_notebook() -> TestResult {
    let (_temp_dir, jd_dir) = setup();

    // Create notes in two notebooks
    Command::cargo_bin("jd")?
        .args(["note in default"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    fs::create_dir_all(jd_dir.join("notebooks").join("work"))?;
    Command::cargo_bin("jd")?
        .args(["note in work", "--notebook", "work"])
        .env("JD_DIR", &jd_dir)
        .assert()
        .success();

    Command::cargo_bin("jd")?
        .args(["clean", "--all"])
        .env("JD_DIR", &jd_dir)
        .write_stdin("y\ny\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("Deleted 2 notes"));

    assert_eq!(
        fs::read_dir(jd_dir.join("notebooks").join("default"))?.count(),
        0
    );
    assert_eq!(
        fs::read_dir(jd_dir.join("notebooks").join("work"))?.count(),
        0
    );
    Ok(())
}

// Tests for the encryption hardening work (key perms, edit cycle, sync guard,
// import/export behavior with encryption enabled).
#[cfg(test)]
mod encryption_hardening {
    use super::*;

    fn init_encrypted(jd_dir: &PathBuf) -> TestResult {
        Command::cargo_bin("jd")?
            .args(["init", "--encrypt"])
            .env("JD_DIR", jd_dir)
            .assert()
            .success();
        Ok(())
    }

    /// Writes an executable fake-editor script and returns its path (Unix only).
    #[cfg(unix)]
    fn fake_editor(dir: &std::path::Path, script_body: &str) -> TestResult2<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake_editor.sh");
        fs::write(&path, format!("#!/bin/sh\n{script_body}\n"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    #[cfg(unix)]
    type TestResult2<T> = Result<T, Box<dyn std::error::Error>>;

    #[test]
    #[cfg(unix)]
    fn test_identity_file_is_owner_only() -> TestResult {
        use std::os::unix::fs::PermissionsExt;
        let (_temp_dir, jd_dir) = setup();
        init_encrypted(&jd_dir)?;

        let mode = fs::metadata(jd_dir.join("identity.txt"))?
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "identity.txt must be 0600");
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn test_edit_encrypted_note_shows_plaintext_and_reencrypts() -> TestResult {
        let (temp_dir, jd_dir) = setup();
        init_encrypted(&jd_dir)?;

        Command::cargo_bin("jd")?
            .arg("original secret")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // The fake editor records what it was shown, then replaces the content.
        let seen_path = temp_dir.path().join("seen.txt");
        let editor = fake_editor(
            temp_dir.path(),
            &format!(
                "cp \"$1\" {seen}\nprintf 'edited secret' > \"$1\"",
                seen = seen_path.display()
            ),
        )?;

        Command::cargo_bin("jd")?
            .args(["edit", "--last"])
            .env("JD_DIR", &jd_dir)
            .env("EDITOR", &editor)
            .assert()
            .success();

        // The editor must have been shown plaintext, not age ciphertext.
        let seen = fs::read_to_string(&seen_path)?;
        assert!(seen.contains("original secret"));
        assert!(!seen.contains("age-encryption.org"));

        // The note on disk must be re-encrypted with the edited content readable.
        let note_path = fs::read_dir(jd_dir.join("notebooks").join("default"))?
            .next()
            .unwrap()?
            .path();
        assert!(fs::read(&note_path)?.starts_with(b"age-encryption.org"));
        Command::cargo_bin("jd")?
            .args(["show", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("edited secret"));

        // No plaintext temp file may be left behind.
        let tmp_dir = jd_dir.join("tmp");
        if tmp_dir.exists() {
            assert_eq!(fs::read_dir(&tmp_dir)?.count(), 0);
        }
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn test_new_encrypted_note_editor_sees_template_plaintext() -> TestResult {
        let (temp_dir, jd_dir) = setup();
        init_encrypted(&jd_dir)?;

        let templates_dir = jd_dir.join("templates");
        fs::create_dir_all(&templates_dir)?;
        fs::write(templates_dir.join("default.md"), "TEMPLATE_MARKER")?;

        let seen_path = temp_dir.path().join("seen.txt");
        let editor = fake_editor(
            temp_dir.path(),
            &format!(
                "cp \"$1\" {seen}\nprintf 'typed in editor' > \"$1\"",
                seen = seen_path.display()
            ),
        )?;

        Command::cargo_bin("jd")?
            .arg("new")
            .env("JD_DIR", &jd_dir)
            .env("EDITOR", &editor)
            .assert()
            .success();

        let seen = fs::read_to_string(&seen_path)?;
        assert!(seen.contains("TEMPLATE_MARKER"));
        assert!(!seen.contains("age-encryption.org"));

        let note_path = fs::read_dir(jd_dir.join("notebooks").join("default"))?
            .next()
            .unwrap()?
            .path();
        assert!(
            fs::read(&note_path)?.starts_with(b"age-encryption.org"),
            "note saved from the editor must be encrypted on disk"
        );
        Command::cargo_bin("jd")?
            .args(["show", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("typed in editor"));
        Ok(())
    }

    #[test]
    fn test_zip_import_respects_encryption() -> TestResult {
        let (temp_dir, jd_dir) = setup();

        // Build a plaintext zip via export before enabling encryption.
        Command::cargo_bin("jd")?
            .arg("portable note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        let zip_path = temp_dir.path().join("imported.zip");
        Command::cargo_bin("jd")?
            .args(["export", "default", "--output"])
            .arg(&zip_path)
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        init_encrypted(&jd_dir)?;

        Command::cargo_bin("jd")?
            .arg("import")
            .arg(&zip_path)
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        let imported_dir = jd_dir.join("notebooks").join("imported");
        let note_path = fs::read_dir(&imported_dir)?.next().unwrap()?.path();
        assert!(
            fs::read(&note_path)?.starts_with(b"age-encryption.org"),
            "zip import must encrypt notes when encryption is enabled"
        );
        Command::cargo_bin("jd")?
            .args(["show", "--last", "--notebook", "imported"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("portable note"));
        Ok(())
    }

    #[test]
    fn test_export_warns_about_plaintext_when_encrypted() -> TestResult {
        let (temp_dir, jd_dir) = setup();
        init_encrypted(&jd_dir)?;

        Command::cargo_bin("jd")?
            .arg("a secret")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["export", "default", "--output"])
            .arg(temp_dir.path().join("out.zip"))
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stderr(predicate::str::contains("PLAINTEXT"));
        Ok(())
    }

    #[test]
    fn test_sync_never_stages_identity_or_config() -> TestResult {
        let (temp_dir, jd_dir) = setup();

        // A pre-existing repo (user ran `git init` themselves): no .gitignore.
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .current_dir(&jd_dir)
                .args(args)
                .output()
                .expect("git failed")
        };
        assert!(git(&["init"]).status.success());
        let remote = temp_dir.path().join("remote.git");
        assert!(std::process::Command::new("git")
            .args(["init", "--bare"])
            .arg(&remote)
            .output()?
            .status
            .success());
        assert!(git(&["remote", "add", "origin", remote.to_str().unwrap()])
            .status
            .success());

        init_encrypted(&jd_dir)?;
        Command::cargo_bin("jd")?
            .arg("a synced note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .arg("sync")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        let tracked = String::from_utf8(git(&["ls-files"]).stdout)?;
        assert!(
            !tracked.contains("identity.txt"),
            "identity.txt must never be committed by sync; tracked files:\n{tracked}"
        );
        assert!(
            !tracked.contains("config.toml"),
            "config.toml must never be committed by sync; tracked files:\n{tracked}"
        );
        assert!(tracked.contains("notebooks/"));
        Ok(())
    }

    #[test]
    fn test_init_git_on_existing_repo_adds_gitignore() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        assert!(std::process::Command::new("git")
            .current_dir(&jd_dir)
            .arg("init")
            .output()?
            .status
            .success());

        Command::cargo_bin("jd")?
            .args(["init", "--git"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("Updated .gitignore"));

        let gitignore = fs::read_to_string(jd_dir.join(".gitignore"))?;
        assert!(gitignore.contains("identity.txt"));
        assert!(gitignore.contains("config.toml"));
        Ok(())
    }
}

// Tests that no user-supplied name can escape the notebooks directory.
#[cfg(test)]
mod path_validation {
    use super::*;

    fn create_note(jd_dir: &PathBuf, message: &str) -> TestResult {
        Command::cargo_bin("jd")?
            .arg(message)
            .env("JD_DIR", jd_dir)
            .assert()
            .success();
        Ok(())
    }

    #[test]
    fn test_rename_cannot_escape_notebook() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        create_note(&jd_dir, "escape attempt")?;

        Command::cargo_bin("jd")?
            .args(["rename", "--last", "../escaped-note"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .failure()
            .stderr(predicate::str::contains("Invalid name"));

        assert!(!jd_dir.join("notebooks").join("escaped-note.md").exists());
        // The original note is untouched.
        assert_eq!(
            fs::read_dir(jd_dir.join("notebooks").join("default"))?.count(),
            1
        );
        Ok(())
    }

    #[test]
    fn test_move_cannot_escape_notebooks_dir() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        create_note(&jd_dir, "escape attempt")?;

        Command::cargo_bin("jd")?
            .args(["move", "--last", "../.."])
            .env("JD_DIR", &jd_dir)
            .assert()
            .failure()
            .stderr(predicate::str::contains("Invalid destination"));

        assert_eq!(
            fs::read_dir(jd_dir.join("notebooks").join("default"))?.count(),
            1
        );
        Ok(())
    }

    #[test]
    fn test_active_notebook_env_var_is_validated() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("list")
            .env("JD_DIR", &jd_dir)
            .env("JD_ACTIVE_NOTEBOOK", "../..")
            .assert()
            .failure()
            .stderr(predicate::str::contains("Invalid notebook name"));
        Ok(())
    }

    #[test]
    fn test_notebook_flag_is_validated() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .args(["list", "--notebook", "../evil"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .failure()
            .stderr(predicate::str::contains("Invalid notebook name"));
        Ok(())
    }

    #[test]
    fn test_json_import_rejects_traversal_filenames() -> TestResult {
        let (temp_dir, jd_dir) = setup();

        let payload = r#"{"notebook_name":"evil","jots":[{"filename":"../../../pwned.md","content":"escaped!"}]}"#;
        let payload_path = temp_dir.path().join("payload.json");
        fs::write(&payload_path, payload)?;

        Command::cargo_bin("jd")?
            .arg("import")
            .arg(&payload_path)
            .env("JD_DIR", &jd_dir)
            .assert()
            .failure()
            .stderr(predicate::str::contains("Invalid filename"));

        assert!(!jd_dir.join("pwned.md").exists());
        assert!(!temp_dir.path().join("pwned.md").exists());
        Ok(())
    }

    #[test]
    fn test_json_import_rejects_traversal_notebook_name() -> TestResult {
        let (temp_dir, jd_dir) = setup();

        let payload =
            r#"{"notebook_name":"../outside","jots":[{"filename":"a.md","content":"x"}]}"#;
        let payload_path = temp_dir.path().join("payload.json");
        fs::write(&payload_path, payload)?;

        Command::cargo_bin("jd")?
            .arg("import")
            .arg(&payload_path)
            .env("JD_DIR", &jd_dir)
            .assert()
            .failure()
            .stderr(predicate::str::contains("Invalid notebook name"));

        assert!(!jd_dir.join("outside").exists());
        Ok(())
    }
}

// Regression tests for data-corruption bugs.
#[cfg(test)]
mod corruption_regressions {
    use super::*;

    /// Prepending to a note WITH frontmatter must not place text on the
    /// closing `---` delimiter line (regression: `---new` corruption).
    #[test]
    fn test_prepend_preserves_frontmatter_block() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("hello body")
            .args(["--tags", "rust"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["prepend", "--last=1", "NEWLINE"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        let note_path = fs::read_dir(jd_dir.join("notebooks").join("default"))?
            .next()
            .unwrap()?
            .path();
        let raw = fs::read_to_string(&note_path)?;

        // The closing delimiter must still sit alone on its own line.
        assert!(
            raw.contains("\n+++\n"),
            "closing frontmatter delimiter was corrupted:\n{raw}"
        );
        assert!(
            !raw.contains("+++NEWLINE"),
            "text landed on the delimiter:\n{raw}"
        );

        // The prepended text must be the first body line.
        Command::cargo_bin("jd")?
            .args(["show", "--last", "--raw"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::starts_with("NEWLINE\nhello body"));

        // And the note must still parse with its tags intact.
        Command::cargo_bin("jd")?
            .args(["tags", "rust"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("NEWLINE"));
        Ok(())
    }

    /// `property set`/`delete` must refuse the struct-owned frontmatter keys;
    /// previously `property set tags x` made the note (and `jd list`)
    /// unparseable.
    #[test]
    fn test_property_set_rejects_reserved_keys() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("prop test")
            .args(["--tags", "rust"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        for key in ["tags", "pinned"] {
            Command::cargo_bin("jd")?
                .args(["property", "set", "--last=1", key, "oops"])
                .env("JD_DIR", &jd_dir)
                .assert()
                .failure()
                .stderr(predicate::str::contains("managed by jd"));

            Command::cargo_bin("jd")?
                .args(["property", "delete", "--last=1", key])
                .env("JD_DIR", &jd_dir)
                .assert()
                .failure()
                .stderr(predicate::str::contains("managed by jd"));
        }

        // The note must still list fine with its tags intact.
        Command::cargo_bin("jd")?
            .arg("list")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("prop test"));
        Ok(())
    }
}

// Robustness regressions: shell panic, foreign-file resilience, ordering.
#[cfg(test)]
mod robustness {
    use super::*;

    /// Typing `shell` inside the shell must not panic (previously hit
    /// `unreachable!()` at the top-level command dispatcher).
    #[test]
    fn test_nested_shell_command_does_not_panic() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("shell")
            .env("JD_DIR", &jd_dir)
            .write_stdin("shell\nexit\n")
            .assert()
            .success()
            .stdout(predicate::str::contains("Already in the jd shell"))
            .stderr(predicate::str::contains("panic").not());
        Ok(())
    }

    /// A stray non-Markdown file in a notebook must not break commands that
    /// scan the whole directory.
    #[test]
    fn test_foreign_file_does_not_break_list() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let entries_dir = jd_dir.join("notebooks").join("default");

        Command::cargo_bin("jd")?
            .arg("a real note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        fs::write(entries_dir.join(".DS_Store"), [0xff, 0xfe, 0x00, 0x01])?;
        fs::create_dir(entries_dir.join("a_subdir"))?;

        Command::cargo_bin("jd")?
            .arg("list")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("a real note"));

        Command::cargo_bin("jd")?
            .arg("find")
            .arg("real")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("a real note"));
        Ok(())
    }

    /// A note whose frontmatter fails to parse should be skipped with a
    /// warning, not abort the whole command (regression for the
    /// `property set tags` corruption class of bug).
    #[test]
    fn test_unparseable_note_is_skipped_with_warning() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let entries_dir = jd_dir.join("notebooks").join("default");

        Command::cargo_bin("jd")?
            .arg("a good note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        fs::write(
            entries_dir.join("2020-01-01-000000.md"),
            "---\ntags = \"not-an-array\"\n---\n\nbroken\n",
        )?;

        Command::cargo_bin("jd")?
            .arg("list")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("a good note"))
            .stderr(predicate::str::contains("Warning: skipping"));
        Ok(())
    }

    /// Same-second collision suffixes must sort after their base file, so
    /// `--last` selects the actually-most-recent note.
    #[test]
    fn test_last_selects_true_latest_on_same_second_collision() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let entries_dir = jd_dir.join("notebooks").join("default");
        fs::create_dir_all(&entries_dir)?;

        fs::write(entries_dir.join("2026-01-01-120000.md"), "first")?;
        fs::write(
            entries_dir.join("2026-01-01-120000-1.md"),
            "second (collision)",
        )?;

        Command::cargo_bin("jd")?
            .args(["show", "--last", "--raw"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("second (collision)"));
        Ok(())
    }

    /// A note ID must only strip a trailing `.md`, not every occurrence.
    #[test]
    fn test_id_only_strips_trailing_md_suffix() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let entries_dir = jd_dir.join("notebooks").join("default");
        fs::create_dir_all(&entries_dir)?;
        fs::write(entries_dir.join("my.md-ideas.md"), "content")?;

        Command::cargo_bin("jd")?
            .args(["show", "my.md-ideas"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("content"));
        Ok(())
    }
    /// `list --count N` must keep the N *newest* notes, not the N oldest —
    /// truncating an already-ascending-sorted list without reversing first
    /// silently returned the wrong end of the list.
    #[test]
    fn test_list_count_keeps_newest_notes() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let entries_dir = jd_dir.join("notebooks").join("default");
        fs::create_dir_all(&entries_dir)?;

        fs::write(entries_dir.join("2026-01-01-090000.md"), "oldest")?;
        fs::write(entries_dir.join("2026-01-02-090000.md"), "middle")?;
        fs::write(entries_dir.join("2026-01-03-090000.md"), "newest")?;

        Command::cargo_bin("jd")?
            .args(["list", "2"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("newest"))
            .stdout(predicate::str::contains("middle"))
            .stdout(predicate::str::contains("oldest").not());
        Ok(())
    }
}

// Regression tests for the WI5 refactor: --format ValueEnum and the
// flattened id/last target structs must preserve exact CLI behavior.
#[cfg(test)]
mod refactor_regressions {
    use super::*;

    /// An unrecognized --format value must be a hard clap error, not a
    /// silent fallback to human-readable output.
    #[test]
    fn test_invalid_format_is_a_hard_error() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("a note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["list", "--format", "yaml"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .failure()
            .stderr(predicate::str::contains("invalid value"));
        Ok(())
    }

    /// The flattened target structs must still accept both an ID prefix
    /// and `--last` across the three distinct CLI shapes (positional,
    /// --id, --id-prefix).
    #[test]
    fn test_target_flags_work_across_all_shapes() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("target test")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // Positional shape: pin/edit/show/delete.
        Command::cargo_bin("jd")?
            .args(["pin", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // --id/-i shape: append/prepend/move/rename/property.
        Command::cargo_bin("jd")?
            .args(["append", "--last", "more text"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        Command::cargo_bin("jd")?
            .args(["property", "set", "--last", "key", "value"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // --id-prefix/-p shape: tag add/remove/set.
        Command::cargo_bin("jd")?
            .args(["tag", "add", "--last", "urgent"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // --raw strips frontmatter, so check the body and the metadata
        // (pin/tag state) through their own commands.
        Command::cargo_bin("jd")?
            .args(["show", "--last", "--raw"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("more text"));

        Command::cargo_bin("jd")?
            .args(["list", "--pinned"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("target test"));

        Command::cargo_bin("jd")?
            .args(["tags", "urgent"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("target test"));

        Command::cargo_bin("jd")?
            .args(["property", "get", "--last", "key"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("value"));
        Ok(())
    }
}

// Regression test for the WI6 crypto-state caching: a long-lived process
// (the interactive shell) must not keep using a stale encryption state
// after `init --encrypt` runs mid-session.
#[cfg(test)]
mod crypto_cache_regressions {
    use super::*;
    use std::io::Write;
    use std::process::Stdio;

    #[test]
    fn test_shell_picks_up_encryption_enabled_mid_session() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_jd"));
        cmd.arg("shell")
            .env("JD_DIR", &jd_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());

        let mut process = cmd.spawn()?;
        {
            let stdin = process.stdin.as_mut().expect("Failed to open stdin");
            // 1. A plaintext note before encryption is enabled.
            stdin.write_all(b"note before encryption\n")?;
            // 2. Enable encryption mid-session, in the same process.
            stdin.write_all(b"init --encrypt\n")?;
            // 3. A note after encryption is enabled — must be encrypted on
            // disk, not silently plaintext due to a stale cached config.
            stdin.write_all(b"note after encryption\n")?;
            stdin.write_all(b"exit\n")?;
        }
        let output = process.wait_with_output()?;
        assert!(output.status.success());

        let entries_dir = jd_dir.join("notebooks").join("default");
        let notes: Vec<_> = fs::read_dir(&entries_dir)?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .collect();
        assert_eq!(notes.len(), 2, "expected exactly two notes");

        // Both notes were written in the same single-threaded shell process,
        // synchronously, one command at a time — the shell never processes
        // two lines concurrently, so which physical file ended up "first" on
        // disk (same-second filenames don't sort in creation order; see
        // test_same_second_no_collision) doesn't matter here. What matters
        // is that exactly one of the two got encrypted: the one written
        // after `init --encrypt`. If the cache went stale, either note would
        // still see the pre-encryption state and neither would be encrypted.
        let encrypted_count = notes
            .iter()
            .filter(|p| fs::read(p).unwrap().starts_with(b"age-encryption.org"))
            .count();
        assert_eq!(
            encrypted_count, 1,
            "expected exactly one of the two notes to be encrypted (the one written \
             after `init --encrypt`); a stale cached config would leave both plaintext"
        );
        Ok(())
    }
}

// Regression test for WI6: `jd show` must not emit ANSI escapes when stdout
// isn't a terminal (e.g. piped into `less` or redirected to a file).
#[cfg(test)]
mod show_output_regressions {
    use super::*;

    #[test]
    fn test_show_no_color_escapes_when_piped() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("a plain note")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        // assert_cmd captures stdout via a pipe, so stdout is never a tty —
        // this exercises the same path a real `jd show X | less` would take.
        let output = Command::cargo_bin("jd")?
            .args(["show", "--last"])
            .env("JD_DIR", &jd_dir)
            .output()?;
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout)?;
        assert!(
            !stdout.contains('\x1b'),
            "piped `show` output must not contain ANSI escapes:\n{stdout:?}"
        );
        assert!(stdout.contains("a plain note"));
        Ok(())
    }
}

// Regression tests for the WI7 frontmatter delimiter change: new notes use
// `+++` (the Hugo/TOML convention, unambiguous to external tools), but notes
// written with the legacy `---` delimiter must keep working indefinitely.
#[cfg(test)]
mod frontmatter_fence_regressions {
    use super::*;

    #[test]
    fn test_new_notes_use_plus_fence() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("a new note")
            .args(["--tags", "rust"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        let note_path = fs::read_dir(jd_dir.join("notebooks").join("default"))?
            .next()
            .unwrap()?
            .path();
        let raw = fs::read_to_string(&note_path)?;
        assert!(
            raw.starts_with("+++\n"),
            "new notes must open with the +++ fence:\n{raw}"
        );
        assert!(
            !raw.starts_with("---"),
            "new notes must not use ---:\n{raw}"
        );
        Ok(())
    }

    #[test]
    fn test_legacy_dash_fence_notes_remain_readable() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let entries_dir = jd_dir.join("notebooks").join("default");
        fs::create_dir_all(&entries_dir)?;

        // Hand-write a note in the pre-migration --- format, as if it had
        // been created by an older jd version.
        fs::write(
            entries_dir.join("2025-01-01-090000.md"),
            "---\ntags = [\"legacy\"]\npinned = true\n---\n\nold-format body\n",
        )?;

        Command::cargo_bin("jd")?
            .arg("list")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("old-format body"));

        Command::cargo_bin("jd")?
            .args(["tags", "legacy"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("old-format body"));

        Command::cargo_bin("jd")?
            .args(["show", "--last", "--raw"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("old-format body"))
            .stdout(predicate::str::contains("tags =").not());
        Ok(())
    }

    #[test]
    fn test_legacy_dash_fence_note_migrates_to_plus_fence_on_write() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let entries_dir = jd_dir.join("notebooks").join("default");
        fs::create_dir_all(&entries_dir)?;

        fs::write(
            entries_dir.join("2025-01-01-090000.md"),
            "---\ntags = [\"legacy\"]\n---\n\nold-format body\n",
        )?;

        Command::cargo_bin("jd")?
            .args(["tag", "add", "--last", "migrated"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        let raw = fs::read_to_string(entries_dir.join("2025-01-01-090000.md"))?;
        assert!(
            raw.starts_with("+++\n"),
            "rewriting a legacy note must migrate it to the +++ fence:\n{raw}"
        );
        assert!(raw.contains("migrated"));
        assert!(raw.contains("old-format body"));
        Ok(())
    }
}

// Tests for the `jd done` command (mark a task complete).
#[cfg(test)]
mod done_command {
    use super::*;

    #[test]
    fn test_done_marks_first_incomplete_task() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .args(["task", "buy milk"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["show", "--last", "--raw"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("- [ ] buy milk"));

        Command::cargo_bin("jd")?
            .args(["done", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("Marked a task as done"));

        Command::cargo_bin("jd")?
            .args(["show", "--last", "--raw"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("- [x] buy milk"))
            .stdout(predicate::str::contains("- [ ]").not());
        Ok(())
    }

    #[test]
    fn test_done_reports_when_no_incomplete_tasks() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("just a plain note, not a task")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["done", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success()
            .stdout(predicate::str::contains("No incomplete tasks found"));
        Ok(())
    }

    #[test]
    fn test_done_preserves_multiline_task_indentation() -> TestResult {
        let (_temp_dir, jd_dir) = setup();

        Command::cargo_bin("jd")?
            .arg("task")
            .arg("line 1\nline 2")
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        Command::cargo_bin("jd")?
            .args(["done", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        let entries_dir = jd_dir.join("notebooks").join("default");
        let content = fs::read_to_string(fs::read_dir(&entries_dir)?.next().unwrap()?.path())?;
        assert!(
            content.contains("- [x] line 1\n      line 2"),
            "continuation line indentation must be preserved:\n{content}"
        );
        Ok(())
    }

    #[test]
    fn test_done_only_touches_first_of_several_tasks() -> TestResult {
        let (_temp_dir, jd_dir) = setup();
        let entries_dir = jd_dir.join("notebooks").join("default");
        fs::create_dir_all(&entries_dir)?;
        fs::write(
            entries_dir.join("2026-01-01-090000.md"),
            "- [ ] first task\n- [ ] second task\n",
        )?;

        Command::cargo_bin("jd")?
            .args(["done", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();

        let content = fs::read_to_string(entries_dir.join("2026-01-01-090000.md"))?;
        assert!(content.contains("- [x] first task"));
        assert!(content.contains("- [ ] second task"));

        // Running it again completes the remaining task.
        Command::cargo_bin("jd")?
            .args(["done", "--last"])
            .env("JD_DIR", &jd_dir)
            .assert()
            .success();
        let content = fs::read_to_string(entries_dir.join("2026-01-01-090000.md"))?;
        assert!(content.contains("- [x] first task"));
        assert!(content.contains("- [x] second task"));
        Ok(())
    }
}

mod storage_regressions {
    use super::*;
    use std::collections::HashSet;
    use std::sync::{Arc, Barrier};

    #[test]
    fn concurrent_captures_retain_every_payload() -> TestResult {
        for encrypted in [false, true] {
            let (_temp, root) = setup();
            if encrypted {
                Command::cargo_bin("jd")?
                    .env("JD_DIR", &root)
                    .args(["init", "--encrypt"])
                    .assert()
                    .success();
            }
            let barrier = Arc::new(Barrier::new(24));
            let threads: Vec<_> = (0..24)
                .map(|i| {
                    let root = root.clone();
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        Command::cargo_bin("jd")
                            .unwrap()
                            .env("JD_DIR", root)
                            .arg(format!("payload-{i}"))
                            .assert()
                            .success();
                    })
                })
                .collect();
            for thread in threads {
                thread.join().expect("capture thread failed");
            }
            let output = Command::cargo_bin("jd")?
                .env("JD_DIR", &root)
                .args(["list", "100", "--format", "json"])
                .output()?;
            assert!(output.status.success());
            let notes: serde_json::Value = serde_json::from_slice(&output.stdout)?;
            let contents: HashSet<_> = notes
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n["content"].as_str().unwrap())
                .collect();
            assert_eq!(contents.len(), 24);
            for i in 0..24 {
                assert!(contents.contains(format!("payload-{i}").as_str()));
            }
        }
        Ok(())
    }

    #[test]
    fn concurrent_daily_appends_retain_every_message() -> TestResult {
        let (_temp, root) = setup();
        let barrier = Arc::new(Barrier::new(24));
        let threads: Vec<_> = (0..24)
            .map(|i| {
                let root = root.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    Command::cargo_bin("jd")
                        .unwrap()
                        .env("JD_DIR", root)
                        .args(["daily", &format!("message-{i}")])
                        .assert()
                        .success();
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("append thread failed");
        }
        let output = Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .args(["show", "--last", "--raw"])
            .output()?;
        let body = String::from_utf8(output.stdout)?;
        let lines: HashSet<_> = body.lines().collect();
        for i in 0..24 {
            assert!(lines.contains(format!("message-{i}").as_str()));
        }
        Ok(())
    }
}

#[cfg(unix)]
mod private_editor_regressions {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn editor_copy_stays_outside_journal_and_sync() -> TestResult {
        let (outer, _) = setup();
        let root = outer.path().join("journal");
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap()
        };
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .args(["init", "--git", "--encrypt"])
            .assert()
            .success();
        assert!(git(&["config", "user.name", "Audit"]).status.success());
        assert!(git(&["config", "user.email", "audit@example.invalid"])
            .status
            .success());
        assert!(git(&["config", "commit.gpgsign", "false"]).status.success());
        let remote = outer.path().join("remote.git");
        assert!(std::process::Command::new("git")
            .args(["init", "--bare"])
            .arg(&remote)
            .output()?
            .status
            .success());
        assert!(git(&["remote", "add", "origin", remote.to_str().unwrap()])
            .status
            .success());
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .arg("private payload")
            .assert()
            .success();
        fs::create_dir_all(root.join("tmp"))?;
        fs::write(root.join("tmp/legacy.md"), "old plaintext")?;
        fs::write(root.join("history.txt"), "old history")?;
        assert!(git(&["add", "--force", "tmp/legacy.md", "history.txt"])
            .status
            .success());
        let editor = outer.path().join("editor");
        fs::write(
            &editor,
            "#!/bin/sh\nprintf '%s' \"$1\" > \"$JD_TEST_SEEN\"\n\"$JD_TEST_BIN\" sync\n",
        )?;
        fs::set_permissions(&editor, fs::Permissions::from_mode(0o700))?;
        let seen = outer.path().join("seen");
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .env("TMPDIR", root.join("tmp"))
            .env("EDITOR", editor)
            .env("JD_TEST_BIN", env!("CARGO_BIN_EXE_jd"))
            .env("JD_TEST_SEEN", &seen)
            .args(["edit", "--last"])
            .assert()
            .success();
        let work_path = PathBuf::from(fs::read_to_string(seen)?);
        assert!(!work_path.starts_with(root.canonicalize()?));
        assert!(!work_path.exists());
        let tracked = String::from_utf8(git(&["ls-files"]).stdout)?;
        for private in [
            "tmp/",
            "history.txt",
            ".jd.lock",
            "identity.txt",
            "config.toml",
        ] {
            assert!(!tracked.contains(private), "{tracked}");
        }
        assert!(root.join("tmp/legacy.md").exists());
        assert!(root.join("history.txt").exists());
        Ok(())
    }

    #[test]
    fn editor_conflict_retains_work_without_overwriting_note() -> TestResult {
        let (outer, root) = setup();
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .arg("original")
            .assert()
            .success();
        let editor = outer.path().join("editor");
        fs::write(&editor, "#!/bin/sh\nprintf '%s' \"$1\" > \"$JD_TEST_SEEN\"\nprintf 'my edit' > \"$1\"\n\"$JD_TEST_BIN\" append --last concurrent\n")?;
        fs::set_permissions(&editor, fs::Permissions::from_mode(0o700))?;
        let seen = outer.path().join("seen");
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .env("EDITOR", editor)
            .env("JD_TEST_BIN", env!("CARGO_BIN_EXE_jd"))
            .env("JD_TEST_SEEN", &seen)
            .args(["edit", "--last"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "Note changed while the editor was open",
            ));
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .args(["show", "--last"])
            .assert()
            .success()
            .stdout("original\nconcurrent\n");
        let retained = PathBuf::from(fs::read_to_string(seen)?);
        assert_eq!(fs::read_to_string(&retained)?, "my edit");
        assert_eq!(fs::metadata(&retained)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(retained.parent().unwrap())?
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        fs::remove_dir_all(retained.parent().unwrap())?;
        Ok(())
    }
}

mod history_regressions {
    use super::*;

    #[test]
    fn plaintext_history_is_journal_specific_and_private() -> TestResult {
        let (_temp, root) = setup();
        let (_other, other) = setup();
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .arg("shell")
            .write_stdin("history marker\nexit\n")
            .assert()
            .success();
        assert!(fs::read_to_string(root.join("history.txt"))?.contains("history marker"));
        Command::cargo_bin("jd")?
            .env("JD_DIR", &other)
            .arg("shell")
            .write_stdin("exit\n")
            .assert()
            .success();
        assert!(!fs::read_to_string(other.join("history.txt"))?.contains("history marker"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(root.join("history.txt"))?.permissions().mode() & 0o777,
                0o600
            );
        }
        Ok(())
    }

    #[test]
    fn encryption_never_persists_shell_input() -> TestResult {
        for enabled_before_start in [false, true] {
            let (_temp, root) = setup();
            if enabled_before_start {
                Command::cargo_bin("jd")?
                    .env("JD_DIR", &root)
                    .args(["init", "--encrypt"])
                    .assert()
                    .success();
            }
            Command::cargo_bin("jd")?
                .env("JD_DIR", &root)
                .arg("shell")
                .write_stdin("init --encrypt\nprivate marker\ndecrypt --force\nexit\n")
                .assert()
                .success();
            assert!(
                !root.join("history.txt").exists(),
                "session must remain memory-only after decrypt"
            );
        }
        Ok(())
    }
}

#[test]
fn sync_retries_failed_push_without_new_changes() -> TestResult {
    let (temp, _) = setup();
    let root = temp.path().join("journal");
    Command::cargo_bin("jd")?
        .env("JD_DIR", &root)
        .args(["init", "--git"])
        .assert()
        .success();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap()
    };
    for (key, value) in [
        ("user.name", "Audit"),
        ("user.email", "audit@example.invalid"),
        ("commit.gpgsign", "false"),
    ] {
        assert!(git(&["config", key, value]).status.success());
    }
    Command::cargo_bin("jd")?
        .env("JD_DIR", &root)
        .arg("pending push")
        .assert()
        .success();
    Command::cargo_bin("jd")?
        .env("JD_DIR", &root)
        .arg("sync")
        .assert()
        .failure();
    let commit = git(&["rev-parse", "HEAD"]).stdout;
    let remote = temp.path().join("remote.git");
    assert!(std::process::Command::new("git")
        .args(["init", "--bare"])
        .arg(&remote)
        .output()?
        .status
        .success());
    assert!(git(&["remote", "add", "origin", remote.to_str().unwrap()])
        .status
        .success());
    Command::cargo_bin("jd")?
        .env("JD_DIR", &root)
        .arg("sync")
        .assert()
        .success();
    assert_eq!(git(&["rev-parse", "HEAD"]).stdout, commit);
    let remote_refs = std::process::Command::new("git")
        .arg("-C")
        .arg(&remote)
        .arg("show-ref")
        .output()?;
    assert!(remote_refs.status.success());
    assert!(String::from_utf8(remote_refs.stdout)?.contains(String::from_utf8(commit)?.trim()));
    Ok(())
}

#[test]
fn metadata_edits_preserve_exact_body_suffix() -> TestResult {
    for fence in ["+++", "---"] {
        for body in ["\n    code\n\n", "\r\n\r\n\tcode  \r\n", "    code", "\n"] {
            let (_temp, root) = setup();
            let note = root.join("notebooks/default/example.md");
            fs::write(
                &note,
                format!("{fence}\r\ntitle = \"Old\"\r\n{fence}\r\n{body}"),
            )?;
            for args in [
                vec!["pin", "--last"],
                vec!["tag", "add", "--last", "tag"],
                vec!["property", "set", "--last", "key", "value"],
                vec!["rename", "--last", "renamed"],
            ] {
                Command::cargo_bin("jd")?
                    .env("JD_DIR", &root)
                    .args(args)
                    .assert()
                    .success();
                let path = if note.exists() {
                    note.clone()
                } else {
                    root.join("notebooks/default/renamed.md")
                };
                let raw = fs::read_to_string(path)?;
                let suffix = raw
                    .strip_prefix("+++\n")
                    .unwrap()
                    .split_once("+++\n")
                    .unwrap()
                    .1;
                assert_eq!(suffix, body);
            }
        }
    }
    Ok(())
}

#[test]
fn fence_prefixes_in_plain_markdown_are_not_frontmatter() -> TestResult {
    let (_temp, root) = setup();
    let content = "++++ heading\nordinary content\n+++not a fence\n";
    fs::write(root.join("notebooks/default/example.md"), content)?;
    Command::cargo_bin("jd")?
        .env("JD_DIR", &root)
        .args(["show", "--last", "--raw"])
        .assert()
        .success()
        .stdout(content);
    Ok(())
}

#[test]
fn unicode_names_and_large_suffixes_remain_usable() -> TestResult {
    let (_temp, root) = setup();
    for filename in [
        "日本語のメモ.md",
        "éééa-1.md",
        "2026-12-02-120000-4294967295.md",
        "ordinary.md",
    ] {
        fs::write(root.join("notebooks/default").join(filename), "body")?;
    }
    for args in [
        vec!["list", "100"],
        vec!["week"],
        vec!["on", "2026-12-01..2026-12-31"],
        vec!["show", "éééa"],
    ] {
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .args(args)
            .assert()
            .success();
    }
    Ok(())
}

mod transactional_import_regressions {
    use super::*;
    use std::io::Write;

    #[test]
    fn zip_import_rejects_collisions_and_rolls_back_bad_content() -> TestResult {
        for entries in [
            vec![
                ("a/note.md", b"first".as_slice()),
                ("b/note.md", b"second".as_slice()),
            ],
            vec![("note.md", b"first".as_slice()), ("bad.md", &[0xff])],
            vec![("../escape.md", b"bad".as_slice())],
        ] {
            let (temp, root) = setup();
            let archive = temp.path().join("imported.zip");
            let mut zip = zip::ZipWriter::new(fs::File::create(&archive)?);
            for (name, bytes) in entries {
                zip.start_file(name, zip::write::SimpleFileOptions::default())?;
                zip.write_all(bytes)?;
            }
            zip.finish()?;
            Command::cargo_bin("jd")?
                .env("JD_DIR", &root)
                .arg("import")
                .arg(&archive)
                .assert()
                .failure();
            assert!(!root.join("notebooks/imported").exists());
            assert!(!fs::read_dir(&root)?.any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".jd-import-")));
            let mut zip = zip::ZipWriter::new(fs::File::create(&archive)?);
            zip.start_file("nested/good.md", zip::write::SimpleFileOptions::default())?;
            zip.write_all(b"repaired")?;
            zip.finish()?;
            Command::cargo_bin("jd")?
                .env("JD_DIR", &root)
                .arg("import")
                .arg(&archive)
                .assert()
                .success();
            assert_eq!(
                fs::read_to_string(root.join("notebooks/imported/good.md"))?,
                "repaired"
            );
        }
        Ok(())
    }

    #[test]
    fn json_import_rejects_duplicates_without_publishing() -> TestResult {
        let (temp, root) = setup();
        let file = temp.path().join("input.json");
        fs::write(
            &file,
            r#"{"notebook_name":"imported","jots":[{"filename":"a.md","content":"first"},{"filename":"a.md","content":"second"}]}"#,
        )?;
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .arg("import")
            .arg(file)
            .assert()
            .failure()
            .stderr(predicate::str::contains("Duplicate destination"));
        assert!(!root.join("notebooks/imported").exists());
        Ok(())
    }
}

mod doctor_regressions {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn snapshot(root: &Path) -> std::io::Result<BTreeMap<PathBuf, Vec<u8>>> {
        fn walk(
            root: &Path,
            path: &Path,
            out: &mut BTreeMap<PathBuf, Vec<u8>>,
        ) -> std::io::Result<()> {
            for entry in fs::read_dir(path)? {
                let path = entry?.path();
                if path.is_dir() {
                    walk(root, &path, out)?;
                } else {
                    out.insert(path.strip_prefix(root).unwrap().into(), fs::read(path)?);
                }
            }
            Ok(())
        }
        let mut result = BTreeMap::new();
        walk(root, root, &mut result)?;
        Ok(result)
    }

    fn assert_snapshot_unchanged(
        before: BTreeMap<PathBuf, Vec<u8>>,
        after: BTreeMap<PathBuf, Vec<u8>>,
    ) {
        let changed: std::collections::BTreeSet<_> = before
            .keys()
            .chain(after.keys())
            .filter(|path| before.get(*path) != after.get(*path))
            .cloned()
            .collect();
        assert!(
            changed.is_empty(),
            "doctor changed these paths: {changed:?}"
        );
    }

    #[test]
    fn doctor_does_not_initialize_or_migrate() -> TestResult {
        let (temp, _) = setup();
        let missing = temp.path().join("missing");
        Command::cargo_bin("jd")?
            .env("JD_DIR", &missing)
            .arg("doctor")
            .assert()
            .code(1);
        assert!(!missing.exists());
        let legacy = temp.path().join("legacy");
        fs::create_dir_all(legacy.join("entries"))?;
        fs::write(legacy.join("entries/note.md"), "body")?;
        let before = snapshot(&legacy)?;
        Command::cargo_bin("jd")?
            .env("JD_DIR", &legacy)
            .arg("doctor")
            .assert()
            .code(1)
            .stdout(predicate::str::contains("legacy_layout"));
        assert_snapshot_unchanged(before, snapshot(&legacy)?);
        assert!(!legacy.join("notebooks").exists());
        Ok(())
    }

    #[test]
    fn doctor_reports_problems_without_leaking_contents_or_writing() -> TestResult {
        let (_temp, root) = setup();
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .args(["init", "--encrypt"])
            .assert()
            .success();
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .arg("secret note marker")
            .assert()
            .success();
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .arg("doctor")
            .assert()
            .success();
        fs::write(
            root.join("notebooks/default/bad.md"),
            "+++\nSECRET_INVALID_TOML\n+++\nbody",
        )?;
        fs::create_dir(root.join("tmp"))?;
        fs::write(root.join("tmp/leftover.md"), "SECRET_TEMP_CONTENT")?;
        fs::write(root.join("history.txt"), "SECRET_HISTORY")?;
        fs::write(
            root.join("config.toml"),
            "recipient = \"invalid-recipient\"",
        )?;
        let before = snapshot(&root)?;
        let output = Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .args(["doctor", "--format", "json"])
            .assert()
            .code(1)
            .get_output()
            .stdout
            .clone();
        let report: serde_json::Value = serde_json::from_slice(&output)?;
        let codes: Vec<_> = report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["code"].as_str().unwrap())
            .collect();
        for code in [
            "invalid_recipient",
            "key_mismatch",
            "plaintext_temporary_files",
            "plaintext_history",
            "malformed_note",
        ] {
            assert!(codes.contains(&code), "missing {code}");
        }
        assert!(!String::from_utf8(output)?.contains("SECRET"));
        assert_snapshot_unchanged(before, snapshot(&root)?);
        Ok(())
    }

    #[test]
    fn doctor_reports_unpushed_commits_without_touching_git() -> TestResult {
        let (temp, _) = setup();
        let root = temp.path().join("journal");
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .arg("init")
            .assert()
            .success();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&["init"]).status.success());
        // Configure before the first commit: new Git versions can detach
        // maintenance, which would race a filesystem snapshot independently
        // of the doctor command under test.
        for (key, value) in [
            ("maintenance.auto", "false"),
            ("gc.auto", "0"),
            ("user.name", "Audit"),
            ("user.email", "audit@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            assert!(git(&["config", key, value]).status.success());
        }
        let remote = temp.path().join("remote.git");
        assert!(std::process::Command::new("git")
            .args(["init", "--bare"])
            .arg(&remote)
            .output()?
            .status
            .success());
        assert!(git(&["remote", "add", "origin", remote.to_str().unwrap()])
            .status
            .success());
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .arg("sync")
            .assert()
            .success();
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .arg("pending")
            .assert()
            .success();
        assert!(git(&["add", "notebooks"]).status.success());
        assert!(git(&["commit", "-m", "pending"]).status.success());
        let before = snapshot(&root)?;
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .arg("doctor")
            .assert()
            .code(1)
            .stdout(predicate::str::contains("unpushed_commits"));
        assert_snapshot_unchanged(before, snapshot(&root)?);
        Ok(())
    }

    #[test]
    fn doctor_distinguishes_inspection_errors() -> TestResult {
        let (_temp, root) = setup();
        fs::create_dir(root.join("config.toml"))?;
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .arg("doctor")
            .assert()
            .code(2)
            .stdout(predicate::str::contains("inspection_failed"));
        Ok(())
    }
}

#[test]
fn legacy_age_notes_remain_readable_after_crypto_upgrade() -> TestResult {
    let (_temp, root) = setup();
    fs::write(
        root.join("identity.txt"),
        include_bytes!("fixtures/legacy-age-identity.txt"),
    )?;
    fs::write(
        root.join("notebooks/default/legacy.md"),
        include_bytes!("fixtures/legacy-age-note.age"),
    )?;
    Command::cargo_bin("jd")?
        .env("JD_DIR", &root)
        .args(["show", "--last"])
        .assert()
        .success()
        .stdout("Compatibility fixture from age 0.10.1");
    Command::cargo_bin("jd")?
        .env("JD_DIR", &root)
        .args(["decrypt", "--force"])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(root.join("notebooks/default/legacy.md"))?,
        "Compatibility fixture from age 0.10.1"
    );
    Ok(())
}

#[test]
#[cfg(unix)]
fn concurrent_editors_with_same_filename_keep_notebooks_separate() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command as ProcessCommand, Stdio};
    let (temp, _) = setup();
    let root = temp.path().join("journal");
    Command::cargo_bin("jd")?
        .env("JD_DIR", &root)
        .args(["init", "--encrypt"])
        .assert()
        .success();
    for notebook in ["one", "two"] {
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .args(["--notebook", notebook, "original"])
            .assert()
            .success();
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .args(["--notebook", notebook, "rename", "--last", "shared"])
            .assert()
            .success();
    }
    let editor = temp.path().join("editor");
    fs::write(
        &editor,
        r#"#!/bin/sh
printf '%s' "$1" > "$JD_TEST_READY"
n=0
while ! test -f "$JD_TEST_OTHER"; do
  n=$((n + 1))
  test "$n" -lt 500 || exit 1
  sleep 0.01
done
printf '%s' "$JD_TEST_CONTENT" > "$1"
"#,
    )?;
    fs::set_permissions(&editor, fs::Permissions::from_mode(0o700))?;
    let mut processes = Vec::new();
    for (notebook, other) in [("one", "two"), ("two", "one")] {
        processes.push(
            ProcessCommand::new(env!("CARGO_BIN_EXE_jd"))
                .env("JD_DIR", &root)
                .env("EDITOR", &editor)
                .env("JD_TEST_READY", temp.path().join(notebook))
                .env("JD_TEST_OTHER", temp.path().join(other))
                .env("JD_TEST_CONTENT", format!("{notebook} edited"))
                .args(["--notebook", notebook, "edit", "--last"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        );
    }
    for process in processes {
        let output = process.wait_with_output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_ne!(
        fs::read(temp.path().join("one"))?,
        fs::read(temp.path().join("two"))?
    );
    for notebook in ["one", "two"] {
        Command::cargo_bin("jd")?
            .env("JD_DIR", &root)
            .args(["--notebook", notebook, "show", "--last"])
            .assert()
            .success()
            .stdout(format!("{notebook} edited"));
        assert!(
            fs::read(root.join("notebooks").join(notebook).join("shared.md"))?
                .starts_with(b"age-encryption.org")
        );
    }
    Ok(())
}

#[test]
fn shell_doctor_does_not_create_an_overridden_notebook() -> TestResult {
    let (_temp, root) = setup();
    Command::cargo_bin("jd")?
        .env("JD_DIR", &root)
        .arg("shell")
        .write_stdin("doctor --notebook not-created\nexit\n")
        .assert()
        .success();
    assert!(!root.join("notebooks/not-created").exists());
    Ok(())
}
