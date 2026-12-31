mod copy;
mod delimiter;
pub mod doc;
mod index;
pub mod join;
pub mod matcher;
mod parse;
pub mod replace;
pub mod save;
mod shape;
mod text;
pub mod view;

use doc::Document;
use matcher::Matcher;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

const MAX_CELL_CHARS: usize = 2000;
const MAX_ROWS_PER_CALL: usize = 2000;
/// Longest text put on the clipboard at once, in bytes.
const MAX_COPY_TEXT: usize = 32 << 20;
/// Memory for changed rows of one tab, the ones undo keeps included. A
/// larger replace is only possible while saving to a new file.
const MAX_EDIT_BYTES: usize = 512 << 20;

/// Version numbers of changed rows, unique across tabs.
static EDIT_VERSION: AtomicU64 = AtomicU64::new(1);

/// Locks a mutex even if a panicking thread poisoned it; the guarded state is
/// always left consistent between statements.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Indexing of one file. Runs on a background thread; the UI polls `status`
/// until `result` is filled.
struct Job {
    total: u64,
    progress: AtomicU64,
    cancel: AtomicBool,
    result: Mutex<Option<Result<Arc<Document>, String>>>,
}

/// The current filter/sort result of a tab, as row ids.
#[derive(Default)]
struct ViewState {
    rows: Option<Arc<Vec<u32>>>,
    /// Last filter and its rows, so changing only the sort skips the scan.
    filtered: Option<(view::Filters, bool, Arc<Vec<u32>>)>,
}

/// The last replace preview, kept so that replacing right after it needs no
/// second scan.
struct Pending {
    spec: replace::Spec,
    rows: Option<Arc<Vec<u32>>>,
    header: bool,
    /// Version of the changed rows it was computed on.
    version: u64,
    changes: Vec<(usize, Arc<[u8]>)>,
}

/// Replace history of a tab.
#[derive(Default)]
struct EditState {
    undo: Vec<replace::Step>,
    /// Steps undone since the last change, to do again.
    redo: Vec<replace::Step>,
    /// Memory the steps to undo keep alive. That of `redo` is not counted, as
    /// the next change frees it.
    held: usize,
    /// Version of the changed rows written by the last save of the whole file.
    saved: Option<u64>,
    pending: Option<Pending>,
}

impl EditState {
    /// Whether there are changes no saved file has.
    fn dirty(&self, doc: &Document) -> bool {
        // Without changes the tab shows the file itself.
        !doc.edits().is_empty() && self.saved != Some(doc.edits().version)
    }
}

/// One open file. Reopening a tab replaces the whole `Tab`, so work still
/// running for the old file can never publish into the new one.
struct Tab {
    path: PathBuf,
    /// When the file was last written, as of opening it.
    modified: Option<std::time::SystemTime>,
    job: Job,
    view: Mutex<ViewState>,
    /// Bumped by every apply, clear and close; work started under an older
    /// value stops at its next check and is not published.
    epoch: AtomicU64,
    phase: AtomicU8,
    done: AtomicU64,
    total: AtomicU64,
    save_done: AtomicU64,
    save_cancel: AtomicBool,
    edit: Mutex<EditState>,
}

const PHASE_FILTER: u8 = 1;
const PHASE_SORT: u8 = 2;
const PHASE_REPLACE: u8 = 3;

impl Tab {
    fn doc(&self) -> Result<Arc<Document>, String> {
        match lock(&self.job.result).as_ref() {
            Some(Ok(doc)) => Ok(doc.clone()),
            Some(Err(e)) => Err(e.clone()),
            None => Err("file is still loading".into()),
        }
    }

    /// What became of the file since it was opened: "same", "changed" or "gone".
    fn file_state(&self) -> &'static str {
        match std::fs::metadata(&self.path) {
            Ok(m) if m.len() == self.job.total && m.modified().ok() == self.modified => "same",
            Ok(_) => "changed",
            Err(_) => "gone",
        }
    }

    fn retire(&self) {
        self.job.cancel.store(true, Relaxed);
        self.save_cancel.store(true, Relaxed);
        self.epoch.fetch_add(1, Relaxed);
    }
}

#[derive(Default)]
struct AppState {
    tabs: Mutex<HashMap<u32, Arc<Tab>>>,
    next_id: AtomicU32,
    /// The user chose to close the app with changes unsaved.
    quitting: AtomicBool,
    /// Text typed into a cell is not confirmed yet.
    typing: AtomicBool,
    /// Files the system asked to open that the page has not taken yet.
    given: Mutex<Vec<String>>,
    /// Saves under way; closing the app waits for them to clean up.
    saving: Arc<AtomicU32>,
    /// The join last counted for the page.
    counting: Mutex<Arc<Counting>>,
}

/// Progress of counting what a join gives.
#[derive(Default)]
struct Counting {
    /// Rises with every count the page asks for.
    ask: u64,
    done: AtomicU64,
    cancel: AtomicBool,
}

impl AppState {
    fn tab(&self, id: u32) -> Result<Arc<Tab>, String> {
        lock(&self.tabs).get(&id).cloned().ok_or_else(|| "tab is closed".into())
    }

    /// Whether a tab shows the file at `path`. Open files are mapped; replacing
    /// one would pull it from under its tab.
    fn is_open(&self, path: &std::path::Path) -> bool {
        let open: Vec<PathBuf> = lock(&self.tabs).values().map(|t| t.path.clone()).collect();
        // By file identity, as one file can be reached through several paths.
        open.iter().any(|p| same_file::is_same_file(p, path).unwrap_or(false))
    }

    fn any_dirty(&self) -> bool {
        let tabs: Vec<Arc<Tab>> = lock(&self.tabs).values().cloned().collect();
        tabs.iter().any(|t| {
            // Locked first, so a change being made is waited for.
            let e = lock(&t.edit);
            t.doc().is_ok_and(|doc| e.dirty(&doc))
        })
    }
}

/// Clears the progress phase however the work that set it ends.
struct PhaseReset<'a>(&'a AtomicU8);

impl Drop for PhaseReset<'_> {
    fn drop(&mut self) {
        self.0.store(0, Relaxed);
    }
}

#[derive(Serialize)]
struct Status {
    state: &'static str,
    progress: u64,
    total: u64,
    rows: usize,
    encoding: String,
    bom: bool,
    delimiter: String,
    error: Option<String>,
    suspect_quotes: bool,
    /// The delimiter does not seem to fit the rows.
    check_delimiter: bool,
    /// One that does, with the number of columns it gives.
    suggestion: Option<(String, usize)>,
}

#[derive(Serialize)]
struct Rows {
    /// File row of each returned row.
    ids: Vec<u64>,
    rows: Vec<Vec<String>>,
}

#[derive(Deserialize)]
struct SortSpec {
    column: usize,
    desc: bool,
}

#[derive(Serialize)]
struct ViewInfo {
    count: usize,
    ms: u128,
}

#[derive(Serialize)]
struct Progress {
    phase: &'static str,
    done: u64,
    total: u64,
}

/// `all_files` names the "*" filter in the interface language.
#[tauri::command]
async fn pick_file(all_files: String, app: tauri::AppHandle, window: tauri::WebviewWindow) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_parent(&window)
            .add_filter("CSV / TSV", &["csv", "tsv", "txt"])
            .add_filter(&all_files, &["*"])
            .blocking_pick_file()
            .and_then(|p| p.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .ok()
    .flatten()
}

/// Opens `path` in a new tab, or in place of tab `tab`. Returns the tab id.
/// Without `delimiter` or `encoding` they are detected.
#[tauri::command]
fn open_file(
    path: String,
    quote_aware: bool,
    delimiter: Option<String>,
    encoding: Option<text::Choice>,
    tab: Option<u32>,
    state: State<'_, AppState>,
) -> Result<u32, String> {
    let meta = std::fs::metadata(&path).map_err(|e| format!("cannot open file: {e}"))?;
    let total = meta.len();
    let new = Arc::new(Tab {
        path: PathBuf::from(&path),
        modified: meta.modified().ok(),
        job: Job {
            total,
            progress: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            result: Mutex::new(None),
        },
        view: Mutex::new(ViewState::default()),
        epoch: AtomicU64::new(0),
        phase: AtomicU8::new(0),
        done: AtomicU64::new(0),
        total: AtomicU64::new(0),
        save_done: AtomicU64::new(0),
        save_cancel: AtomicBool::new(false),
        edit: Mutex::new(EditState::default()),
    });
    let id = tab.unwrap_or_else(|| state.next_id.fetch_add(1, Relaxed) + 1);
    if let Some(old) = lock(&state.tabs).insert(id, new.clone()) {
        old.retire();
    }
    std::thread::spawn(move || {
        let job = &new.job;
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            Document::open_with(&path, quote_aware, delimiter.as_deref(), encoding, &job.progress, &job.cancel)
        }))
        .unwrap_or_else(|_| Err("internal error while indexing".into()))
        .map(Arc::new);
        *lock(&job.result) = Some(result);
    });
    Ok(id)
}

#[tauri::command]
fn close_tab(tab: u32, state: State<'_, AppState>) {
    let old = lock(&state.tabs).remove(&tab);
    if let Some(old) = old {
        old.retire();
        // Unmapping and freeing a large index is not free; keep it off the UI thread.
        std::thread::spawn(move || drop(old));
    }
}

#[tauri::command]
fn status(tab: u32, state: State<'_, AppState>) -> Result<Status, String> {
    let t = state.tab(tab)?;
    let mut s = Status {
        state: "loading",
        progress: t.job.progress.load(Relaxed),
        total: t.job.total,
        rows: 0,
        encoding: String::new(),
        bom: false,
        delimiter: String::new(),
        error: None,
        suspect_quotes: false,
        check_delimiter: false,
        suggestion: None,
    };
    match lock(&t.job.result).as_ref() {
        None => {}
        Some(Err(e)) => {
            s.state = "error";
            s.error = Some(e.clone());
        }
        Some(Ok(doc)) => {
            s.state = "ready";
            s.rows = doc.row_count();
            s.suspect_quotes = doc.suspect_quotes;
            s.encoding = doc.enc.name().to_string();
            s.bom = doc.has_bom();
            s.delimiter = doc.delimiter();
            match doc.check_delimiter() {
                delimiter::Verdict::Fits => {}
                delimiter::Verdict::Suggest(d, columns) => {
                    s.check_delimiter = true;
                    s.suggestion = Some((d, columns));
                }
                delimiter::Verdict::Unclear => s.check_delimiter = true,
            }
        }
    }
    Ok(s)
}

/// Rows `[start, start + count)` of the document, or of the tab's filter/sort
/// result when `view` is true. The page knows rows by their place in the
/// document, also in a result.
#[tauri::command]
async fn get_rows(
    tab: u32,
    start: usize,
    count: usize,
    view: bool,
    state: State<'_, AppState>,
) -> Result<Rows, String> {
    let t = state.tab(tab)?;
    let doc = t.doc()?;
    let count = count.min(MAX_ROWS_PER_CALL);
    let rows = if view {
        Some(lock(&t.view).rows.clone().ok_or("no filter is active")?)
    } else {
        None
    };
    tauri::async_runtime::spawn_blocking(move || match rows {
        Some(rows) => {
            let end = rows.len().min(start.saturating_add(count));
            let slice = &rows[start.min(end)..end];
            Rows {
                ids: slice.iter().filter_map(|&i| doc.pos_of(i as usize)).map(|p| p as u64).collect(),
                rows: doc.rows_at(slice, MAX_CELL_CHARS),
            }
        }
        None => {
            let rows = doc.rows(start, count, MAX_CELL_CHARS);
            let ids = (start..start + rows.len()).map(|i| i as u64).collect();
            Rows { ids, rows }
        }
    })
    .await
    .map_err(|e| e.to_string())
}

/// Next match at or after `from_row` (or, with `backward`, the last one
/// before it), wrapping: a row, or a view position when `view` is true.
/// With `regex`, `query` is a regular expression tested on each cell.
#[tauri::command]
#[allow(clippy::too_many_arguments)] // each is a separate argument of the call from the UI
async fn find(
    tab: u32,
    query: String,
    from_row: usize,
    view: bool,
    backward: bool,
    match_case: bool,
    regex: bool,
    state: State<'_, AppState>,
) -> Result<Option<usize>, String> {
    let t = state.tab(tab)?;
    let doc = t.doc()?;
    if query.is_empty() {
        return Ok(None);
    }
    let m = if regex {
        Matcher::regex(doc.enc, &query, match_case)?
    } else {
        Matcher::new(doc.enc, &query, match_case)?
    };
    let rows = if view {
        Some(lock(&t.view).rows.clone().ok_or("no filter is active")?)
    } else {
        None
    };
    tauri::async_runtime::spawn_blocking(move || match (rows, backward) {
        (Some(rows), false) => doc.find_in_view(&m, &rows, from_row),
        (Some(rows), true) => doc.find_in_view_back(&m, &rows, from_row),
        (None, false) => doc.find(&m, from_row),
        (None, true) => doc.find_back(&m, from_row),
    })
    .await
    .map_err(|e| e.to_string())
}

/// Full text of one row, for copying (display rows are cut).
#[tauri::command]
async fn get_row_text(tab: u32, row: usize, state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let doc = state.tab(tab)?.doc()?;
    if row >= doc.row_count() {
        return Err("row out of range".into());
    }
    let row = doc.id_at(row);
    if !doc.can_copy(row) {
        return Err("the row is too long to copy".into());
    }
    tauri::async_runtime::spawn_blocking(move || doc.full_cells(row)).await.map_err(|e| e.to_string())
}

/// Rows `[start, start + count)`, as in `get_rows`, with the cells of `cols`
/// in full, as tab-separated text. `rest` adds the cells from that column on,
/// for whole rows: the page knows only the columns of rows it has shown.
#[tauri::command]
async fn copy_cells(
    tab: u32,
    start: usize,
    count: usize,
    cols: Vec<usize>,
    rest: Option<usize>,
    view: bool,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let t = state.tab(tab)?;
    let doc = t.doc()?;
    let rows = view_rows(&t, view)?;
    let total = rows.as_ref().map_or(doc.row_count(), |r| r.len());
    if start.checked_add(count).is_none_or(|end| end > total) {
        return Err("row out of range".into());
    }
    tauri::async_runtime::spawn_blocking(move || match rows {
        Some(rows) => copy::block(&doc, count, |i| rows[start + i] as usize, &cols, rest, MAX_COPY_TEXT),
        None => copy::block(&doc, count, |i| doc.id_at(start + i), &cols, rest, MAX_COPY_TEXT),
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Filters and/or sorts the tab's file. The last filter result is kept, so a
/// new sort on the same filter skips the scan.
#[tauri::command]
async fn apply_view(
    tab: u32,
    filter: Option<view::Filters>,
    sort: Option<SortSpec>,
    header: bool,
    state: State<'_, AppState>,
) -> Result<ViewInfo, String> {
    let t = state.tab(tab)?;
    t.doc()?;
    tauri::async_runtime::spawn_blocking(move || {
        let my = t.epoch.fetch_add(1, Relaxed) + 1;
        let cancelled = || t.epoch.load(Relaxed) != my;
        // Taken after the bump: a replace published later stops this work.
        let doc = t.doc()?;
        let _reset = PhaseReset(&t.phase);
        let started = Instant::now();
        let n = doc.row_count();
        if doc.id_end() > u32::MAX as usize {
            return Err("too many rows to filter or sort".into());
        }
        let first = usize::from(header).min(n);
        let cached = lock(&t.view).filtered.clone();
        let filtered = match &filter {
            None => None,
            Some(f) => match cached {
                Some((cf, ch, rows)) if &cf == f && ch == header => Some(rows),
                _ => {
                    t.phase.store(PHASE_FILTER, Relaxed);
                    t.done.store(0, Relaxed);
                    t.total.store((n - first) as u64, Relaxed);
                    let rows = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        view::filter(&doc, first, f, &t.done, &cancelled)
                    }))
                    .unwrap_or_else(|_| Err("internal error while filtering".into()))?;
                    Some(Arc::new(rows))
                }
            },
        };
        let base = match &filtered {
            Some(rows) => rows.clone(),
            None => Arc::new(doc.ids(first..n)),
        };
        let rows = match sort {
            None => base,
            Some(s) => {
                t.phase.store(PHASE_SORT, Relaxed);
                t.done.store(0, Relaxed);
                t.total.store(base.len() as u64, Relaxed);
                let sorted = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    view::sort(&doc, &base, s.column, s.desc, &t.done, &cancelled)
                }))
                .unwrap_or_else(|_| Err("internal error while sorting".into()))?;
                Arc::new(sorted)
            }
        };
        let mut v = lock(&t.view);
        // Checked under the lock that `clear_view` also holds while bumping.
        if cancelled() {
            return Err("cancelled".into());
        }
        if let (Some(f), Some(rows)) = (filter, filtered) {
            v.filtered = Some((f, header, rows));
        }
        let info = ViewInfo { count: rows.len(), ms: started.elapsed().as_millis() };
        v.rows = Some(rows);
        Ok(info)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn clear_view(tab: u32, state: State<'_, AppState>) -> Result<(), String> {
    let t = state.tab(tab)?;
    let mut v = lock(&t.view);
    t.epoch.fetch_add(1, Relaxed);
    v.rows = None;
    v.filtered = None;
    Ok(())
}

/// Stops a running filter or sort; the result shown before it stays.
#[tauri::command]
fn cancel_view(tab: u32, state: State<'_, AppState>) -> Result<(), String> {
    state.tab(tab)?.epoch.fetch_add(1, Relaxed);
    Ok(())
}

/// Position of row `row` in the filter/sort result, if it is there.
#[tauri::command]
async fn locate(tab: u32, row: usize, state: State<'_, AppState>) -> Result<Option<usize>, String> {
    let t = state.tab(tab)?;
    let doc = t.doc()?;
    let rows = view_rows(&t, true)?.ok_or("no filter is active")?;
    if row >= doc.row_count() {
        return Err("row out of range".into());
    }
    let id = doc.id_at(row);
    tauri::async_runtime::spawn_blocking(move || rows.par_iter().position_any(|&r| r as usize == id))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn view_progress(tab: u32, state: State<'_, AppState>) -> Result<Progress, String> {
    let t = state.tab(tab)?;
    Ok(Progress {
        phase: match t.phase.load(Relaxed) {
            PHASE_FILTER => "filter",
            PHASE_SORT => "sort",
            PHASE_REPLACE => "replace",
            _ => "",
        },
        done: t.done.load(Relaxed),
        total: t.total.load(Relaxed),
    })
}

#[derive(Serialize)]
struct PreviewInfo {
    rows: u64,
    cells: u64,
    hits: u64,
    unwritable: u64,
    long_rows: u64,
    too_big: bool,
    ms: u128,
}

#[derive(Serialize)]
struct EditInfo {
    /// Rows changed, or brought back by an undo.
    rows: usize,
    /// Steps left to undo, and to do again.
    undo: usize,
    redo: usize,
    dirty: bool,
    /// The row as it is now, if only one was changed.
    row: Option<RowNow>,
    /// "rows" or "columns" if some were deleted or brought back, "added" if rows
    /// were added or taken out again, else "". An added column is "columns".
    shape: &'static str,
    /// Rows in the document, and in the filter/sort result if there is one.
    total: usize,
    shown: Option<usize>,
    /// The first row, which can be another one now.
    first: Vec<String>,
}

#[derive(Serialize)]
struct RowNow {
    id: usize,
    cells: Vec<String>,
    /// The first column an undo changed, to show it.
    col: Option<usize>,
}

/// `one` is the place of the only row changed.
fn edit_info(t: &Tab, e: &EditState, doc: &Document, rows: usize, one: Option<usize>) -> EditInfo {
    let cells = |pos| doc.rows(pos, 1, MAX_CELL_CHARS).pop().unwrap_or_default();
    EditInfo {
        rows,
        undo: e.undo.len(),
        redo: e.redo.len(),
        dirty: e.dirty(doc),
        row: one.map(|id| RowNow { id, cells: cells(id), col: None }),
        shape: "",
        total: doc.row_count(),
        shown: lock(&t.view).rows.as_ref().map(|r| r.len()),
        first: cells(0),
    }
}

/// The filter/sort result if `view` is true.
fn view_rows(t: &Tab, view: bool) -> Result<Option<Arc<Vec<u32>>>, String> {
    Ok(if view { Some(lock(&t.view).rows.clone().ok_or("no filter is active")?) } else { None })
}

/// What a change does to the filter/sort result.
enum Swap {
    None,
    /// Other rows at these places of this result.
    Part(Arc<Vec<u32>>, Range<usize>, Vec<u32>),
    /// Rows that are no longer there leave it.
    Gone,
}

/// Makes `doc` the tab's document. A filter or sort still running read the
/// old rows, so it is stopped, and the kept filter result is dropped. The rows
/// shown stay as they are until the next filter or sort, except for `swap`.
fn publish(t: &Tab, doc: Arc<Document>, swap: Swap) {
    let mut v = lock(&t.view);
    if let Some(rows) = &v.rows {
        let new = match swap {
            Swap::None => None,
            Swap::Part(of, old, new) if Arc::ptr_eq(&of, rows) => Some([&rows[..old.start], &new, &rows[old.end..]].concat()),
            _ => Some(rows.par_iter().copied().filter(|&r| doc.pos_of(r as usize).is_some()).collect()),
        };
        if let Some(new) = new {
            v.rows = Some(Arc::new(new));
        }
    }
    // The document first: work that starts after the bump must find it.
    *lock(&t.job.result) = Some(Ok(doc));
    t.epoch.fetch_add(1, Relaxed);
    v.filtered = None;
}

/// Counts what replacing would change, in the filter/sort result with `view`
/// or else in every row but the header. The changes are kept for `replace`.
#[tauri::command]
async fn replace_preview(
    tab: u32,
    spec: replace::Spec,
    view: bool,
    header: bool,
    state: State<'_, AppState>,
) -> Result<PreviewInfo, String> {
    let t = state.tab(tab)?;
    let r = replace::Replacer::new(t.doc()?.enc, &spec)?;
    let rows = view_rows(&t, view)?;
    tauri::async_runtime::spawn_blocking(move || {
        let my = t.epoch.fetch_add(1, Relaxed) + 1;
        let cancelled = || t.epoch.load(Relaxed) != my;
        // Taken after the bump: a replace published later stops this count.
        let doc = t.doc()?;
        let _reset = PhaseReset(&t.phase);
        let started = Instant::now();
        let n = doc.row_count();
        let first = usize::from(header).min(n);
        lock(&t.edit).pending = None;
        let budget = MAX_EDIT_BYTES.saturating_sub(doc.edits().bytes + lock(&t.edit).held);
        t.phase.store(PHASE_REPLACE, Relaxed);
        t.done.store(0, Relaxed);
        t.total.store(rows.as_ref().map_or(n - first, |v| v.len()) as u64, Relaxed);
        let p = std::panic::catch_unwind(AssertUnwindSafe(|| match &rows {
            Some(v) => replace::preview(&doc, &r, v.len(), |i| v[i] as usize, budget, &t.done, &cancelled),
            None => replace::preview(&doc, &r, n - first, |i| doc.id_at(i + first), budget, &t.done, &cancelled),
        }))
        .unwrap_or_else(|_| Err("internal error while replacing".into()))?;
        let info = PreviewInfo {
            rows: p.rows,
            cells: p.cells,
            hits: p.hits,
            unwritable: p.unwritable,
            long_rows: p.long_rows,
            too_big: p.too_big,
            ms: started.elapsed().as_millis(),
        };
        if !p.too_big && !cancelled() {
            let version = doc.edits().version;
            lock(&t.edit).pending = Some(Pending { spec, rows, header, version, changes: p.changes });
        }
        Ok(info)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Makes the changes of the last preview, which must be for the same
/// replace on the same rows.
#[tauri::command]
async fn replace(
    tab: u32,
    spec: replace::Spec,
    view: bool,
    header: bool,
    state: State<'_, AppState>,
) -> Result<EditInfo, String> {
    let t = state.tab(tab)?;
    let rows = view_rows(&t, view)?;
    tauri::async_runtime::spawn_blocking(move || {
        // Read under the lock, so a replace or undo that runs at the same time
        // cannot have published a newer document meanwhile.
        let mut e = lock(&t.edit);
        let doc = t.doc()?;
        let same_rows = |p: &Pending| match (&p.rows, &rows) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        let p = e
            .pending
            .take()
            .filter(|p| p.spec == spec && p.header == header && p.version == doc.edits().version && same_rows(p))
            .ok_or("count the changes again")?;
        let changed = p.changes.len();
        if changed == 0 {
            return Ok(edit_info(&t, &e, &doc, 0, None));
        }
        let doc = change(&t, &mut e, &doc, replace::commit(doc.edits(), p.changes, next_version()), Swap::None);
        Ok(edit_info(&t, &e, &doc, changed, None))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn next_version() -> u64 {
    EDIT_VERSION.fetch_add(1, Relaxed)
}

/// Makes a change the tab's document and keeps the step that undoes it.
fn change(
    t: &Tab,
    e: &mut EditState,
    doc: &Document,
    (next, step): (doc::Edits, replace::Step),
    swap: Swap,
) -> Arc<Document> {
    e.pending = None;
    e.redo.clear();
    e.held += replace::step_bytes(&step);
    e.undo.push(step);
    let doc = Arc::new(doc.with_edits(next));
    publish(t, doc.clone(), swap);
    doc
}

/// Deletes rows `[start, start + count)`, as in `get_rows`.
#[tauri::command]
async fn delete_rows(
    tab: u32,
    start: usize,
    count: usize,
    view: bool,
    state: State<'_, AppState>,
) -> Result<EditInfo, String> {
    let t = state.tab(tab)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut e = lock(&t.edit);
        let doc = t.doc()?;
        let rows = view_rows(&t, view)?;
        let total = rows.as_ref().map_or(doc.row_count(), |r| r.len());
        let end = start.checked_add(count).filter(|&end| count > 0 && end <= total).ok_or("row out of range")?;
        let gone = match &rows {
            None => std::iter::once(start..end).collect(),
            Some(rows) => {
                let mut places: Vec<usize> =
                    rows[start..end].par_iter().filter_map(|&r| doc.pos_of(r as usize)).collect();
                places.par_sort_unstable();
                places.chunk_by(|a, b| a + 1 == *b).map(|run| run[0]..run[0] + run.len()).collect::<Vec<_>>()
            }
        };
        let budget = MAX_EDIT_BYTES.saturating_sub(doc.edits().bytes_but_order() + e.held);
        let step = replace::delete_rows(&doc, &gone, budget, next_version())?;
        let swap = rows.map_or(Swap::None, |rows| Swap::Part(rows, start..end, Vec::new()));
        let doc = change(&t, &mut e, &doc, step, swap);
        Ok(EditInfo { shape: "rows", ..edit_info(&t, &e, &doc, count, None) })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Adds `count` empty rows before row `at`, as in `get_rows`, or after it.
#[tauri::command]
async fn add_rows(
    tab: u32,
    at: usize,
    after: bool,
    count: usize,
    view: bool,
    state: State<'_, AppState>,
) -> Result<EditInfo, String> {
    let t = state.tab(tab)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut e = lock(&t.edit);
        let doc = t.doc()?;
        let rows = view_rows(&t, view)?;
        let like = match &rows {
            None => Some(at).filter(|&at| at < doc.row_count()),
            Some(rows) => rows.get(at).and_then(|&r| doc.pos_of(r as usize)),
        };
        let like = like.ok_or("row out of range")?;
        let ids = doc.id_end()..doc.id_end().saturating_add(count);
        if view && ids.end > u32::MAX as usize {
            return Err("too many rows to filter or sort".into());
        }
        let budget = MAX_EDIT_BYTES.saturating_sub(doc.edits().bytes_but_order() + e.held);
        let step = replace::add_rows(&doc, like + usize::from(after), count, like, budget, next_version())?;
        let at = at + usize::from(after);
        let swap = rows.map_or(Swap::None, |rows| Swap::Part(rows, at..at, ids.map(|id| id as u32).collect()));
        let doc = change(&t, &mut e, &doc, step, swap);
        Ok(EditInfo { shape: "added", ..edit_info(&t, &e, &doc, count, None) })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Adds an empty column before column `at`. `name` goes to the first row, if
/// that has the column names.
#[tauri::command]
async fn add_column(tab: u32, at: usize, name: Option<String>, state: State<'_, AppState>) -> Result<EditInfo, String> {
    let t = state.tab(tab)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut e = lock(&t.edit);
        let doc = t.doc()?;
        if at > doc::MAX_RECORD_BYTES {
            return Err("column out of range".into());
        }
        let name = name.as_deref().filter(|_| doc.row_count() > 0).map(|n| (doc.id_at(0), n));
        let (edits, step) = replace::add_column(&doc, at, name, next_version())?;
        if edits.bytes + e.held + replace::step_bytes(&step) > MAX_EDIT_BYTES {
            return Err("too many changes to keep in memory".into());
        }
        let doc = change(&t, &mut e, &doc, (edits, step), Swap::None);
        Ok(EditInfo { shape: "columns", ..edit_info(&t, &e, &doc, 0, None) })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Deletes the columns `cols` from every row.
#[tauri::command]
async fn delete_columns(tab: u32, mut cols: Vec<usize>, state: State<'_, AppState>) -> Result<EditInfo, String> {
    let t = state.tab(tab)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut e = lock(&t.edit);
        let doc = t.doc()?;
        cols.sort_unstable();
        cols.dedup();
        let step = replace::delete_columns(&doc, &cols, next_version());
        if step.0.bytes + e.held > MAX_EDIT_BYTES {
            return Err("too many changes to keep in memory".into());
        }
        let doc = change(&t, &mut e, &doc, step, Swap::None);
        Ok(EditInfo { shape: "columns", ..edit_info(&t, &e, &doc, 0, None) })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Whole text of one cell, to be edited.
#[tauri::command]
async fn get_cell(tab: u32, row: usize, col: usize, state: State<'_, AppState>) -> Result<String, String> {
    let doc = state.tab(tab)?.doc()?;
    if row >= doc.row_count() {
        return Err("row out of range".into());
    }
    replace::cell_text(&doc, doc.id_at(row), col)
}

/// Puts `text` in one cell, which held `old`, or anything without it.
#[tauri::command]
async fn set_cell(
    tab: u32,
    row: usize,
    col: usize,
    old: Option<String>,
    text: String,
    state: State<'_, AppState>,
) -> Result<EditInfo, String> {
    let t = state.tab(tab)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut e = lock(&t.edit);
        let doc = t.doc()?;
        if row >= doc.row_count() {
            return Err("row out of range".into());
        }
        let id = doc.id_at(row);
        let rec = replace::set_cell(&doc, id, col, old.as_deref(), &text)?;
        if rec[..] == doc.full_record(id)[..] {
            return Ok(edit_info(&t, &e, &doc, 0, Some(row)));
        }
        if doc.edits().bytes + e.held + doc::entry_bytes(&rec) > MAX_EDIT_BYTES {
            return Err("too many changes to keep in memory".into());
        }
        let doc = change(&t, &mut e, &doc, replace::commit(doc.edits(), vec![(id, rec.into())], next_version()), Swap::None);
        Ok(edit_info(&t, &e, &doc, 1, Some(row)))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Writes `values` over the cells of `cols` in rows `[start, start + count)`,
/// as in `get_rows`, starting over where there are fewer values than cells.
/// All of it is one step to undo; nothing changes if a cell cannot be written.
#[tauri::command]
#[allow(clippy::too_many_arguments)] // each is a separate argument of the call from the UI
async fn fill_cells(
    tab: u32,
    start: usize,
    count: usize,
    cols: Vec<usize>,
    values: Vec<Vec<String>>,
    view: bool,
    state: State<'_, AppState>,
) -> Result<EditInfo, String> {
    let t = state.tab(tab)?;
    tauri::async_runtime::spawn_blocking(move || {
        let my = t.epoch.fetch_add(1, Relaxed) + 1;
        let cancelled = || t.epoch.load(Relaxed) != my;
        // Taken after the bump: a change published later stops this one.
        let doc = t.doc()?;
        let rows = view_rows(&t, view)?;
        let total = rows.as_ref().map_or(doc.row_count(), |r| r.len());
        if start.checked_add(count).is_none_or(|end| end > total) {
            return Err("row out of range".into());
        }
        let f = replace::Fill::new(doc.enc, cols, &values)?;
        let _reset = PhaseReset(&t.phase);
        let budget = MAX_EDIT_BYTES.saturating_sub(doc.edits().bytes + lock(&t.edit).held);
        t.done.store(0, Relaxed);
        t.total.store(count as u64, Relaxed);
        t.phase.store(PHASE_REPLACE, Relaxed);
        let row_at = |i| rows.as_ref().map_or_else(|| doc.id_at(start + i), |r| r[start + i] as usize);
        let changes = replace::fill(&doc, &f, count, row_at, budget, &t.done, &cancelled)?;
        let mut e = lock(&t.edit);
        if cancelled() {
            return Err("cancelled".into());
        }
        let changed = changes.len();
        let one = if let [(id, _)] = changes[..] { doc.pos_of(id) } else { None };
        if changed == 0 {
            return Ok(edit_info(&t, &e, &doc, 0, None));
        }
        let doc = change(&t, &mut e, &doc, replace::commit(doc.edits(), changes, next_version()), Swap::None);
        Ok(edit_info(&t, &e, &doc, changed, one))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Tells whether text is being typed into a cell, which closing the app
/// would lose.
#[tauri::command]
fn set_typing(on: bool, state: State<'_, AppState>) {
    state.typing.store(on, Relaxed);
}

/// Forgets the changes the last preview kept.
#[tauri::command]
fn drop_count(tab: u32, state: State<'_, AppState>) -> Result<(), String> {
    lock(&state.tab(tab)?.edit).pending = None;
    Ok(())
}

/// Undoes the last change, or with `again` does the last one undone again.
#[tauri::command]
async fn undo(tab: u32, again: bool, state: State<'_, AppState>) -> Result<EditInfo, String> {
    let t = state.tab(tab)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut e = lock(&t.edit);
        let doc = t.doc()?;
        let step = if again { e.redo.pop() } else { e.undo.pop() }.ok_or("nothing to undo")?;
        if !again {
            e.held -= replace::step_bytes(&step);
        }
        e.pending = None;
        let (shape, swap) = match step.shape {
            replace::Reshape::None => ("", Swap::None),
            replace::Reshape::Rows(_) => ("rows", Swap::None),
            replace::Reshape::Out(_) => ("added", Swap::Gone),
            replace::Reshape::Columns | replace::Reshape::Again(_) => ("columns", Swap::None),
        };
        let one = if let ("", [(id, _)]) = (shape, &step.rows[..]) { doc.pos_of(*id) } else { None };
        let changed = step.rows.len();
        let before = doc.row_count();
        let cells = |doc: &Document| one.and_then(|pos| doc.rows(pos, 1, MAX_CELL_CHARS).pop()).unwrap_or_default();
        let old = cells(&doc);
        let (edits, back) = replace::turn(&doc, step, next_version());
        if again {
            e.held += replace::step_bytes(&back);
            e.undo.push(back);
        } else {
            e.redo.push(back);
        }
        let doc = Arc::new(doc.with_edits(edits));
        publish(&t, doc.clone(), swap);
        let back = doc.row_count().abs_diff(before);
        let mut info = EditInfo { shape, ..edit_info(&t, &e, &doc, changed.max(back), one) };
        if let Some(row) = &mut info.row {
            row.col = (0..old.len().max(row.cells.len())).find(|&c| old.get(c) != row.cells.get(c));
        }
        Ok(info)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Files named on a command line. Paths are relative to `cwd`, and options,
/// which the app has none of, are skipped.
fn named_files(args: impl IntoIterator<Item = String>, cwd: &std::path::Path) -> Vec<String> {
    let files = args.into_iter().skip(1).filter(|a| !a.is_empty() && !a.starts_with('-'));
    files.map(|a| cwd.join(a).to_string_lossy().into_owned()).collect()
}

/// Keeps files for the page, which may still be loading, tells it, and brings
/// the window to the front.
fn give_files(app: &tauri::AppHandle, files: Vec<String>) {
    lock(&app.state::<AppState>().given).extend(files);
    let _ = app.emit("files-given", ());
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// The files given since the last call.
#[tauri::command]
fn take_files(state: State<'_, AppState>) -> Vec<String> {
    std::mem::take(&mut *lock(&state.given))
}

/// The tab that has this file open, however its path is written. A file that
/// changed since is not the one the tab shows.
#[tauri::command]
async fn tab_of(path: String, state: State<'_, AppState>) -> Result<Option<u32>, String> {
    let open: Vec<(u32, Arc<Tab>)> = lock(&state.tabs).iter().map(|(id, t)| (*id, t.clone())).collect();
    let failed = |t: &Tab| matches!(&*lock(&t.job.result), Some(Err(_)));
    // Names first: a tab on a network drive that went away is slow to ask about.
    let name = |p: &std::path::Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let same = |t: &Tab| {
        name(&t.path) == name(path.as_ref()) && same_file::is_same_file(&t.path, &path).unwrap_or(false)
    };
    Ok(open.iter().find(|(_, t)| !failed(t) && same(t) && t.file_state() == "same").map(|(id, _)| *id))
}

/// See `Tab::file_state`. Can take a while on a network drive.
#[tauri::command]
async fn file_state(tab: u32, state: State<'_, AppState>) -> Result<&'static str, String> {
    let t = state.tab(tab)?;
    tauri::async_runtime::spawn_blocking(move || t.file_state()).await.map_err(|e| e.to_string())
}

/// Whether a tab has changes no saved file has.
#[tauri::command]
async fn has_unsaved(state: State<'_, AppState>) -> Result<bool, String> {
    Ok(state.any_dirty())
}

/// Closes the app even with unsaved changes; the user has been asked.
#[tauri::command]
fn quit(app: tauri::AppHandle, state: State<'_, AppState>) {
    state.quitting.store(true, Relaxed);
    app.exit(0);
}

#[tauri::command]
async fn pick_save_path(
    dir: String,
    name: String,
    all_files: String,
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_parent(&window)
            .set_directory(dir)
            .set_file_name(name)
            .add_filter("CSV / TSV", &["csv", "tsv", "txt"])
            .add_filter(&all_files, &["*"])
            .blocking_save_file()
            .and_then(|p| p.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .ok()
    .flatten()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveRequest {
    path: PathBuf,
    delimiter: String,
    encoding: save::Target,
    /// Save the filter/sort result instead of the whole file.
    view: bool,
    /// The first file row is a header, which the result does not include.
    header: bool,
    allow_lossy: bool,
    /// Replace while saving, in every row but the header.
    #[serde(default)]
    replace: Option<replace::Spec>,
}

#[derive(Serialize)]
struct SaveInfo {
    saved: bool,
    rows: u64,
    lossy_rows: u64,
    first_lossy: Option<u64>,
    ms: u128,
    /// Changes are left that no saved file has.
    dirty: bool,
}

/// Counts a save as under way for as long as it lives.
struct Saving(Arc<AtomicU32>);

impl Saving {
    fn start(count: &Arc<AtomicU32>) -> Self {
        count.fetch_add(1, Relaxed);
        Self(count.clone())
    }
}

impl Drop for Saving {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

/// Cancels running saves and gives them a moment to delete their files.
fn stop_saves(state: &AppState) {
    for t in lock(&state.tabs).values() {
        t.save_cancel.store(true, Relaxed);
    }
    let started = Instant::now();
    while state.saving.load(Relaxed) > 0 && started.elapsed().as_secs() < 5 {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Writes the tab to another file. Nothing is saved, and `saved` is false, if
/// characters would be lost and the request does not allow it.
#[tauri::command]
async fn save_as(tab: u32, request: SaveRequest, state: State<'_, AppState>) -> Result<SaveInfo, String> {
    let t = state.tab(tab)?;
    let doc = t.doc()?;
    if state.is_open(&request.path) {
        return Err("the file is open".into());
    }
    let rows = view_rows(&t, request.view)?;
    let replacer = request.replace.as_ref().map(|s| replace::Replacer::new(doc.enc, s)).transpose()?;
    t.save_done.store(0, Relaxed);
    t.save_cancel.store(false, Relaxed);
    let saving = Saving::start(&state.saving);
    tauri::async_runtime::spawn_blocking(move || {
        let _saving = saving;
        let started = Instant::now();
        let head = usize::from(request.header && doc.row_count() > 0);
        let options = save::Options {
            delimiter: &request.delimiter,
            target: request.encoding,
            allow_lossy: request.allow_lossy,
            replace: replacer.as_ref().map(|r| (r, (head == 1).then(|| doc.id_at(0)))),
        };
        let o = std::panic::catch_unwind(AssertUnwindSafe(|| match &rows {
            None => save::save(&doc, &request.path, doc.row_count(), |i| doc.id_at(i), &options, &t.save_done, &t.save_cancel),
            Some(v) => {
                let row_at = |i: usize| if i < head { doc.id_at(0) } else { v[i - head] as usize };
                save::save(&doc, &request.path, v.len() + head, row_at, &options, &t.save_done, &t.save_cancel)
            }
        }))
        .unwrap_or_else(|_| Err("internal error while saving".into()))?;
        let mut e = lock(&t.edit);
        // Only a copy of the whole file, as shown, counts as saving the changes.
        if o.saved && rows.is_none() && replacer.is_none() {
            e.saved = Some(doc.edits().version);
        }
        let dirty = t.doc().is_ok_and(|now| e.dirty(&now));
        Ok(SaveInfo {
            saved: o.saved,
            rows: o.rows,
            lossy_rows: o.lossy_rows,
            first_lossy: o.first_lossy.and_then(|id| doc.pos_of(id as usize)).map(|p| p as u64),
            ms: started.elapsed().as_millis(),
            dirty,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JoinRequest {
    /// The tab whose columns are added.
    other: u32,
    spec: join::Spec,
    /// Join the filter/sort result instead of the whole file.
    view: bool,
    /// The first row is a header, on each side.
    header: bool,
    other_header: bool,
}

/// Names of all columns, however many; those without one are empty.
#[tauri::command]
async fn join_columns(tab: u32, state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let doc = state.tab(tab)?.doc()?;
    tauri::async_runtime::spawn_blocking(move || join::columns(&doc)).await.map_err(|e| e.to_string())
}

/// Runs `then` on the join that `request` asks for, off the UI thread. A tab
/// in `saving` can stop it like a save.
async fn with_join<T: Send + 'static>(
    left: (Arc<Document>, Option<Arc<Vec<u32>>>),
    right: Arc<Document>,
    request: JoinRequest,
    counting: Arc<Counting>,
    saving: Option<Arc<Tab>>,
    then: impl FnOnce(&join::Join<'_, &(dyn Fn(usize) -> usize + Sync)>) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (doc, rows) = left;
        let head = usize::from(request.header && doc.row_count() > 0);
        let n = rows.as_ref().map_or(doc.row_count(), |v| v.len() + head);
        let row_at = |i: usize| match &rows {
            Some(v) if i >= head => v[i - head] as usize,
            _ => doc.id_at(i),
        };
        std::panic::catch_unwind(AssertUnwindSafe(|| {
            let j = join::Join::new(
                &doc,
                n,
                &row_at as &(dyn Fn(usize) -> usize + Sync),
                request.header,
                &right,
                request.other_header,
                &request.spec,
                &counting.done,
                saving.as_ref().map_or(&counting.cancel, |t| &t.save_cancel),
            )?;
            then(&j)
        }))
        .unwrap_or_else(|_| Err("internal error while joining".into()))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Counts what a join gives. A count still running for the page is stopped.
#[tauri::command]
async fn join_preview(
    tab: u32,
    request: JoinRequest,
    ask: u64,
    state: State<'_, AppState>,
) -> Result<join::Summary, String> {
    let (t, other) = (state.tab(tab)?, state.tab(request.other)?);
    let left = (t.doc()?, view_rows(&t, request.view)?);
    let counting = Arc::new(Counting { ask, ..Default::default() });
    {
        let mut last = lock(&state.counting);
        // Calls can arrive out of order.
        if last.ask > ask {
            return Err("cancelled".into());
        }
        last.cancel.store(true, Relaxed);
        *last = counting.clone();
    }
    with_join(left, other.doc()?, request, counting, None, |j| Ok(j.summary().clone())).await
}

/// Rows read so far by the running count.
#[tauri::command]
fn join_progress(state: State<'_, AppState>) -> u64 {
    lock(&state.counting).done.load(Relaxed)
}

#[tauri::command]
fn cancel_join_preview(state: State<'_, AppState>) {
    lock(&state.counting).cancel.store(true, Relaxed);
}

/// Writes a join to a new file, like `save_as`. It counts once more first, with
/// `join_progress`; then `save_progress` gives the rows written. `cancel_save`
/// stops both.
#[tauri::command]
async fn join_save(
    tab: u32,
    request: JoinRequest,
    path: PathBuf,
    allow_lossy: bool,
    state: State<'_, AppState>,
) -> Result<SaveInfo, String> {
    let (t, other) = (state.tab(tab)?, state.tab(request.other)?);
    let left = (t.doc()?, view_rows(&t, request.view)?);
    if state.is_open(&path) {
        return Err("the file is open".into());
    }
    t.save_done.store(0, Relaxed);
    t.save_cancel.store(false, Relaxed);
    let saving = Saving::start(&state.saving);
    let started = Instant::now();
    let doc = left.0.clone();
    let counting = {
        let mut last = lock(&state.counting);
        *last = Arc::new(Counting { ask: last.ask, ..Default::default() });
        last.clone()
    };
    with_join(left, other.doc()?, request, counting, Some(t.clone()), move |j| {
        let _saving = saving;
        let o = j.save(&path, allow_lossy, &t.save_done, &t.save_cancel)?;
        Ok(SaveInfo {
            saved: o.saved,
            rows: o.rows,
            lossy_rows: o.lossy_rows,
            first_lossy: o.first_lossy.and_then(|id| doc.pos_of(id as usize)).map(|p| p as u64),
            ms: started.elapsed().as_millis(),
            dirty: lock(&t.edit).dirty(&doc),
        })
    })
    .await
}

/// Rows written so far by the running save.
#[tauri::command]
fn save_progress(tab: u32, state: State<'_, AppState>) -> Result<u64, String> {
    Ok(state.tab(tab)?.save_done.load(Relaxed))
}

#[tauri::command]
fn cancel_save(tab: u32, state: State<'_, AppState>) -> Result<(), String> {
    state.tab(tab)?.save_cancel.store(true, Relaxed);
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let args = std::env::args_os().map(|a| a.to_string_lossy().into_owned());
    let given = named_files(args, &std::env::current_dir().unwrap_or_default());
    tauri::Builder::default()
        // First, so that a second start ends before it does anything else.
        .plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            give_files(app, named_files(args, cwd.as_ref()));
        }))
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState { given: Mutex::new(given), ..Default::default() })
        .invoke_handler(tauri::generate_handler![
            pick_file,
            take_files,
            tab_of,
            file_state,
            open_file,
            close_tab,
            status,
            get_rows,
            find,
            get_row_text,
            copy_cells,
            apply_view,
            clear_view,
            cancel_view,
            locate,
            view_progress,
            pick_save_path,
            save_as,
            save_progress,
            join_columns,
            join_preview,
            join_progress,
            cancel_join_preview,
            join_save,
            cancel_save,
            replace_preview,
            replace,
            get_cell,
            set_cell,
            fill_cells,
            delete_rows,
            delete_columns,
            add_rows,
            add_column,
            set_typing,
            has_unsaved,
            drop_count,
            undo,
            quit
        ])
        .on_window_event(|window, event| {
            // Unsaved changes: the page asks first, and calls `quit` if the
            // user still wants to close.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<AppState>();
                if !state.quitting.load(Relaxed) && (state.typing.load(Relaxed) || state.any_dirty()) {
                    api.prevent_close();
                    let _ = window.emit("close-requested", ());
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|app, event| match event {
            tauri::RunEvent::Exit => {
                // Stopping a save takes a while. A file opened meanwhile gets
                // an app of its own instead of this one, which would lose it.
                tauri_plugin_single_instance::destroy(app);
                stop_saves(&app.state::<AppState>());
            }
            // macOS names the files in an event, not on the command line.
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Opened { urls } => {
                let files = urls.iter().filter_map(|u| u.to_file_path().ok());
                give_files(app, files.map(|p| p.to_string_lossy().into_owned()).collect());
            }
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_on_the_command_line_are_found_from_its_folder() {
        let cwd = std::env::temp_dir();
        let full = cwd.join("b c.csv").to_string_lossy().into_owned();
        let args = ["app", "a.csv", "--flag", "", &full].map(String::from);
        assert_eq!(named_files(args, &cwd), [cwd.join("a.csv").to_string_lossy().into_owned(), full]);
        assert!(named_files(["app".to_string()], &cwd).is_empty());
    }
}
