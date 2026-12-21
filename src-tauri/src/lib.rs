mod delimiter;
pub mod doc;
mod index;
pub mod matcher;
mod parse;
pub mod save;
mod text;
pub mod view;

use doc::Document;
use matcher::Matcher;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use tauri::{Manager, State};
use tauri_plugin_dialog::DialogExt;

const MAX_CELL_CHARS: usize = 2000;
const MAX_ROWS_PER_CALL: usize = 2000;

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

/// The current filter/sort result of a tab, as file rows.
#[derive(Default)]
struct ViewState {
    rows: Option<Arc<Vec<u32>>>,
    /// Last filter and its rows, so changing only the sort skips the scan.
    filtered: Option<(view::Filter, bool, Arc<Vec<u32>>)>,
}

/// One open file. Reopening a tab replaces the whole `Tab`, so work still
/// running for the old file can never publish into the new one.
struct Tab {
    path: PathBuf,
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
}

const PHASE_FILTER: u8 = 1;
const PHASE_SORT: u8 = 2;

impl Tab {
    fn doc(&self) -> Result<Arc<Document>, String> {
        match lock(&self.job.result).as_ref() {
            Some(Ok(doc)) => Ok(doc.clone()),
            Some(Err(e)) => Err(e.clone()),
            None => Err("file is still loading".into()),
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
    /// Saves under way; closing the app waits for them to clean up.
    saving: Arc<AtomicU32>,
}

impl AppState {
    fn tab(&self, id: u32) -> Result<Arc<Tab>, String> {
        lock(&self.tabs).get(&id).cloned().ok_or_else(|| "tab is closed".into())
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
/// Without `delimiter` the delimiter is detected.
#[tauri::command]
fn open_file(
    path: String,
    quote_aware: bool,
    delimiter: Option<String>,
    tab: Option<u32>,
    state: State<'_, AppState>,
) -> Result<u32, String> {
    let total = std::fs::metadata(&path).map_err(|e| format!("cannot open file: {e}"))?.len();
    let new = Arc::new(Tab {
        path: PathBuf::from(&path),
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
    });
    let id = tab.unwrap_or_else(|| state.next_id.fetch_add(1, Relaxed) + 1);
    if let Some(old) = lock(&state.tabs).insert(id, new.clone()) {
        old.retire();
    }
    std::thread::spawn(move || {
        let job = &new.job;
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let mut doc = Document::open(&path, quote_aware, &job.progress, &job.cancel)?;
            if let Some(d) = &delimiter {
                doc.set_delimiter(d)?;
            }
            Ok(doc)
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

/// Rows `[start, start + count)` of the file, or of the tab's filter/sort
/// result when `view` is true.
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
                ids: slice.iter().map(|&i| u64::from(i)).collect(),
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
/// before it), wrapping: a file row, or a view position when `view` is true.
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

/// Full text of one file row, for copying (display rows are cut).
#[tauri::command]
async fn get_row_text(tab: u32, row: usize, state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let doc = state.tab(tab)?.doc()?;
    if row >= doc.row_count() {
        return Err("row out of range".into());
    }
    if !doc.can_copy(row) {
        return Err("the row is too long to copy".into());
    }
    tauri::async_runtime::spawn_blocking(move || doc.full_cells(row)).await.map_err(|e| e.to_string())
}

/// Filters and/or sorts the tab's file. The last filter result is kept, so a
/// new sort on the same filter skips the scan.
#[tauri::command]
async fn apply_view(
    tab: u32,
    filter: Option<view::Filter>,
    sort: Option<SortSpec>,
    header: bool,
    state: State<'_, AppState>,
) -> Result<ViewInfo, String> {
    let t = state.tab(tab)?;
    let doc = t.doc()?;
    tauri::async_runtime::spawn_blocking(move || {
        let my = t.epoch.fetch_add(1, Relaxed) + 1;
        let cancelled = || t.epoch.load(Relaxed) != my;
        // Clears the progress phase however this returns.
        struct PhaseReset<'a>(&'a AtomicU8);
        impl Drop for PhaseReset<'_> {
            fn drop(&mut self) {
                self.0.store(0, Relaxed);
            }
        }
        let _reset = PhaseReset(&t.phase);
        let started = Instant::now();
        let n = doc.row_count();
        if n > u32::MAX as usize {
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
            None => Arc::new((first..n).map(|r| r as u32).collect()),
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

/// Position of file row `row` in the filter/sort result, if it is there.
#[tauri::command]
async fn locate(tab: u32, row: u32, state: State<'_, AppState>) -> Result<Option<usize>, String> {
    let rows = lock(&state.tab(tab)?.view).rows.clone().ok_or("no filter is active")?;
    tauri::async_runtime::spawn_blocking(move || rows.par_iter().position_any(|&r| r == row))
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
            _ => "",
        },
        done: t.done.load(Relaxed),
        total: t.total.load(Relaxed),
    })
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
}

#[derive(Serialize)]
struct SaveInfo {
    saved: bool,
    rows: u64,
    lossy_rows: u64,
    first_lossy: Option<u64>,
    ms: u128,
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
    // Open files are mapped; replacing one would pull it from under its tab.
    let open: Vec<PathBuf> = lock(&state.tabs).values().map(|t| t.path.clone()).collect();
    // By file identity, as one file can be reached through several paths.
    if open.iter().any(|p| same_file::is_same_file(p, &request.path).unwrap_or(false)) {
        return Err("the file is open".into());
    }
    let rows = if request.view {
        Some(lock(&t.view).rows.clone().ok_or("no filter is active")?)
    } else {
        None
    };
    t.save_done.store(0, Relaxed);
    t.save_cancel.store(false, Relaxed);
    let saving = Saving::start(&state.saving);
    tauri::async_runtime::spawn_blocking(move || {
        let _saving = saving;
        let started = Instant::now();
        let options = save::Options {
            delimiter: &request.delimiter,
            target: request.encoding,
            allow_lossy: request.allow_lossy,
        };
        let head = usize::from(request.header && doc.row_count() > 0);
        let o = std::panic::catch_unwind(AssertUnwindSafe(|| match &rows {
            None => save::save(&doc, &request.path, doc.row_count(), |i| i, &options, &t.save_done, &t.save_cancel),
            Some(v) => {
                let row_at = |i: usize| if i < head { 0 } else { v[i - head] as usize };
                save::save(&doc, &request.path, v.len() + head, row_at, &options, &t.save_done, &t.save_cancel)
            }
        }))
        .unwrap_or_else(|_| Err("internal error while saving".into()))?;
        Ok(SaveInfo {
            saved: o.saved,
            rows: o.rows,
            lossy_rows: o.lossy_rows,
            first_lossy: o.first_lossy,
            ms: started.elapsed().as_millis(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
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
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            pick_file,
            open_file,
            close_tab,
            status,
            get_rows,
            find,
            get_row_text,
            apply_view,
            clear_view,
            cancel_view,
            locate,
            view_progress,
            pick_save_path,
            save_as,
            save_progress,
            cancel_save
        ])
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                stop_saves(&app.state::<AppState>());
            }
        });
}
