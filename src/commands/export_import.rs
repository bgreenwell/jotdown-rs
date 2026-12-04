use std::collections::HashSet;
use std::fs;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use zip::write::{FileOptions, ZipWriter};
use zip::ZipArchive;

use crate::cli::{ExportArgs, ImportArgs};
use crate::helpers::{self, get_notebooks_dir, is_valid_notebook_name};

#[derive(Serialize, Deserialize, Debug)]
struct JsonExport {
    notebook_name: String,
    jots: Vec<JsonJot>,
}

#[derive(Serialize, Deserialize, Debug)]
struct JsonJot {
    filename: String,
    content: String,
}

pub fn command_export(args: ExportArgs) -> Result<()> {
    let notebooks_dir = get_notebooks_dir()?;
    let notebook_path = notebooks_dir.join(&args.notebook_name);

    if !notebook_path.is_dir() {
        bail!("Notebook '{}' not found.", args.notebook_name);
    }

    if helpers::encryption_recipient()?.is_some() {
        eprintln!(
            "Warning: exports are written as PLAINTEXT. Your encrypted notes will be decrypted in the output file."
        );
    }

    match args.format.as_str() {
        "zip" => export_to_zip(&notebook_path, &args.output)?,
        "json" => export_to_json(&notebook_path, &args.notebook_name, &args.output)?,
        _ => bail!(
            "Unsupported format: '{}'. Please use 'zip' or 'json'.",
            args.format
        ),
    }

    println!(
        "Successfully exported notebook '{}' to {:?}",
        args.notebook_name, args.output
    );
    Ok(())
}

fn export_to_zip(notebook_path: &Path, output_path: &Path) -> Result<()> {
    let file = File::create(output_path)?;
    let mut zip = ZipWriter::new(file);
    let options = FileOptions::<()>::default().compression_method(zip::CompressionMethod::Zstd);

    for path in helpers::note_files(notebook_path)? {
        let filename = path.file_name().unwrap().to_string_lossy();
        zip.start_file(filename, options)?;
        let content = helpers::read_note_file(&path)?;
        zip.write_all(content.as_bytes())?;
    }
    zip.finish()?;
    Ok(())
}

fn export_to_json(notebook_path: &Path, notebook_name: &str, output_path: &Path) -> Result<()> {
    let mut jots = Vec::new();
    for path in helpers::note_files(notebook_path)? {
        jots.push(JsonJot {
            filename: path.file_name().unwrap().to_string_lossy().to_string(),
            content: helpers::read_note_file(&path)?,
        });
    }

    let export_data = JsonExport {
        notebook_name: notebook_name.to_string(),
        jots,
    };

    let json_string = serde_json::to_string_pretty(&export_data)?;
    fs::write(output_path, json_string)?;
    Ok(())
}

pub fn command_import(args: ImportArgs) -> Result<()> {
    let extension = args
        .file_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");

    match extension {
        "zip" => import_from_zip(&args.file_path)?,
        "json" => import_from_json(&args.file_path)?,
        _ => bail!(
            "Unsupported file type: '{:?}'. Please use a '.zip' or '.json' file.",
            args.file_path
        ),
    }
    Ok(())
}

fn validate_filename(name: &str, seen: &mut HashSet<String>) -> Result<()> {
    if !helpers::is_valid_note_filename(name) || name.contains(['\\', ':', '\0']) {
        bail!("Invalid filename in import file: '{name}'.");
    }
    if !seen.insert(name.to_lowercase()) {
        bail!("Duplicate destination filename in import: '{name}'.");
    }
    Ok(())
}

fn import_destination(name: &str) -> Result<std::path::PathBuf> {
    if !is_valid_notebook_name(name) {
        bail!("Invalid notebook name in import file: '{name}'.");
    }
    let destination = get_notebooks_dir()?.join(name);
    if fs::symlink_metadata(&destination).is_ok() {
        bail!("A notebook named '{name}' already exists.");
    }
    Ok(destination)
}

fn write_import_note(dir: &Path, filename: &str, content: &str) -> Result<()> {
    if !crate::storage::create_note(&dir.join(filename), &helpers::encode_note(content)?)? {
        bail!("Filename collision on this filesystem: '{filename}'");
    }
    Ok(())
}

fn import_from_zip(file_path: &Path) -> Result<()> {
    let mut archive = ZipArchive::new(File::open(file_path)?)?;
    let notebook_name = file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("Invalid archive filename"))?;
    let destination = import_destination(notebook_name)?;
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    // Validate the complete directory before writing any note. Flattening is
    // supported only when every entry has a unique, safe basename.
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        let name = entry.name()?.replace('\\', "/");
        if name.starts_with('/')
            || name.contains(':')
            || name.split('/').any(|p| p == "." || p == "..")
        {
            bail!("Invalid entry name in archive: '{name}'");
        }
        if entry.is_dir() {
            names.push(None);
            continue;
        }
        let filename = name.rsplit('/').next().unwrap_or("").to_string();
        validate_filename(&filename, &mut seen)?;
        names.push(Some(filename));
    }
    let staging = crate::storage::private_temp_dir(&helpers::get_jd_dir_root()?, ".jd-import-")?;
    for (i, name) in names.into_iter().enumerate() {
        if let Some(filename) = name {
            let mut content = String::new();
            archive
                .by_index(i)?
                .read_to_string(&mut content)
                .with_context(|| format!("Archive entry '{filename}' is not valid UTF-8 text"))?;
            write_import_note(staging.path(), &filename, &content)?;
        }
    }
    crate::storage::publish_directory(staging.path(), &destination)?;
    println!("Successfully imported notebook '{notebook_name}' from {file_path:?}");
    Ok(())
}

fn import_from_json(file_path: &Path) -> Result<()> {
    let export_data: JsonExport = serde_json::from_str(&fs::read_to_string(file_path)?)?;
    let destination = import_destination(&export_data.notebook_name)?;
    let mut seen = HashSet::new();
    for jot in &export_data.jots {
        validate_filename(&jot.filename, &mut seen)?;
    }
    let staging = crate::storage::private_temp_dir(&helpers::get_jd_dir_root()?, ".jd-import-")?;
    for jot in export_data.jots {
        write_import_note(staging.path(), &jot.filename, &jot.content)?;
    }
    crate::storage::publish_directory(staging.path(), &destination)?;
    println!(
        "Successfully imported notebook '{}' from {:?}",
        export_data.notebook_name, file_path
    );
    Ok(())
}
