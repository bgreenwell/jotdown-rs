# Changelog

All notable changes to this project are documented in this file. The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/) and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- `jd doctor` inspects journal integrity, encryption configuration, leftover plaintext, and locally known unpushed commits without changing files. JSON output is available with `--format json`.
- `jd done` marks the first incomplete task in a jot as done (`- [ ]` → `- [x]`), so completing a task no longer requires opening an editor by hand.
- `jd notebook use <name> --shell <bash|zsh|fish|powershell>` emits shell-appropriate syntax for switching notebooks; previously only bash/zsh syntax was ever printed, silently producing invalid output in fish and PowerShell despite Windows being a supported platform.

### Fixed
- Updated encryption, archive, and transitive dependencies to address known security vulnerabilities, while retaining support for existing encrypted notes.
- Imports reject duplicate filenames and unsafe archive paths. Failed imports leave no partial notebook and can be retried after correcting the input.
- Unicode note names and large collision suffixes no longer panic during sorting or date filtering.
- Metadata edits preserve body indentation, blank lines, trailing whitespace, and line endings. Frontmatter fences must occupy complete lines.
- Sync retries pending pushes even when there are no new changes to commit, and reports push failures accurately.
- Shell history is private and journal-specific. Encrypted sessions retain history only in memory, including when encryption is enabled mid-session.
- Editor working copies are unique, private, and outside the journal. Sync excludes temporary files and history, including already-tracked copies.
- Concurrent captures and note updates now retain every successful write. Note replacement is atomic, and editing detects intervening changes instead of overwriting them.
- `jd new` and `jd edit` now decrypt notes to a private temp file for editing and re-encrypt afterward; previously the editor was shown raw ciphertext and saved notes were silently left unencrypted.
- The encryption identity file is now created readable only by the owner (0600) instead of world-readable.
- `jd sync` never stages `identity.txt` or `config.toml`, even when the git repository was created by hand without a `.gitignore`.
- `jd init --git` on a pre-existing repository now adds the missing `.gitignore` entries for sensitive files.
- Importing a ZIP archive now encrypts notes when encryption is enabled, and no longer creates empty files from directory entries.
- `jd export` warns that the output is plaintext when the journal is encrypted.
- `jd rename`, `jd move`, JSON imports, the `--notebook` flag, and the `JD_ACTIVE_NOTEBOOK` environment variable now reject names with path separators or traversal components, closing several ways to write files outside the notebooks directory.
- `jd prepend` no longer writes the new text onto the closing frontmatter delimiter line, which corrupted the file for other Markdown tools.
- `jd property set`/`delete` now reject the reserved `tags` and `pinned` keys; setting them previously made the note (and `jd list`) unparseable.
- Typing `shell`/`sh` inside the interactive shell no longer panics.
- `jd list`, `find`, `tags`, `select`, `info --stats`, and `--last` now ignore non-`.md` files and subdirectories instead of aborting on the first one encountered; a note that fails to parse is skipped with a warning rather than breaking the whole command.
- Same-second collision files (`…-1.md`) now sort after their base note, so `--last` and `list` correctly identify the most recent jot.
- `jd list --count N` now keeps the N *newest* notes instead of the N oldest.
- A note ID now only strips a single trailing `.md`, so filenames containing `.md` elsewhere (e.g. `my.md-ideas.md`) get the correct ID.
- The one-time legacy-notebook migration notice now prints to stderr instead of stdout, so it can't corrupt `--format json` output.

### Changed
- The supported minimum Rust version is now explicitly 1.88 and is checked in CI.
- Note frontmatter is now delimited with `+++` instead of `---`. `---` universally signals YAML frontmatter to other tools (Obsidian, Jekyll, Hugo, pandoc), which would try — and fail — to parse jd's TOML frontmatter; `+++` is the established convention for TOML frontmatter. Notes written by earlier jd versions with `---` keep working indefinitely — jd reads both delimiters — and are transparently migrated to `+++` the next time jd rewrites them (`tag`, `pin`, `property`, `rename`, `prepend`, etc.). No action needed; new notes just use `+++` going forward.
- `--format` is now a validated enum (`human`/`json`/`csv`) instead of a free string; an unrecognized value is now a clap error instead of silently falling back to human-readable output.
- Internal refactor: the repeated ID/`--last` clap argument blocks are now shared structs (`PositionalTarget`, `IdFlagTarget`, `IdPrefixFlagTarget`); the note-save-to-disk pattern is now `Note::save()`; the four hand-rolled confirmation prompts share a `confirm()` helper; `commands.rs` is now a `commands/` module split by feature area. No user-facing behavior change.
- `jd show` (without `--raw`) no longer emits ANSI color escapes when stdout isn't a terminal (e.g. piped into `less` or redirected to a file), and no longer panics if the bundled syntax/theme data fails to load — it falls back to plain text instead.
- `jd list` without `--pinned`/`--tasks` now parses (and, with encryption enabled, decrypts) only the notes it's about to display, instead of every note in the notebook. The interactive shell's startup banner counts notes without parsing them at all. Config and encryption-identity lookups are now cached per process instead of re-read from disk on every note read/write.
- `jd sync` now commits using your own git identity (global or local config, signing keys) when one is configured, instead of always overriding it with a synthetic `jd <jd@localhost>` author. The synthetic identity is now only a fallback for when git has no identity configured at all.

## [0.2.1] - 2026-06-02

### Added
- `jd clean` command to delete all notes in the active notebook (or all notebooks with `--all`), with a double confirmation prompt.

## [0.2.0] - 2026-06-01

### Added
- Stdin support for multiline note creation via piping.
- Clear exit instructions in the interactive shell startup banner.

### Changed
- Note frontmatter now uses TOML syntax (`tags = ["rust"]`, `pinned = true`) instead of YAML. Existing YAML-format notes must be re-created or manually converted.
- `jd sync` now delegates to the system `git` binary, inheriting the user's global git config, signing keys, and hooks.

### Fixed
- Notes created within the same second no longer overwrite each other; a `-1`, `-2`, etc. suffix is appended automatically.
- `jd tag add/rm/set --last` now works without an explicit number, consistent with all other `--last` flags.
- `-t`/`--tags` flag no longer consumes the note message as a tag value; `-t rust,notes "my note"` now works as expected.
- `jd sync` no longer creates an empty commit when there are no staged changes.
- `--last` flag now selects notes by filename (creation time) rather than modification time.
- `jd prepend` no longer wraps plain-text notes in a spurious frontmatter block.
- `jd import` zip archives can no longer write files outside the target notebook directory.
- `jd notebook use` output is now single-quoted, closing a shell-injection vector for maliciously named notebooks.
- Ten subcommands (`append`, `prepend`, `move`, `rename`, `tag`, `property`) no longer panic when called without a note target.
- Renaming notes now automatically updates the `title` field in frontmatter.
- Indentation for multiline task descriptions in Markdown.

## [0.1.0] - 2025-07-08

### Added
- Interactive shell (`shell` or `sh`) with history, autocompletion, and stateful notebook management.
- Enhanced template system with built-in variables (`date`, `branch`, `project_dir`, `uuid`) and custom variables (`-v`).
- Import and export commands for `.zip` and `.json` notebook formats.
- Global search across all notebooks via `find --all`.
- Task management with `task` command and `list --tasks` filter.
- Jot pinning via `pin` and `unpin` subcommands.
- Multi-notebook support with scoped commands and automated migration for legacy notes.
- Global `--notebook` flag for single-command notebook targeting.
- Core note creation from string arguments or `$EDITOR`.
- Metadata support via tags and TOML frontmatter.
- Full-text search and tag-based filtering.
- Time-based views (`today`, `yesterday`, `week`, `on <date>`).
- Markdown compilation flag (`--compile`) for time-based views.
- Note management commands (`show`, `edit`, `delete`) with recency targeting (`--last`).
- Platform-specific storage conventions and `$JD_DIR` override support.
- Initial integration test suite and CI workflow.

### Changed
- Refactored codebase into modular source files.
- Improved editor detection with better fallbacks.

### Fixed
- Race condition in test suite filename generation.
- Corrected `.gitignore` logic to track notebook files by default.
- Fixed out-of-bounds error handling for the `--last` flag.
