//! Import a file: parse it, land it, and show what happened.
//!
//! The engine parses and the store persists; this module is the seam and the one
//! place that decides what a name collision means. Nothing is written until the
//! whole file has parsed, so a malformed file changes nothing. The default is one
//! new collection per parsed one; an OpenAPI document aimed at a collection that
//! already exists is handed to `reimport`, which shows the change set first.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gpui_kit::component::button::*;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Sizable as _, WindowExt as _};
use gpui_kit::*;
use restbook_core::import::{self, BulkImport, ImportFormat, Options, Skip};
use restbook_core::{Collection, CollectionItem, Store};

use crate::notice::Notice;
use crate::panels::collections::{import_into, Destination, DestinationRow, ImportOutcome};
use crate::theme::{Metrics, Palette};

use super::destination_picker::{
    destination_picker, open_destination_select, selected_choice, DestinationChoice,
};
use super::Workspace;

/// A parsed file waiting for the dialog's answer. Kept on the workspace because
/// the dialog's content closure is rebuilt on every notify: re-parsing there
/// would both cost the work again and lose the parse's warnings.
pub(super) struct PendingImport {
    /// What the pick is called in a title or an error: `"a.json"`, or `3 files`.
    label: String,
    parsed: BulkImport,
    /// The text of an OpenAPI document. A re-import has to read it again to
    /// compare operations, and only a spec describes operations that can be
    /// matched a second time, so every other format keeps `None`.
    document: Option<Arc<str>>,
}

/// The destination the import picker opens on.
///
/// An OpenAPI document whose title is a collection already in the workspace is
/// almost always that collection's spec read again, so the picker opens on it:
/// the confirm then reaches the review dialog instead of reporting a duplicate
/// name with nothing to do about it. Every other file, and a name that is not
/// there, still opens on *New collection(s)*, and the row stays one pick away.
fn starting_destination(
    document: Option<&Arc<str>>,
    parsed: &BulkImport,
    rows: &[DestinationRow],
) -> DestinationChoice {
    if document.is_none() {
        return DestinationChoice::New;
    }
    let Some(name) = parsed
        .collections
        .first()
        .map(|collection| &collection.name)
    else {
        return DestinationChoice::New;
    };
    rows.iter()
        .find(|row| row.target.folders.is_empty() && &row.label == name)
        .map(|row| DestinationChoice::Existing(row.target.clone()))
        .unwrap_or(DestinationChoice::New)
}

/// The document this import would apply to `target`, when it is a re-import.
///
/// Only a spec describes operations that can be matched again, and only a whole
/// collection is the thing a spec describes; a folder destination keeps the
/// plain import that appends into it.
fn reimport_target<'a>(
    document: Option<&'a Arc<str>>,
    target: Option<&'a Destination>,
) -> Option<(&'a Arc<str>, &'a Destination)> {
    let document = document?;
    let target = target?;
    target.folders.is_empty().then_some((document, target))
}

/// Refuse files past this size. Parsing is synchronous once read, and a file
/// this big is far more likely to be hostile or a mistake than a real export.
const MAX_IMPORT_BYTES: u64 = 32 * 1024 * 1024;

/// The most files one pick may land. A folder can hold thousands of exports; the
/// rest are named as skipped rather than freezing the pick.
const MAX_BATCH_FILES: usize = 200;

/// What one pick held once every file was read and parsed.
struct Picked {
    /// What to call the pick: `"a.json"`, or `3 files`.
    label: String,
    parsed: BulkImport,
    /// The text of the pick's one OpenAPI document. A re-import is one document
    /// against one collection, so a batch never carries one.
    document: Option<Arc<str>>,
    /// The first file-level failure, for a pick that read nothing at all.
    failure: Option<String>,
}

impl Picked {
    /// Whether the pick put nothing in the result and has a failure worth
    /// reporting on its own.
    fn nothing_to_land(&self) -> bool {
        self.parsed.collections.is_empty() && self.parsed.environments.is_empty()
    }
}

/// Read and parse every path in a pick, off the UI thread.
///
/// A file that cannot be read, or that no reader understands, becomes a `Skip`
/// naming the file: a folder of exports usually holds one or two files this
/// build does not know, and the rest should still land.
fn read_and_parse(paths: Vec<PathBuf>) -> Picked {
    let total = paths.len();
    let mut picked = Picked {
        label: pick_label(&paths),
        parsed: BulkImport::default(),
        document: None,
        failure: None,
    };
    if total > MAX_BATCH_FILES {
        picked.parsed.skipped.push(Skip {
            at: format!("{} files", total - MAX_BATCH_FILES),
            reason: format!("over the {MAX_BATCH_FILES}-file limit for one pick"),
        });
    }

    let mut specs = Vec::new();
    for path in paths.into_iter().take(MAX_BATCH_FILES) {
        let file = file_name(&path);
        let text = match read_import_file(&path) {
            Ok(text) => text,
            Err(reason) => {
                record_failure(&mut picked, &file, reason);
                continue;
            }
        };
        match parse(&file, &text) {
            Ok(parsed) => {
                if parsed.format == ImportFormat::OpenApi {
                    specs.push(text);
                }
                merge(&mut picked.parsed, parsed.import);
            }
            Err(reason) => record_failure(&mut picked, &file, reason),
        }
    }

    // One spec, and nothing else in the pick: the destination dialog can offer
    // to apply it to the collection it came from.
    if total == 1 {
        picked.document = specs.into_iter().next().map(Arc::from);
    }
    picked
}

fn record_failure(picked: &mut Picked, file: &str, reason: String) {
    if picked.failure.is_none() {
        picked.failure = Some(reason.clone());
    }
    picked.parsed.skipped.push(Skip {
        at: file.to_owned(),
        reason,
    });
}

/// One folder pick. A Bruno collection is walked and read as one collection,
/// because its requests sit in sub-folders; every other folder keeps the flat
/// one-level batch. `None` means nothing here was worth reading.
fn read_folder_pick(folders: Vec<PathBuf>) -> Option<Picked> {
    if let [root] = folders.as_slice() {
        if let Some(files) = bruno_collection_files(root) {
            return Some(read_bruno_collection(root, files));
        }
    }
    let files = folder_files(&folders);
    if !files.is_empty() {
        return Some(read_and_parse(files));
    }
    // The collection's own directory was picked from above it, which is a
    // different fix than "no files here".
    nested_bruno_collection(&folders).map(|found| {
        let reason = format!("{found} is a Bruno collection; pick that directory itself");
        Picked {
            label: pick_label(&folders),
            parsed: BulkImport {
                skipped: vec![Skip {
                    at: found,
                    reason: reason.clone(),
                }],
                ..BulkImport::default()
            },
            document: None,
            failure: Some(reason),
        }
    })
}

/// The name of a sub-directory that is itself a Bruno collection, when the
/// pick landed no file of its own.
fn nested_bruno_collection(folders: &[PathBuf]) -> Option<String> {
    folders.iter().find_map(|folder| {
        let entries = std::fs::read_dir(folder).ok()?;
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            if ["bruno.json", "opencollection.yml", "opencollection.yaml"]
                .iter()
                .any(|marker| path.join(marker).is_file())
            {
                return Some(name.into_owned());
            }
        }
        None
    })
}

/// The files of a Bruno collection under `root`, when `root` is one: the
/// marker sits here, and the tree below is walked because a Bruno collection
/// puts its requests in sub-folders. Only the suffixes Bruno writes are read,
/// so a checkout's own `package.json` is never opened.
fn bruno_collection_files(root: &Path) -> Option<Vec<PathBuf>> {
    let marked = ["bruno.json", "opencollection.yml", "opencollection.yaml"]
        .iter()
        .any(|name| root.join(name).is_file());
    if !marked {
        return None;
    }
    let mut files = Vec::new();
    walk_bruno(root, root, &mut files);
    files.sort();
    Some(files)
}

fn walk_bruno(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        // `is_dir` follows a link, so a link back to an ancestor would walk
        // forever and a link out of the pick would read a tree nobody chose.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            walk_bruno(root, &path, out);
        } else if bruno_file(root, &path) {
            out.push(path);
        }
    }
}

/// A `.bru` file, a Bruno YAML file, or the collection's own `bruno.json` —
/// and only the root one of those, since it is the marker rather than a file
/// that merely happens to be called that.
fn bruno_file(root: &Path, path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name == "bruno.json" {
        return path.parent() == Some(root);
    }
    name.ends_with(".bru") || name.ends_with(".yml") || name.ends_with(".yaml")
}

/// A Bruno collection read as one: every file's path relative to the root goes
/// to the engine, which is the half that knows how the tree fits together.
fn read_bruno_collection(root: &Path, files: Vec<PathBuf>) -> Picked {
    let label = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("folder")
        .to_owned();
    let mut picked = Picked {
        label: label.clone(),
        parsed: BulkImport::default(),
        document: None,
        failure: None,
    };
    let total = files.len();
    if total > MAX_BATCH_FILES {
        picked.parsed.skipped.push(Skip {
            at: format!("{} files", total - MAX_BATCH_FILES),
            reason: format!("over the {MAX_BATCH_FILES}-file limit for one pick"),
        });
    }

    let mut entries = Vec::new();
    for path in files.into_iter().take(MAX_BATCH_FILES) {
        let file = file_name(&path);
        match read_import_file(&path) {
            Ok(text) => {
                let relative = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                entries.push((relative, text));
            }
            Err(reason) => record_failure(&mut picked, &file, reason),
        }
    }
    match restbook_core::import::bruno::parse_collection(&entries, &label) {
        Ok(mut import) => {
            // A file that could not be read is still worth naming in the
            // report, ahead of what the engine left out.
            let mut skipped = std::mem::take(&mut picked.parsed.skipped);
            skipped.append(&mut import.skipped);
            import.skipped = skipped;
            picked.parsed = import;
        }
        Err(reason) => {
            let reason = reason.to_string();
            if picked.failure.is_none() {
                picked.failure = Some(reason.clone());
            }
            picked.parsed.skipped.push(Skip { at: label, reason });
        }
    }
    picked
}

/// `"a.json"` for one file, `3 files` for a batch. The label is used in a title
/// and in an error, so one file keeps its quotes.
fn pick_label(paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!("{:?}", file_name(one)),
        paths => format!("{} files", paths.len()),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("import")
        .to_owned()
}

/// Every file directly inside the picked folders, sorted.
///
/// One level, not a walk: an export sits in a folder, and a recursive pick over a
/// checkout would read files the user never meant to import.
fn folder_files(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        let mut here: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.is_file() && readable_name(path))
            .collect();
        here.sort();
        files.extend(here);
    }
    files
}

/// Whether a file name is one the importer offers to read. The suffix is the
/// whole test because a folder pick cannot open every file to guess.
fn readable_name(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    matches!(
        extension.as_deref(),
        Some("json" | "yaml" | "yml" | "har" | "bru")
    )
}

/// Read one file, refusing anything over the import limit before it is read.
fn read_import_file(path: &Path) -> Result<String, String> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > MAX_IMPORT_BYTES => {
            let size = meta.len() / (1024 * 1024);
            let limit = MAX_IMPORT_BYTES / (1024 * 1024);
            Err(format!(
                "the file is {size} MB, over the {limit} MB import limit"
            ))
        }
        _ => std::fs::read_to_string(path).map_err(|error| error.to_string()),
    }
}

/// Add one parsed file to the pick's result.
fn merge(into: &mut BulkImport, from: BulkImport) {
    into.collections.extend(from.collections);
    into.environments.extend(from.environments);
    into.duplicates.extend(from.duplicates);
    into.skipped.extend(from.skipped);
    into.notes.extend(from.notes);
}

/// The toast an import shows while it works. The type is the key, so the step
/// from reading to saving replaces one notification instead of stacking two.
struct ImportNotice;

/// What an import put into the store, in the words the result dialog shows.
#[derive(Debug)]
struct Report {
    label: String,
    requests: usize,
    collections: Vec<String>,
    environments: Vec<String>,
    duplicates: Vec<String>,
    skipped: Vec<Skip>,
    notes: Vec<Skip>,
}

impl Report {
    fn summary(&self) -> String {
        let plural = |count: usize| if count == 1 { "" } else { "s" };
        let mut parts = vec![format!(
            "{} request{} in {} collection{}",
            self.requests,
            plural(self.requests),
            self.collections.len(),
            plural(self.collections.len()),
        )];
        if !self.environments.is_empty() {
            parts.push(format!(
                "{} environment{}",
                self.environments.len(),
                plural(self.environments.len())
            ));
        }
        if !self.duplicates.is_empty() {
            parts.push(format!("{} already present", self.duplicates.len()));
        }
        if !self.skipped.is_empty() {
            parts.push(format!("{} skipped", self.skipped.len()));
        }
        if !self.notes.is_empty() {
            let plural = if self.notes.len() == 1 { "" } else { "s" };
            parts.push(format!("{} note{}", self.notes.len(), plural));
        }
        format!("Imported {}", parts.join(", "))
    }

    fn is_empty(&self) -> bool {
        self.collections.is_empty()
            && self.environments.is_empty()
            && self.duplicates.is_empty()
            && self.skipped.is_empty()
    }
}

/// Parse `text` as the format `file` names. The expensive half, and the one that
/// can fail without having written anything.
///
/// A failure names the reader that was tried and whether the file name or the
/// contents chose it; otherwise a wrong guess reports only what the wrong reader
/// missed.
fn parse(file: &str, text: &str) -> Result<Parsed, String> {
    let (format, source) = match ImportFormat::from_file_name(file) {
        Some(format) => (format, "from the file name"),
        None => (ImportFormat::detect(text), "guessed from its contents"),
    };
    log::debug!(
        target: "restbook_app::import",
        "{file}: {} bytes, read as {} {source}",
        text.len(),
        format.label()
    );
    let import = import::parse(
        format,
        text,
        Options {
            fallback_name: file,
            har_limit: None,
        },
    )
    .map_err(|error| {
        format!(
            "Could not import {file} as {} ({source}): {error}",
            format.label()
        )
    })?;
    Ok(Parsed { format, import })
}

/// A file read into what it holds, and the reader that read it. The reader is
/// kept because only a spec can be applied to a collection a second time.
#[derive(Debug)]
struct Parsed {
    format: ImportFormat,
    import: BulkImport,
}

/// Save what `parsed` holds, either as new collections or into `target`.
///
/// A name already in the store is reported as a duplicate rather than
/// overwritten, which is the engine's rule. Counted requests are the ones actually
/// saved. A `target` the tree no longer holds errors and writes nothing: landing
/// elsewhere would be worse than not landing it.
fn land(
    store: &dyn Store,
    file: &str,
    parsed: BulkImport,
    target: Option<&Destination>,
) -> Result<Report, String> {
    let mut duplicates = Vec::new();
    let mut requests = 0;

    let collections = match target {
        None => {
            let mut existing = store
                .collections()
                .map_err(|error| format!("Could not import {file}: {error}"))?
                .into_iter()
                .map(|collection| collection.name)
                .collect::<Vec<_>>();
            let mut collections = Vec::new();
            for collection in &parsed.collections {
                // A batch can hold two files that name the same collection; the
                // second is a duplicate exactly like one already in the store.
                if existing.contains(&collection.name) {
                    duplicates.push(collection.name.clone());
                    continue;
                }
                store.save_collection(collection).map_err(|error| {
                    format!(
                        "Could not import {file}: saving {:?} failed: {error}",
                        collection.name
                    )
                })?;
                existing.push(collection.name.clone());
                requests += count_requests(&collection.items);
                collections.push(collection.name.clone());
            }
            collections
        }
        Some(target) => {
            let mut collections = store
                .collections()
                .map_err(|error| format!("Could not import {file}: {error}"))?;
            let incoming = parsed
                .collections
                .into_iter()
                .flat_map(|collection| collection.items)
                .collect::<Vec<_>>();
            let Some(outcome) = import_into(&mut collections, target, incoming) else {
                return Err(format!(
                    "Could not import {file}: {} no longer exists.",
                    destination_label(&collections, target)
                ));
            };
            let Some(collection) = collections
                .iter()
                .find(|each| each.id == outcome.collection)
            else {
                return Err(format!("Could not import {file}: the destination is gone."));
            };
            store.save_collection(collection).map_err(|error| {
                format!(
                    "Could not import {file}: saving {:?} failed: {error}",
                    collection.name
                )
            })?;
            let ImportOutcome {
                added,
                duplicates: skipped,
                ..
            } = outcome;
            requests += added;
            duplicates.extend(skipped);
            vec![collection.name.clone()]
        }
    };

    let existing = store
        .environments()
        .map_err(|error| format!("Could not import {file}: {error}"))?
        .into_iter()
        .map(|environment| environment.name)
        .collect::<Vec<_>>();
    let mut environments = Vec::new();
    for environment in &parsed.environments {
        if existing.contains(&environment.name) {
            duplicates.push(environment.name.clone());
            continue;
        }
        store.save_environment(environment).map_err(|error| {
            format!(
                "Could not import {file}: saving environment {:?} failed: {error}",
                environment.name
            )
        })?;
        environments.push(environment.name.clone());
    }

    Ok(Report {
        label: file.to_owned(),
        requests,
        collections,
        environments,
        duplicates,
        skipped: parsed.skipped,
        notes: parsed.notes,
    })
}

/// The destination as the user sees it, for an error that has to name it. A
/// folder the tree has lost stops the walk, so the label never claims more than
/// what is still there.
fn destination_label(collections: &[Collection], target: &Destination) -> String {
    let Some(collection) = collections.iter().find(|each| each.id == target.collection) else {
        return target.collection.clone();
    };
    let mut label = collection.name.clone();
    let mut items: &[CollectionItem] = &collection.items;
    for folder_id in &target.folders {
        let Some(folder) = items.iter().find_map(|item| match item {
            CollectionItem::Folder(folder) if &folder.id == folder_id => Some(folder),
            _ => None,
        }) else {
            break;
        };
        label = format!("{label} › {}", folder.name);
        items = &folder.items;
    }
    label
}

fn count_requests(items: &[CollectionItem]) -> usize {
    items
        .iter()
        .map(|item| match item {
            CollectionItem::Request(_) => 1,
            CollectionItem::Folder(folder) => count_requests(&folder.items),
        })
        .sum()
}

/// The busy toast was closed before the file was read or parsed. Drop the work
/// and say so: a pick that returns to an unchanged window reads as a bug.
fn cancelled(
    workspace: &mut Workspace,
    file: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.end_import_busy(window, cx);
    workspace.notice(
        &Notice::Done(format!("Cancelled importing {file:?}.").into()),
        cx,
    );
}

impl Workspace {
    /// Ask for files, parse them off the UI thread, then let the user choose
    /// where they land. Called from render as well as from the action, so a
    /// dialog always has the window it needs.
    pub(crate) fn import_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_import(false, window, cx);
    }

    /// Import every supported file directly inside a folder: one pick, one
    /// destination, one report, exactly like a multi-file pick.
    pub(crate) fn import_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_import(true, window, cx);
    }

    /// The shared half of both pickers: choose paths, read and parse them off the
    /// UI thread, then hand the result to the destination dialog.
    fn pick_import(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        // One import at a time: the empty state, the pane's button, and the menu
        // all route here, and two runs would fight over one busy toast.
        if self.import_busy {
            return;
        }
        // A previous attempt's parse must not survive into this one.
        self.import_pending = None;
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !folders,
            directories: folders,
            multiple: true,
            prompt: Some(if folders {
                "Choose a folder".into()
            } else {
                "Choose request files".into()
            }),
        });
        cx.spawn_in(window, async move |workspace, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            // The toast names what was picked; the file count only exists after a
            // folder is read, which is what the step line is for.
            let shown_as = if folders || paths.len() > 1 {
                match (folders, paths.len()) {
                    (true, _) => paths[0]
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("folder")
                        .to_owned(),
                    (false, count) => format!("{count} files"),
                }
            } else {
                paths[0]
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("import")
                    .to_owned()
            };
            // A 29 MB document is a second of reading and parsing with nothing on
            // screen, which reads as a hang. The toast goes up before the read so
            // every step below is covered, and closing it cancels: the flag is
            // checked after the blocking read, which is as far as it can be
            // interrupted.
            let cancel = Arc::new(AtomicBool::new(false));
            let watching = cancel.clone();
            let shown = workspace.update_in(cx, |this, window, cx| {
                this.show_import_busy(
                    "Importing",
                    &shown_as,
                    "Reading and parsing",
                    Some(watching),
                    window,
                    cx,
                );
            });
            if shown.is_err() {
                return;
            }

            let paused = cx
                .background_spawn(async move {
                    if paths.is_empty() {
                        return None;
                    }
                    if folders {
                        return read_folder_pick(paths);
                    }
                    Some(read_and_parse(paths))
                })
                .await;
            if cancel.load(Ordering::Relaxed) {
                workspace
                    .update_in(cx, |this, window, cx| {
                        cancelled(this, &shown_as, window, cx)
                    })
                    .ok();
                return;
            }
            let Some(picked) = paused else {
                workspace
                    .update_in(cx, |this, window, cx| {
                        this.end_import_busy(window, cx);
                        this.notice(
                            &Notice::Failed(
                                format!("{shown_as:?} holds no files this build can read.").into(),
                            ),
                            cx,
                        );
                    })
                    .ok();
                return;
            };
            workspace
                .update_in(cx, |this, window, cx| {
                    this.end_import_busy(window, cx);
                    // A pick where nothing parsed reports the first reason rather
                    // than opening a dialog that only lists failures.
                    if picked.nothing_to_land() {
                        if let Some(failure) = picked.failure.clone() {
                            this.notice(&Notice::Failed(failure.into()), cx);
                            return;
                        }
                    }
                    let Picked {
                        label,
                        parsed,
                        document,
                        ..
                    } = picked;
                    // An environments-only bundle has no collection to place, so
                    // the picker would offer a choice that changes nothing.
                    if parsed.collections.is_empty() {
                        this.land_import(
                            PendingImport {
                                label,
                                parsed,
                                document: None,
                            },
                            None,
                            window,
                            cx,
                        );
                        return;
                    }
                    this.import_pending = Some(PendingImport {
                        label,
                        parsed,
                        document,
                    });
                    this.open_import_dialog(window, cx);
                })
                .ok();
        })
        .detach();
    }

    /// Show what an import is doing, for as long as it is doing it.
    ///
    /// The step is a line under the file name; closing the toast sets `cancel`
    /// where that is offered. A store write cannot be interrupted, so the saving
    /// phase passes `None` and the toast is only a report there.
    pub(super) fn show_import_busy(
        &mut self,
        title: &str,
        file: &str,
        step: impl Into<SharedString> + 'static,
        cancel: Option<Arc<AtomicBool>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.import_busy = true;
        let title = title.to_owned();
        let step = step.into();
        let mut notification = Notification::new()
            .id::<ImportNotice>()
            .autohide(false)
            .title(title)
            .message(file.to_owned())
            .content(move |_, _, cx| {
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Spinner::new().xsmall())
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(step.clone()),
                    )
                    .into_any_element()
            });
        if let Some(cancel) = cancel {
            notification = notification.on_close(move |_, _| cancel.store(true, Ordering::Relaxed));
        }
        window.push_notification(notification, cx);
    }

    /// Clear [`Workspace::import_busy`] and the toast. Every exit path calls it,
    /// so a finished import cannot leave a spinner on screen.
    pub(super) fn end_import_busy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.import_busy {
            return;
        }
        self.import_busy = false;
        window.remove_notification::<ImportNotice>(cx);
    }

    /// Where a parsed file lands: new collections by default, or the place the
    /// dialog's picker chose. The write runs off the UI thread; the answer comes
    /// back through [`Self::finish_import`].
    ///
    /// An OpenAPI document aimed at the root of an existing collection is applied
    /// to that collection instead of appended to it: a spec describes operations,
    /// so reading it again updates the requests it made rather than doubling
    /// them. Anything else, including a folder inside a collection, keeps the
    /// plain import.
    fn land_import(
        &mut self,
        pending: PendingImport,
        target: Option<Destination>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((document, target)) =
            reimport_target(pending.document.as_ref(), target.as_ref())
        {
            let document = document.clone();
            let target = target.clone();
            self.reimport_document(pending.label, document, target, window, cx);
            return;
        }
        let PendingImport { label, parsed, .. } = pending;
        let requests = parsed.request_count();
        let plural = if requests == 1 { "" } else { "s" };
        self.show_import_busy(
            "Importing",
            &label,
            format!("Saving {requests} request{plural}"),
            None,
            window,
            cx,
        );
        let store = self.store.clone();
        cx.spawn_in(window, async move |workspace, cx| {
            let landed = cx
                .background_spawn(
                    async move { land(store.as_ref(), &label, parsed, target.as_ref()) },
                )
                .await;
            workspace
                .update_in(cx, |this, window, cx| {
                    this.finish_import(landed, window, cx)
                })
                .ok();
        })
        .detach();
    }

    /// Ask where a parsed file should land. Modelled on the move dialog because
    /// the decision is the same one: one `Destination`, or the default of making
    /// new collections.
    pub(crate) fn open_import_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.import_pending.as_ref() else {
            return;
        };
        let title = format!("Import {}", pending.label);
        let requests = pending.parsed.request_count();
        let collections = pending.parsed.collections.len();

        let rows = self.panes.collections.read(cx).destinations();
        let initial = starting_destination(pending.document.as_ref(), &pending.parsed, &rows);
        let select = open_destination_select(&rows, Some("New collection(s)"), initial, window, cx);

        let workspace = cx.entity();
        let palette = Palette::new(cx);
        let metrics = Metrics::current(cx);

        // The footer button and Enter read the picker at the moment of the click,
        // not when the dialog was built.
        type Confirm = Rc<dyn Fn(&mut Window, &mut App) -> bool>;
        let confirm_workspace = workspace.clone();
        let confirm_select = select.clone();
        let confirm: Confirm = Rc::new(move |window, cx| {
            let target =
                selected_choice(&confirm_select, cx).and_then(|choice| choice.existing().cloned());
            let workspace = confirm_workspace.clone();
            window.defer(cx, move |window, cx| {
                workspace.update(cx, |workspace, cx| {
                    let Some(pending) = workspace.import_pending.take() else {
                        return;
                    };
                    workspace.land_import(pending, target, window, cx);
                });
            });
            true
        });
        let for_button = confirm.clone();
        let for_ok = confirm.clone();

        window.open_dialog(cx, move |dialog, _window, _cx| {
            let into = v_flex()
                .gap(px(metrics.space_xs))
                .child(div().text_xs().text_color(palette.muted).child("Into"))
                .child(destination_picker(&select, "Import destination"));

            let source = v_flex().gap(px(metrics.space_xs)).child(
                div().text_sm().text_color(palette.muted).child(format!(
                    "{requests} request{} in {collections} collection{}",
                    if requests == 1 { "" } else { "s" },
                    if collections == 1 { "" } else { "s" },
                )),
            );

            let cancel_workspace = workspace.clone();
            let cancel = Button::new("import-cancel")
                .label("Cancel")
                .ghost()
                .on_click(move |_, window, cx| {
                    cancel_workspace.update(cx, |workspace, _cx| {
                        workspace.import_pending = None;
                    });
                    window.close_dialog(cx);
                });
            let import = Button::new("import-confirm")
                .label("Import")
                .primary()
                .on_click({
                    let confirm = for_button.clone();
                    move |_, window, cx| {
                        if confirm(window, cx) {
                            window.close_dialog(cx);
                        }
                    }
                });

            dialog
                .title(title.clone())
                .w_112()
                .child(
                    v_flex()
                        .gap(px(metrics.space_md))
                        .py(px(metrics.space_sm))
                        .child(source)
                        .child(into),
                )
                .footer(DialogFooter::new().child(cancel).child(import))
                .on_ok({
                    let confirm = for_ok.clone();
                    move |_, window, cx| confirm(window, cx)
                })
        });
    }

    fn finish_import(
        &mut self,
        landed: Result<Report, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.end_import_busy(window, cx);
        let report = match landed {
            Ok(report) => report,
            Err(message) => {
                self.notice(&Notice::Failed(message.into()), cx);
                return;
            }
        };
        if report.is_empty() {
            self.notice(
                &Notice::Failed(format!("Nothing to import from {}.", report.label).into()),
                cx,
            );
            return;
        }

        log::debug!(target: "restbook_app::ui", "import: {}", report.summary());
        self.panes
            .collections
            .update(cx, |panel, cx| panel.reload(Some(window), cx));
        self.refresh_collection_scope(cx);
        if !report.environments.is_empty() {
            self.variables
                .update(cx, |variables, cx| variables.reload(cx));
        }
        self.open_import_report(&report, window, cx);
    }

    /// The outcome as one dialog: the counts first, then only the lists that
    /// are non-empty, so a clean import is two lines and a partial one names
    /// every item the engine or the store left out.
    fn open_import_report(&self, report: &Report, window: &mut Window, cx: &mut Context<Self>) {
        let metrics = Metrics::current(cx);
        let palette = Palette::new(cx);
        let title = format!("Import {}", report.label);
        let summary = report.summary();
        let collections = report.collections.clone();
        let environments = report.environments.clone();
        let duplicates = report.duplicates.clone();
        let skipped = report
            .skipped
            .iter()
            .map(|skip| format!("{} — {}", skip.at, skip.reason))
            .collect::<Vec<_>>();
        let notes = report
            .notes
            .iter()
            .map(|note| format!("{} — {}", note.at, note.reason))
            .collect::<Vec<_>>();

        window.open_dialog(cx, move |dialog, _window, _cx| {
            let mut body = v_flex()
                .gap(px(metrics.space_sm))
                .py(px(metrics.space_sm))
                .child(div().text_sm().child(summary.clone()));
            for (heading, rows) in [
                ("Collections", &collections),
                ("Environments", &environments),
                ("Already present", &duplicates),
                ("Skipped", &skipped),
                ("Notes", &notes),
            ] {
                if !rows.is_empty() {
                    body = body.child(section(heading, rows, &palette, metrics));
                }
            }

            let close = Button::new("import-report-close")
                .label("Close")
                .on_click(|_, window, cx| window.close_dialog(cx));

            dialog
                .title(title.clone())
                .w_112()
                .child(body)
                .footer(DialogFooter::new().child(close))
                .on_ok(|_, window, cx| {
                    window.close_dialog(cx);
                    true
                })
        });
    }
}

/// How many rows of one section the report dialog draws before it stops and
/// counts the rest. A clean import has none; a file the reader could not fully
/// understand can have thousands, and one text line each will not do.
pub(super) const REPORT_ROW_LIMIT: usize = 50;

fn section(heading: &str, rows: &[String], palette: &Palette, metrics: Metrics) -> AnyElement {
    let mut list = v_flex().gap(px(metrics.space_xs)).child(
        div()
            .text_xs()
            .text_color(palette.muted)
            .child(heading.to_owned()),
    );
    for row in rows.iter().take(REPORT_ROW_LIMIT) {
        list = list.child(div().text_sm().child(row.clone()));
    }
    if rows.len() > REPORT_ROW_LIMIT {
        list = list.child(
            div()
                .text_sm()
                .text_color(palette.muted)
                .child(format!("and {} more", rows.len() - REPORT_ROW_LIMIT)),
        );
    }
    list.into_any_element()
}

#[cfg(test)]
mod tests {
    // Named imports rather than `super::*`: the parent module glob-imports
    // `gpui_kit::*`, and that macro set shadows `#[test]`.
    use super::super::reimport::save_plan;
    use super::{land, parse, reimport_target, starting_destination, Report};
    use crate::panels::collections::{Destination, DestinationRow};
    use crate::workspace::destination_picker::DestinationChoice;
    use restbook_core::import::openapi;
    use restbook_core::{Collection, CollectionItem, Store as _};
    use restbook_store::MemoryStore;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    /// Two hosts, both JSON, so neither entry is dropped as an asset.
    const HAR: &str = r#"{
      "log": { "entries": [
        { "request": { "method": "GET", "url": "https://api.test/users", "headers": [] },
          "response": { "content": { "mimeType": "application/json" } } },
        { "request": { "method": "POST", "url": "https://auth.test/token", "headers": [] },
          "response": { "content": { "mimeType": "application/json" } } }
      ] }
    }"#;

    /// The default path: parse, then land as new collections.
    fn as_new_collections(store: &MemoryStore, file: &str, text: &str) -> Result<Report, String> {
        land(store, file, parse(file, text)?.import, None)
    }

    fn destination(store: &MemoryStore, collection: &str) -> Destination {
        Destination {
            collection: store
                .collections()
                .unwrap()
                .into_iter()
                .find(|each| each.name == collection)
                .unwrap()
                .id,
            folders: Vec::new(),
        }
    }

    fn requests_in(items: &[CollectionItem]) -> usize {
        items
            .iter()
            .map(|item| match item {
                CollectionItem::Request(_) => 1,
                CollectionItem::Folder(folder) => requests_in(&folder.items),
            })
            .sum()
    }

    /// A file of this test's own, inside a directory of its own: the batch
    /// reader is the one part of this module that touches the disk.
    fn write_file(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("restbook-import-{label}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// One request, so a batch has a second file to count.
    const ONE_HAR: &str = r#"{
      "log": { "entries": [
        { "request": { "method": "GET", "url": "https://one.test/a", "headers": [] },
          "response": { "content": { "mimeType": "application/json" } } }
      ] }
    }"#;

    /// The `.bru` text shape: a `name {` block at column 0, rows inside.
    const BRU: &str = "meta {\n  name: Ping\n}\nget {\n  url: https://x.test/ping\n}\n";

    const FOLDER_BRU: &str = "meta {\n  name: Users\n}\n";

    #[test]
    fn a_pick_of_two_files_lands_both() {
        let dir = temp_dir("batch");
        let paths = vec![
            write_file(&dir, "session.har", HAR),
            write_file(&dir, "one.har", ONE_HAR),
        ];

        let picked = super::read_and_parse(paths);
        assert_eq!(picked.label, "2 files");
        assert_eq!(picked.parsed.request_count(), 3);
        assert!(picked.document.is_none(), "a batch is not a re-import");
        assert!(picked.failure.is_none());
    }

    #[test]
    fn a_file_that_cannot_be_read_is_named_and_the_rest_land() {
        let dir = temp_dir("batch-broken");
        let paths = vec![
            write_file(&dir, "session.har", HAR),
            write_file(&dir, "broken.har", r#"{"log": {}}"#),
        ];

        let picked = super::read_and_parse(paths);
        assert_eq!(
            picked.parsed.request_count(),
            2,
            "the good file still lands"
        );
        assert_eq!(picked.parsed.skipped.len(), 1);
        assert_eq!(picked.parsed.skipped[0].at, "broken.har");
        assert!(picked.failure.is_some(), "the reason is kept for a report");
    }

    #[test]
    fn one_spec_is_still_a_reimport_and_two_are_not() {
        let dir = temp_dir("batch-specs");
        let one = write_file(&dir, "acme.json", SPEC);
        assert!(super::read_and_parse(vec![one]).document.is_some());

        let a = write_file(&dir, "a.json", SPEC);
        let b = write_file(&dir, "b.json", &SPEC.replace("\"Acme\"", "\"Other\""));
        assert!(super::read_and_parse(vec![a, b]).document.is_none());
    }

    /// A folder pick offers only the suffixes this build can read, without
    /// opening every file to find out.
    #[test]
    fn a_folder_pick_reads_only_files_the_importer_offers() {
        let dir = temp_dir("batch-folder");
        write_file(&dir, "session.har", HAR);
        write_file(&dir, "ping.bru", BRU);
        write_file(&dir, "notes.txt", "not a request file");

        let files = super::folder_files(&[dir]);
        assert_eq!(files.len(), 2);
        assert!(files.iter().any(|path| path.ends_with("session.har")));
        assert!(files.iter().any(|path| path.ends_with("ping.bru")));
    }

    /// Without a marker the pick stays one level deep, so a checkout's own
    /// files in a sub-folder are never read by accident.
    #[test]
    fn a_folder_without_a_bruno_marker_is_not_walked() {
        let dir = temp_dir("flat");
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        write_file(&dir, "session.har", HAR);
        write_file(&dir.join("nested"), "one.har", ONE_HAR);

        assert!(super::bruno_collection_files(&dir).is_none());
        assert_eq!(super::folder_files(&[dir]).len(), 1);
    }

    /// A Bruno collection puts its requests in sub-folders, so the pick walks
    /// the tree and the engine reads it back as one collection.
    #[test]
    fn a_bruno_collection_folder_is_read_as_one_collection() {
        let dir = temp_dir("bruno");
        write_file(
            &dir,
            "bruno.json",
            r#"{"version":"1","name":"Demo","type":"collection"}"#,
        );
        std::fs::create_dir_all(dir.join("Users")).unwrap();
        write_file(&dir.join("Users"), "folder.bru", FOLDER_BRU);
        write_file(&dir.join("Users"), "get.bru", BRU);

        let files = super::bruno_collection_files(&dir).expect("a marked collection");
        assert_eq!(files.len(), 3, "the marker and the two files below it");

        let picked = super::read_bruno_collection(&dir, files);
        assert!(picked.failure.is_none(), "{:?}", picked.failure);
        assert!(picked.document.is_none(), "a collection is not a re-import");
        assert_eq!(picked.parsed.collections.len(), 1);
        assert_eq!(picked.parsed.collections[0].name, "Demo");
        assert_eq!(picked.parsed.request_count(), 1);
        let CollectionItem::Folder(folder) = &picked.parsed.collections[0].items[0] else {
            panic!("expected the Users folder");
        };
        assert_eq!(folder.name, "Users");
        assert_eq!(folder.items.len(), 1);
    }

    /// A link is not walked: one pointing at an ancestor would recurse until the
    /// stack ran out, and one pointing elsewhere reads a tree nobody picked.
    #[cfg(unix)]
    #[test]
    fn a_symlink_inside_a_bruno_collection_is_not_followed() {
        let dir = temp_dir("bruno-link");
        write_file(
            &dir,
            "bruno.json",
            r#"{"version":"1","name":"Demo","type":"collection"}"#,
        );
        write_file(&dir, "ping.bru", BRU);
        std::os::unix::fs::symlink(&dir, dir.join("loop")).unwrap();

        let files = super::bruno_collection_files(&dir).expect("a marked collection");
        assert_eq!(files.len(), 2, "the marker and one request, once");
    }

    /// Picking the directory *above* a collection lands nothing, so the report
    /// says which directory to pick instead of "no files here".
    #[test]
    fn picking_above_a_bruno_collection_names_the_collection_directory() {
        let dir = temp_dir("above");
        std::fs::create_dir_all(dir.join("Demo")).unwrap();
        write_file(
            &dir.join("Demo"),
            "bruno.json",
            r#"{"version":"1","name":"Demo","type":"collection"}"#,
        );

        let picked = super::read_folder_pick(vec![dir]).expect("a reason to give");
        assert!(picked.parsed.collections.is_empty());
        let failure = picked.failure.expect("the pick reports why");
        assert!(failure.contains("pick that directory itself"), "{failure}");
    }

    /// An empty folder, and a folder with nothing readable in it, stay a
    /// silent pick rather than a destination dialog with nothing in it.
    #[test]
    fn a_folder_with_no_readable_file_is_not_a_pick() {
        let dir = temp_dir("unreadable");
        write_file(&dir, "notes.txt", "not a request file");
        assert!(super::read_folder_pick(vec![dir]).is_none());
    }

    /// Two files in one pick can name the same collection; the second is a
    /// duplicate in the same way a stored name is.
    #[test]
    fn a_collection_named_twice_in_one_pick_is_reported_once() {
        let store = MemoryStore::new();
        let parsed = restbook_core::import::BulkImport {
            collections: vec![Collection::new("1", "Same"), Collection::new("2", "Same")],
            ..Default::default()
        };

        let report = land(&store, "2 files", parsed, None).unwrap();
        assert_eq!(report.collections, ["Same"]);
        assert_eq!(report.duplicates, ["Same"]);
        assert_eq!(store.collections().unwrap().len(), 1);
    }

    #[test]
    fn a_two_host_har_lands_one_collection_per_host() {
        let store = MemoryStore::new();
        let report = as_new_collections(&store, "session.har", HAR).unwrap();

        let mut names = report.collections.clone();
        names.sort();
        assert_eq!(names, ["api.test", "auth.test"]);
        assert_eq!(report.requests, 2);
        assert!(report.skipped.is_empty());
        assert_eq!(store.collections().unwrap().len(), 2);
    }

    #[test]
    fn a_malformed_file_changes_nothing_and_names_it() {
        let store = MemoryStore::new();
        let error = as_new_collections(&store, "broken.har", r#"{"log": {}}"#).unwrap_err();

        assert!(error.contains("broken.har"), "{error}");
        assert!(error.contains("HAR"), "{error}");
        assert!(store.collections().unwrap().is_empty());
    }

    /// Every malformed shape errors with the file named, and none panics. The
    /// `.har` name forces one reader, so the corpus tests the parser, not the
    /// format guess.
    #[test]
    fn a_corpus_of_malformed_files_all_error_without_panicking() {
        let corpus = [
            "",
            "   ",
            "{",
            "[",
            "null",
            "not json",
            r#"{"log": {}}"#,
            r#"{"log": {"entries": "not a list"}}"#,
        ];
        for text in corpus {
            let store = MemoryStore::new();
            let error = as_new_collections(&store, "broken.har", text)
                .expect_err(&format!("malformed input parsed: {text:?}"));
            assert!(error.contains("broken.har"), "{text:?}: {error}");
            assert!(store.collections().unwrap().is_empty(), "{text:?}");
        }
    }

    #[test]
    fn a_guessed_reader_is_named_and_called_a_guess() {
        // `.json` is ambiguous, so the contents picked HAR and the message has
        // to say so: "no log.entries" alone does not explain why a spec was
        // read as a HAR.
        let error = parse("openapi.json", r#"{"log": {"pages": []}}"#).unwrap_err();
        assert!(
            error.contains("as a HAR log (guessed from its contents)"),
            "{error}"
        );
    }

    #[test]
    fn a_named_reader_is_not_called_a_guess() {
        let error = parse("session.har", r#"{"log": {}}"#).unwrap_err();
        assert!(
            error.contains("as a HAR log (from the file name)"),
            "{error}"
        );
    }

    #[test]
    fn an_existing_collection_is_reported_not_overwritten() {
        let store = MemoryStore::new();
        as_new_collections(&store, "session.har", HAR).unwrap();
        let second = as_new_collections(&store, "session.har", HAR).unwrap();

        assert!(second.collections.is_empty());
        assert_eq!(second.requests, 0);
        let mut names = second.duplicates.clone();
        names.sort();
        assert_eq!(names, ["api.test", "auth.test"]);
        assert_eq!(
            store.collections().unwrap().len(),
            2,
            "the first import is still the one on disk"
        );
    }

    #[test]
    fn a_bundle_carries_its_environments_across() {
        let store = MemoryStore::new();
        let bundle = r#"{"version": 1, "collections": [], "environments": [
            {"name": "dev", "vars": []}
        ]}"#;

        let report = as_new_collections(&store, "backup.json", bundle).unwrap();
        assert_eq!(report.environments, ["dev"]);
        assert_eq!(store.environments().unwrap()[0].name, "dev");
    }

    #[test]
    fn importing_into_an_existing_collection_appends_and_reports_it() {
        let store = MemoryStore::new();
        // One empty collection, and a file that parses into two: both merge
        // into the destination instead of making two new collections.
        store
            .save_collection(&Collection::new("target", "Target"))
            .unwrap();
        let target = destination(&store, "Target");

        let report = land(
            &store,
            "session.har",
            parse("session.har", HAR).unwrap().import,
            Some(&target),
        )
        .unwrap();

        assert_eq!(report.collections, ["Target"], "the destination, once");
        assert_eq!(report.requests, 2);
        assert!(report.duplicates.is_empty());
        let collections = store.collections().unwrap();
        assert_eq!(collections.len(), 1, "no new collection was made");
        assert_eq!(requests_in(&collections[0].items), 2);
    }

    #[test]
    fn a_same_name_request_is_skipped_while_the_rest_land() {
        let store = MemoryStore::new();
        as_new_collections(&store, "session.har", HAR).unwrap();
        let target = destination(&store, "api.test");

        let report = land(
            &store,
            "session.har",
            parse("session.har", HAR).unwrap().import,
            Some(&target),
        )
        .unwrap();

        assert_eq!(report.collections, ["api.test"]);
        assert_eq!(report.requests, 1, "only the request that was not there");
        assert_eq!(report.duplicates, ["GET /users"]);
        let collections = store.collections().unwrap();
        let api = collections
            .iter()
            .find(|each| each.name == "api.test")
            .unwrap();
        assert_eq!(requests_in(&api.items), 2);
    }

    const SPEC: &str = r#"{
      "openapi": "3.1.0",
      "info": { "title": "Acme" },
      "servers": [{ "url": "https://api.acme.com/v1" }],
      "paths": {
        "/ping": { "get": { "summary": "Ping" } },
        "/things": { "post": { "summary": "Create", "requestBody": { "content": {
          "application/json": { "schema": { "type": "object", "required": ["name"],
            "properties": { "name": { "type": "string" } } } } } } } }
      }
    }"#;

    /// Applying a document to an existing collection replaces the whole-document
    /// append: a spec is the collection, so reading it again updates it.
    #[test]
    fn applying_a_reimport_writes_the_merged_collection() {
        let store = MemoryStore::new();
        as_new_collections(&store, "acme.json", SPEC).unwrap();
        let original = store.collections().unwrap().remove(0);

        // The user emptied the collection, as deleting every row would.
        let mut stripped = original.clone();
        stripped.items.clear();
        store.save_collection(&stripped).unwrap();

        let plan = openapi::reimport(SPEC, &stripped).unwrap();
        assert_eq!(plan.changes.len(), 2);
        save_plan(&store, &plan.apply(&[true, true])).unwrap();

        let merged = store.collections().unwrap().remove(0);
        assert_eq!(merged.id, original.id, "the collection kept its identity");
        assert_eq!(requests_in(&merged.items), 2);
    }

    #[test]
    fn a_second_reimport_of_the_same_document_plans_nothing() {
        let store = MemoryStore::new();
        as_new_collections(&store, "acme.json", SPEC).unwrap();
        let collection = store.collections().unwrap().remove(0);

        let plan = openapi::reimport(SPEC, &collection).unwrap();
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
    }

    fn rows_named(names: &[&str]) -> Vec<DestinationRow> {
        names
            .iter()
            .map(|name| DestinationRow {
                label: (*name).to_owned(),
                target: Destination {
                    collection: format!("id-{name}"),
                    folders: Vec::new(),
                },
            })
            .collect()
    }

    /// The import that reported "1 already present" was the default landing on a
    /// name collision. A spec that names a collection opens on that collection,
    /// so the confirm reaches the review instead.
    #[test]
    fn a_spec_named_like_a_collection_opens_the_picker_on_it() {
        let document: Arc<str> = Arc::from(SPEC);
        let parsed = parse("acme.json", SPEC).unwrap().import;
        let rows = rows_named(&["Other", "Acme"]);

        match starting_destination(Some(&document), &parsed, &rows) {
            DestinationChoice::Existing(destination) => {
                assert_eq!(destination.collection, "id-Acme")
            }
            DestinationChoice::New => panic!("the collection was not chosen"),
        }
    }

    #[test]
    fn the_picker_opens_on_a_new_collection_without_a_match_or_a_spec() {
        let document: Arc<str> = Arc::from(SPEC);
        let parsed = parse("acme.json", SPEC).unwrap().import;

        // No collection of that name: nothing to update.
        let rows = rows_named(&["Other"]);
        assert!(starting_destination(Some(&document), &parsed, &rows).is_new());

        // Not a spec: the plain import is the only behaviour.
        assert!(starting_destination(None, &parsed, &rows_named(&["Acme"])).is_new());
    }

    /// A spec aimed at a folder is not a re-import: the folder is where the user
    /// asked for new requests to land, and a document describes a collection.
    #[test]
    fn only_a_spec_into_a_collection_root_is_a_reimport() {
        let document: Arc<str> = Arc::from(SPEC);
        let root = Destination {
            collection: "c".to_owned(),
            folders: Vec::new(),
        };
        let folder = Destination {
            collection: "c".to_owned(),
            folders: vec!["f".to_owned()],
        };

        assert!(reimport_target(Some(&document), Some(&root)).is_some());
        assert!(reimport_target(Some(&document), Some(&folder)).is_none());
        assert!(reimport_target(None, Some(&root)).is_none());
        assert!(reimport_target(Some(&document), None).is_none());
    }

    #[test]
    fn an_unknown_destination_fails_and_leaves_the_store_alone() {
        let store = MemoryStore::new();
        as_new_collections(&store, "session.har", HAR).unwrap();
        let target = Destination {
            collection: "gone".to_owned(),
            folders: Vec::new(),
        };

        let error = land(
            &store,
            "session.har",
            parse("session.har", HAR).unwrap().import,
            Some(&target),
        )
        .unwrap_err();

        assert!(error.contains("session.har"), "{error}");
        assert!(error.contains("gone"), "{error}");
        let collections = store.collections().unwrap();
        assert_eq!(collections.len(), 2);
        assert_eq!(
            collections
                .iter()
                .map(|each| requests_in(&each.items))
                .sum::<usize>(),
            2,
            "nothing was appended"
        );
    }
}
