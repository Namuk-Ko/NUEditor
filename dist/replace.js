// "Replace" dialog: counts what would change, then changes it. Changed rows
// stay in the backend; the original file is untouched and saving writes a new
// one. Also undo and the question before unsaved changes are discarded. Uses
// state, invoke and helpers from main.js and save.js.

const replaceDialog = $("replace-dialog");
let rTarget = null;  // the tab the dialog was opened for
let rCounted = null; // { spec, view, header, info } once counted
let rBusy = false;
let undoing = null; // the tab whose document is being changed, one change at a time

const rNote = (text, isError = false) => {
  $("r-note").textContent = text;
  $("r-note").classList.toggle("error", isError);
};

async function openReplaceDialog() {
  if (!(await confirmCell())) return;
  if (replaceDialog.open || saveDialog.open || state.id === null || state.totalRows === 0) return;
  if (state.applying) { setMessage(tr("replaceWhileApplying"), true); return; }
  const t = (rTarget = state);
  // Starts from the search box, as replacing usually follows a search.
  if ($("search").value) $("r-find").value = $("search").value;
  $("r-case").checked = $("search-case").checked;
  $("r-regex").checked = $("search-regex").checked;
  // A column selected as a whole is the one meant.
  const sel = selection();
  const col = sel?.kind === "cols" && sel.cols.length === 1 ? String(sel.cols[0]) : $("r-col").value;
  const options = [new Option(tr("allColumns"), "")];
  for (let c = 0; c < t.widths.length; c++) options.push(new Option(columnLabel(c, t), String(c)));
  $("r-col").replaceChildren(...options);
  $("r-col").value = col;
  if ($("r-col").value !== col) $("r-col").value = "";
  $("r-pending").hidden = !isPending(t);
  $("r-view-row").hidden = t.view === null;
  $("r-view").checked = t.view !== null;
  if (t.view) $("r-view-count").textContent = rowsText(t.view.count);
  resetCount();
  replaceDialog.showModal();
  $("r-find").select();
}

function readSpec() {
  const col = $("r-col").value;
  return {
    find: $("r-find").value, with: $("r-with").value, regex: $("r-regex").checked,
    matchCase: $("r-case").checked, column: col === "" ? null : Number(col),
  };
}

// Any change to the fields makes the count obsolete.
function resetCount(note = "", isError = false) {
  rCounted = null;
  $("r-ok").textContent = tr("countChanges");
  rNote(note, isError);
}

function lockReplace(locked) {
  rBusy = locked;
  lockControls(replaceDialog, replaceDialog.querySelectorAll("select, input, #r-ok"), locked);
}

async function countChanges() {
  const t = rTarget;
  const spec = readSpec();
  const view = t.view !== null && $("r-view").checked;
  const header = t.headerOn;
  lockReplace(true);
  rNote(tr("counting", { pct: 0 }));
  const timer = setInterval(async () => {
    const p = await invoke("view_progress", { tab: t.id }).catch(() => null);
    if (rBusy && p && p.phase === "replace") {
      rNote(tr("counting", { pct: Math.floor((100 * p.done) / Math.max(1, p.total)) }));
    }
  }, 150);
  try {
    const info = await invoke("replace_preview", { tab: t.id, spec, view, header });
    describeCount(info);
    if (info.too_big || info.rows > 0) rCounted = { spec, view, header, info };
  } catch (e) {
    const cancelled = String(e) === "cancelled";
    resetCount(cancelled ? tr("replaceCancelled") : errorText(e), !cancelled);
  } finally {
    clearInterval(timer);
    lockReplace(false);
  }
}

function describeCount(info) {
  if (info.too_big) {
    rNote(tr("replaceTooBig"));
    $("r-ok").textContent = tr("replaceToFile");
    return;
  }
  const parts = [info.rows > 0 ? tr("replacePreview", { rows: rowsText(info.rows), hits: info.hits }) : tr("replaceNone")];
  if (info.unwritable > 0) parts.push(tr("replaceUnwritable", { n: info.unwritable }));
  if (info.long_rows > 0) parts.push(tr("replaceLong", { n: info.long_rows }));
  rNote(parts.join(". "));
  if (info.rows > 0) $("r-ok").textContent = tr("replaceN", { n: info.hits });
}

async function replaceCounted() {
  const t = rTarget;
  const { spec, view, header, info } = rCounted;
  const started = performance.now();
  const gen = t.gen;
  lockReplace(true);
  try {
    const r = await invoke("replace", { tab: t.id, spec, view, header });
    lockReplace(false);
    replaceDialog.close();
    if (gen !== t.gen) return; // reopened or closed meanwhile
    takeEdit(t, r);
    const secs = ((info.ms + performance.now() - started) / 1000).toFixed(2);
    afterEdit(t, tr("replaced", { rows: rowsText(info.rows), hits: info.hits, secs }), true);
  } catch (e) {
    lockReplace(false);
    resetCount(errorText(e), true);
  }
}

async function replaceOk() {
  if (rBusy) return;
  if (rCounted && rCounted.info.too_big) {
    const { spec, view } = rCounted;
    replaceDialog.close();
    openSaveDialog({ spec, view });
  } else if (rCounted) {
    await replaceCounted();
  } else {
    await countChanges();
  }
}

// The rows on screen and the selected one may have changed. With `keep` they
// are the same rows and columns, so they stay selected.
function afterEdit(t, message, keep = false) {
  const { selected, activeCol, selCol, ext } = t;
  resetCache(t);
  clearSelection(t);
  if (keep && t === state) {
    const last = dataRows() - 1;
    if (selected >= 0 && last >= 0) select(Math.min(selected, last), activeCol);
    t.selCol = selCol;
    if (ext && ext.d <= last && selected <= last) t.ext = ext;
    paintCell();
  }
  setMessage(message, false, t);
  renderTabs();
  if (t === state) { hideMenu(); paintButtons(); refreshColumnSelect(); render(); }
}

// Undoes the last change, or with `again` does the last one undone again.
async function undoReplace(again = false) {
  if (!(await confirmCell())) return;
  const t = state;
  if ((again ? t.edits.redo : t.edits.undo) === 0) { setMessage(tr(again ? "nothingToRedo" : "err.nothingToUndo")); return; }
  if (t.applying || (again ? redoNeedsColumn(t) : undoNeedsColumn(t))) return;
  await changeDocument(t, async (current) => {
    const r = await invoke("undo", { tab: t.id, again });
    if (!current()) return;
    const columns = r.shape !== "columns" ? 0 : again ? redoColumns(t, r) : undoColumns(t, r);
    takeEdit(t, r);
    // Applied after the change that is gone now, so other rows may belong in it.
    const outdated = t.view && t.edits.undo < t.view.undo;
    const row = r.row && rowNumber(r.row.id, t);
    if (r.row) {
      const text = row > 0 ? tr(again ? "redoneRow" : "undoneRow", { row }) : tr(again ? "redone" : "undone", { what: rowsText(1) });
      showRow(t, r.row, text);
      if (outdated) applyView("refresh", t.sort, t, text);
      else if (row > 0) await showChange(t, row, r.row.col);
      return;
    }
    const message = tr(again ? "redone" : "undone", { what: columns ? tr("columns", { n: columns }) : rowsText(r.rows) });
    afterEdit(t, message, r.shape === "");
    // The rows that came back have no place in the result shown.
    if (t.view && (r.shape === "rows" || outdated)) applyView("refresh", t.sort, t, message);
  });
}

// Shows where row `row` was changed, unless the filter leaves it out.
async function showChange(t, row, col) {
  const { cacheGen } = t;
  const d = t.view ? await invoke("locate", { tab: t.id, row: row - 1 + offset(t) }) : row - 1;
  if (t !== state || cacheGen !== t.cacheGen || d === null) return;
  // A hidden column, or a change past the part of a long cell that is compared.
  if (!t.lay.shown.includes(col)) { scrollToRow(d); return; }
  showCell(d, col);
  if (document.activeElement === viewport) focusGrid();
}

function closeReplaceDialog() {
  if (rBusy) invoke("cancel_view", { tab: rTarget.id }).catch(() => {});
  else replaceDialog.close();
}

$("btn-replace").addEventListener("click", openReplaceDialog);
for (const [id, again] of [["btn-undo", false], ["btn-redo", true]]) {
  $(id).addEventListener("mousedown", (e) => e.preventDefault()); // the grid keeps the keyboard
  $(id).addEventListener("click", () => undoReplace(again));
}
$("r-ok").addEventListener("click", replaceOk);
$("r-cancel").addEventListener("click", closeReplaceDialog);
onEnter("r-find", replaceOk);
onEnter("r-with", replaceOk);
// Escape while counting stops the count and keeps the dialog for the message.
replaceDialog.addEventListener("cancel", (e) => { e.preventDefault(); closeReplaceDialog(); });
for (const type of ["input", "change"]) {
  replaceDialog.addEventListener(type, () => { if (rCounted && !rBusy) resetCount(); });
}
// The changes a count keeps can take much memory; a closed dialog needs none.
replaceDialog.addEventListener("close", () => {
  if (rTarget && rTarget.id !== null) invoke("drop_count", { tab: rTarget.id }).catch(() => {});
});

// ---------- unsaved changes ----------

// Asks before changes that no saved file has are thrown away, or before
// something else that the button `ok` names.
function confirmDiscard(text, ok = "discard") {
  const d = $("discard-dialog");
  if (d.open) return Promise.resolve(false);
  $("discard-text").textContent = text;
  $("discard-ok").textContent = tr(ok);
  d.returnValue = "";
  d.showModal();
  $("discard-cancel").focus();
  return new Promise((resolve) => {
    d.addEventListener("close", () => resolve(d.returnValue === "ok"), { once: true });
  });
}

// A held Enter counts, but does not go on to replace what nobody has read yet.
replaceDialog.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && e.repeat) { e.preventDefault(); e.stopPropagation(); }
}, true);

$("discard-ok").addEventListener("click", () => $("discard-dialog").close("ok"));
$("discard-cancel").addEventListener("click", () => $("discard-dialog").close(""));

// True if tab `t` may lose its changes, asking first if it has any.
async function mayDiscard(t, key, params = {}) {
  if (!(await confirmCell())) return false;
  return !t.edits.dirty || confirmDiscard(tr(key, params));
}

// Closing the window with unsaved changes, or while typing into a cell, comes
// here instead.
listen("close-requested", async () => {
  if (!(await confirmCell())) return;
  if (!(await invoke("has_unsaved")) || await confirmDiscard(tr("discardQuit"))) invoke("quit");
});
