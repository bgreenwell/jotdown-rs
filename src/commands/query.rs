use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use jiff::{civil::Date, ZonedDateTime};

use crate::cli::OutputFormat;
use crate::helpers::{self, get_notebooks_dir};

// Conditionally compile everything related to skim (fuzzy finder).
#[cfg(not(windows))]
use {
    anyhow::Context,
    skim::prelude::*,
    std::{borrow::Cow, sync::Arc},
};

pub fn command_list(
    entries_dir: &Path,
    count: Option<usize>,
    pinned: bool,
    tasks: bool,
    format: OutputFormat,
) -> Result<()> {
    let num_to_list = count.unwrap_or(10);
    let notebook_name = helpers::notebook_name(entries_dir);

    // The `--pinned`/`--tasks` filters live in frontmatter, so every note
    // must be parsed (and, with encryption enabled, decrypted) to know which
    // ones match. Without a filter, only the newest `num_to_list` notes are
    // ever displayed, so only those need to be parsed at all.
    if !pinned && !tasks {
        let notes = helpers::parse_newest_notes_in_dir(entries_dir, &notebook_name, num_to_list)?;
        helpers::display_formatted_note_list(notes, format)?;
        return Ok(());
    }

    let mut notes = helpers::parse_notes_in_dir(entries_dir, &notebook_name)?;

    if pinned {
        notes.retain(|note| note.frontmatter.pinned);
        if format == OutputFormat::Human {
            println!("Showing pinned jots:");
        }
    }

    if tasks {
        notes.retain(|note| note.tasks.iter().any(|t| !t.completed));
        // `notes` is already oldest-first (see `parse_notes_in_dir`); reverse
        // for newest-first display, keeping same-second collisions in the
        // right order.
        notes.reverse();
        notes.truncate(num_to_list);

        if format == OutputFormat::Human {
            if notes.is_empty() {
                println!("\nNo jots with incomplete tasks found.");
            } else {
                println!("\n{:<22} TASKS", "ID");
                println!("{:-<22} {:-<50}", "", "");
                for note in notes {
                    let pending: Vec<&str> = note
                        .tasks
                        .iter()
                        .filter(|t| !t.completed)
                        .map(|t| t.description.as_str())
                        .collect();
                    println!("{:<22} [ ] {}", note.id, pending[0]);
                    for task in &pending[1..] {
                        println!("{:<22} [ ] {}", "", task);
                    }
                }
            }
        } else {
            helpers::display_formatted_note_list(notes, format)?;
        }
        return Ok(());
    }

    // `notes` is already oldest-first (see `parse_notes_in_dir`); reverse for
    // newest-first display, keeping same-second collisions in the right order.
    notes.reverse();
    notes.truncate(num_to_list);

    helpers::display_formatted_note_list(notes, format)?;
    Ok(())
}

#[cfg(not(windows))]
pub fn command_select(entries_dir: &Path) -> Result<()> {
    struct NoteItem {
        id: String,
        display_text: String,
        content: String,
    }

    impl SkimItem for NoteItem {
        fn text(&self) -> Cow<'_, str> {
            Cow::Borrowed(&self.display_text)
        }

        fn output(&self) -> Cow<'_, str> {
            Cow::Borrowed(&self.id)
        }

        fn preview(&self, _context: PreviewContext) -> ItemPreview {
            ItemPreview::Text(self.content.clone())
        }
    }

    let notebook_name = helpers::notebook_name(entries_dir);
    let mut notes = helpers::parse_notes_in_dir(entries_dir, &notebook_name)?;
    notes.reverse(); // newest first

    let options = SkimOptionsBuilder::default()
        .multi(false)
        .reverse(true)
        .preview("")
        .build()?;

    let (tx, rx): (SkimItemSender, SkimItemReceiver) = unbounded();

    let mut items: Vec<Arc<dyn SkimItem>> = Vec::with_capacity(notes.len());
    for note in notes {
        let display_text = format!(
            "{} | {}",
            note.id,
            note.content.lines().next().unwrap_or("").trim()
        );
        let item = NoteItem {
            id: note.id,
            display_text,
            content: note.content,
        };
        items.push(Arc::new(item));
    }
    tx.send(items)?;
    drop(tx);

    let output = Skim::run_with(options, Some(rx))
        .map_err(|error| anyhow::Error::from_boxed(error.into()))
        .context("Could not run note selector")?;
    if output.is_abort {
        return Ok(());
    }
    for item in &output.selected_items {
        println!("{}", item.output());
    }

    Ok(())
}

pub fn display_global_find_list(notes: Vec<helpers::Note>) {
    if notes.is_empty() {
        println!("\nNo jots found.");
        return;
    }
    println!("\n{:<22} {:<18} FIRST LINE OF CONTENT", "ID", "NOTEBOOK");
    println!("{:-<22} {:-<18} {:-<50}", "", "", "");
    for note in notes {
        let first_line = note.content.lines().next().unwrap_or("").trim();
        println!("{:<22} {:<18} {}", note.id, note.notebook, first_line);
    }
}

pub fn command_find(
    entries_dir: &Path,
    query: &str,
    all: bool,
    format: OutputFormat,
    context: bool,
) -> Result<()> {
    if format == OutputFormat::Human {
        println!("Searching for \"{query}\" in your jots...");
    }
    let mut matches = Vec::new();

    let query_lower = query.to_lowercase();
    if all {
        let notebooks_dir = get_notebooks_dir()?;
        for notebook_entry in fs::read_dir(notebooks_dir)?.filter_map(Result::ok) {
            if notebook_entry.path().is_dir() {
                let notebook_path = notebook_entry.path();
                let notebook_name = helpers::notebook_name(&notebook_path);
                for note in helpers::parse_notes_in_dir(&notebook_path, &notebook_name)? {
                    if note.content.to_lowercase().contains(&query_lower) {
                        matches.push(note);
                    }
                }
            }
        }
        if format == OutputFormat::Human {
            if context {
                helpers::display_search_results_with_context(matches, query);
            } else {
                display_global_find_list(matches);
            }
        } else {
            helpers::display_formatted_note_list(matches, format)?;
        }
    } else {
        let notebook_name = helpers::notebook_name(entries_dir);
        for note in helpers::parse_notes_in_dir(entries_dir, &notebook_name)? {
            if note.content.to_lowercase().contains(&query_lower) {
                matches.push(note);
            }
        }
        if format == OutputFormat::Human && context {
            helpers::display_search_results_with_context(matches, query);
        } else {
            helpers::display_formatted_note_list(matches, format)?;
        }
    }
    Ok(())
}

pub fn command_tags_filter(
    entries_dir: &Path,
    tags: &[String],
    format: OutputFormat,
) -> Result<()> {
    let notebook_name = helpers::notebook_name(entries_dir);
    let mut matches = helpers::parse_notes_in_dir(entries_dir, &notebook_name)?;
    matches.retain(|note| tags.iter().all(|t| note.frontmatter.tags.contains(t)));
    helpers::display_formatted_note_list(matches, format)?;
    Ok(())
}

pub fn command_by_date_filter(
    entries_dir: &Path,
    date: Date,
    compile: bool,
    format: OutputFormat,
) -> Result<()> {
    let date_prefix = date.strftime("%Y-%m-%d").to_string();
    if format == OutputFormat::Human {
        println!("Finding jots from {date_prefix}...");
    }
    let notebook_name = helpers::notebook_name(entries_dir);
    let mut matches = helpers::parse_notes_in_dir(entries_dir, &notebook_name)?;
    matches.retain(|note| note.id.starts_with(&date_prefix));
    if compile {
        helpers::compile_notes(matches)?
    } else {
        helpers::display_formatted_note_list(matches, format)?;
    }
    Ok(())
}

pub fn command_today(entries_dir: &Path, compile: bool, format: OutputFormat) -> Result<()> {
    command_by_date_filter(entries_dir, ZonedDateTime::now().date(), compile, format)
}

pub fn command_yesterday(entries_dir: &Path, compile: bool, format: OutputFormat) -> Result<()> {
    let yesterday = crate::calendar::previous_date(&ZonedDateTime::now())?;
    command_by_date_filter(entries_dir, yesterday, compile, format)
}

pub fn command_by_week(entries_dir: &Path, compile: bool, format: OutputFormat) -> Result<()> {
    let today = ZonedDateTime::now().date();
    let week_start = crate::calendar::week_start(today)?;
    if format == OutputFormat::Human {
        println!("Finding jots from this week (starting {week_start})...");
    }
    let notebook_name = helpers::notebook_name(entries_dir);
    let mut matches = helpers::parse_notes_in_dir(entries_dir, &notebook_name)?;
    matches.retain(|note| {
        note_date_from_id(&note.id)
            .map(|date| date >= week_start && date <= today)
            .unwrap_or(false)
    });
    if compile {
        helpers::compile_notes(matches)?
    } else {
        helpers::display_formatted_note_list(matches, format)?;
    }
    Ok(())
}

/// Extracts the date from a jd-generated note ID (`YYYY-MM-DD…`), if any.
fn note_date_from_id(id: &str) -> Option<Date> {
    let prefix = id.get(..10)?;
    if !prefix.is_ascii() {
        return None;
    }
    Date::strptime("%Y-%m-%d", prefix).ok()
}

pub fn command_on(
    entries_dir: &Path,
    date_spec: &str,
    compile: bool,
    format: OutputFormat,
) -> Result<()> {
    let notebook_name = helpers::notebook_name(entries_dir);

    let (start_date, end_date) = if let Some((start_str, end_str)) = date_spec.split_once("..") {
        (
            Date::strptime("%Y-%m-%d", start_str)?,
            Date::strptime("%Y-%m-%d", end_str)?,
        )
    } else {
        let date = Date::strptime("%Y-%m-%d", date_spec)?;
        return command_by_date_filter(entries_dir, date, compile, format);
    };

    if format == OutputFormat::Human {
        println!("Finding jots from {start_date} to {end_date}...");
    }
    let mut matches = helpers::parse_notes_in_dir(entries_dir, &notebook_name)?;
    matches.retain(|note| {
        note_date_from_id(&note.id)
            .map(|date| date >= start_date && date <= end_date)
            .unwrap_or(false)
    });
    if compile {
        helpers::compile_notes(matches)?
    } else {
        helpers::display_formatted_note_list(matches, format)?;
    }
    Ok(())
}

/// Whether `show` should emit color escapes: only when stdout is an
/// interactive terminal and the user hasn't opted out via `NO_COLOR`
/// (https://no-color.org). Piping into `less`/a file must get plain text.
fn should_colorize() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

pub fn command_show(note_path: PathBuf, raw: bool) -> Result<()> {
    let content = helpers::read_note_file(&note_path)?;

    if raw {
        if let Some(body_start) = helpers::frontmatter_body_offset(&content) {
            print!("{}", &content[body_start..]);
        } else {
            print!("{content}");
        }
        return Ok(());
    }

    if should_colorize() && highlight_markdown(&content).is_some() {
        return Ok(());
    }
    print!("{content}");
    Ok(())
}

/// Prints `content` with Markdown syntax highlighting, returning `None`
/// (having printed nothing) if the syntect data can't be loaded or matched,
/// so the caller can fall back to plain text instead of panicking.
fn highlight_markdown(content: &str) -> Option<()> {
    use syntect::easy::HighlightLines;
    use syntect::highlighting::{Style, ThemeSet};
    use syntect::parsing::SyntaxSet;
    use syntect::util::{as_24_bit_terminal_escaped, LinesWithEndings};

    let ps = SyntaxSet::load_defaults_newlines();
    let ts = ThemeSet::load_defaults();
    let syntax = ps.find_syntax_by_extension("md")?;
    let theme = ts.themes.get("base16-ocean.dark")?;
    let mut h = HighlightLines::new(syntax, theme);

    for line in LinesWithEndings::from(content) {
        let ranges: Vec<(Style, &str)> = h.highlight_line(line, &ps).ok()?;
        let escaped = as_24_bit_terminal_escaped(&ranges[..], false);
        print!("{}", escaped);
    }
    println!("\x1b[0m"); // Reset colors
    Some(())
}

pub fn command_delete(note_path: PathBuf, force: bool) -> Result<()> {
    let filename = note_path.file_name().unwrap().to_string_lossy();
    if !force && !helpers::confirm(&format!("Are you sure you want to delete '{filename}'?"))? {
        println!("Deletion aborted.");
        return Ok(());
    }
    fs::remove_file(&note_path)?;
    println!("Successfully deleted '{filename}'.");
    Ok(())
}

#[cfg(test)]
mod property_tests {
    use super::note_date_from_id;
    use proptest::prelude::*;
    proptest! {
        #[test]
        fn arbitrary_ids_never_panic(id in any::<String>()) {
            let _ = note_date_from_id(&id);
        }
    }
}
