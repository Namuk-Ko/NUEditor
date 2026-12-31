"use strict";
// Context menus for header and cells, and the actions they run: sort, freeze
// panes, hide and move columns, copy. Column changes are display-only.

const menu = $("menu");

// items: { label, action, disabled?, hint? } or "-" for a separator. The menu
// takes the keyboard; opened with it, the first item is chosen already.
function showMenu(x, y, items, keyboard = false) {
  const frag = document.createDocumentFragment();
  for (const item of items) {
    if (item === "-") {
      const sep = document.createElement("div");
      sep.className = "sep";
      frag.append(sep);
      continue;
    }
    const el = document.createElement("button");
    el.className = "item";
    el.setAttribute("role", "menuitem");
    el.tabIndex = -1;
    el.disabled = !!item.disabled;
    const label = document.createElement("span");
    label.textContent = item.label;
    el.append(label);
    if (item.hint) {
      const hint = document.createElement("span");
      hint.className = "hint";
      hint.textContent = item.hint;
      el.append(hint);
    }
    el.addEventListener("click", () => { hideMenu(); item.action(); });
    frag.append(el);
  }
  menu.replaceChildren(frag);
  menu.hidden = false;
  // Keep the menu inside the window.
  const r = menu.getBoundingClientRect();
  menu.style.left = `${Math.min(x, window.innerWidth - r.width - 4)}px`;
  menu.style.top = `${Math.min(y, window.innerHeight - r.height - 4)}px`;
  (keyboard ? menuItems()[0] : menu).focus({ preventScroll: true });
}

function hideMenu() {
  if (menu.contains(document.activeElement)) focusGrid();
  menu.hidden = true;
}

const menuItems = () => [...menu.querySelectorAll(".item:not(:disabled)")];

menu.addEventListener("keydown", (e) => {
  if (e.key === "Control" || e.key === "Meta" || e.key === "Escape") return; // the window handles these
  if (e.ctrlKey || e.metaKey) { hideMenu(); return; } // a shortcut is for the grid
  e.stopPropagation();
  const items = menuItems();
  const at = items.indexOf(document.activeElement);
  const to = { ArrowDown: at + 1, ArrowUp: at < 0 ? -1 : at - 1, Home: 0, End: -1 }[e.key];
  if (to !== undefined) items.at(to % items.length).focus();
  else if (e.key === "Tab") hideMenu();
  else return;
  e.preventDefault();
});
menu.addEventListener("contextmenu", (e) => e.preventDefault());

// Opens the menu of what is selected, where that is.
function openMenu() {
  const sel = selection();
  if (!sel || state.id === null) return;
  const c = sel.kind === "cols" ? state.selCol : state.activeCol;
  if (sel.kind !== "cols") keepRowInView(state.selected);
  scrollToColumn(c);
  // Scrolling closes a menu, so it opens once that is over.
  requestAnimationFrame(() => requestAnimationFrame(() => {
    if (!onGrid() || !selection()) return;
    const row = sel.kind === "cols" ? "#head > .hcell" : `.row[data-row="${state.selected}"] .cell`;
    // A row that is still loading has only its number.
    const el = (c >= 0 && viewport.querySelector(`${row}[data-col="${c}"]`)) || viewport.querySelector(`${row}.gutter`);
    if (!el) return;
    const { left, bottom } = el.getBoundingClientRect();
    if (sel.kind === "cols") headerMenu(c, left + 8, bottom, true);
    else cellMenu(state.selected, c, left + 8, bottom, true);
  }));
}

window.addEventListener("mousedown", (e) => { if (!menu.hidden && !menu.contains(e.target)) hideMenu(); });
menu.addEventListener("mousedown", (e) => e.preventDefault()); // the grid keeps the keyboard
window.addEventListener("blur", hideMenu);
viewport.addEventListener("scroll", hideMenu, { passive: true });

// ---------- actions ----------

function setSort(c, desc) {
  if (state.totalRows === 0 || state.applying || undoing === state) return;
  const prev = state.sort;
  state.sort = c === null ? null : { col: c, desc };
  applyView("sort", prev);
}

// Freezing leaves no message, so that of an earlier failure goes.
let freezeError = null;
function freezeFailed(text) {
  freezeError = text;
  setMessage(text, true);
}
function clearFreezeError() {
  if (freezeError !== null && state.msg === freezeError) setMessage("");
}

// Frozen columns must leave room to scroll the rest.
function setFrozenThrough(c) {
  const prev = state.frozenThrough;
  state.frozenThrough = c;
  layout();
  if (state.lay.frozenW > (viewport.clientWidth - state.gutterW) * 0.7) {
    state.frozenThrough = prev;
    layout();
    freezeFailed(tr("freezeTooWide"));
    return false;
  }
  clearFreezeError();
  render();
  return true;
}

function freezeColumnsThrough(c) {
  setFrozenThrough(c === null ? -1 : c);
}

// Pinned rows share the viewport with scrolling ones, so keep at most half
// of it pinned.
function maxFrozenRows() {
  return Math.max(1, Math.floor((viewport.clientHeight - HEAD_H) / ROW_H / 2));
}

function freezeRows(count) {
  if (count > maxFrozenRows()) {
    freezeFailed(tr("freezeRowsMax", { n: maxFrozenRows() }));
    return false;
  }
  state.frozenRows = count;
  viewport.scrollTop = 0;
  clearFreezeError();
  render();
  return true;
}

// Excel-style freeze panes: rows above and columns left of the cell.
function freezePanes(d, c) {
  const shown = state.lay.shown;
  const pos = shown.indexOf(c);
  const prevRows = state.frozenRows;
  if (!freezeRows(d)) return;
  if (!setFrozenThrough(pos > 0 ? shown[pos - 1] : -1)) {
    state.frozenRows = prevRows;
    render();
  }
}

function unfreezeAll() {
  state.frozenRows = 0;
  state.frozenThrough = -1;
  layout();
  clearFreezeError();
  render();
}

// The selected columns if `c` is one of them, else just `c`.
function columnsWith(c) {
  const sel = selection();
  return sel?.kind === "cols" && sel.cols.includes(c) ? sel.cols : [c];
}

function hideColumns(cols) {
  if (cols.length >= state.lay.shown.length) return;
  cols.forEach((c) => state.hidden.add(c));
  paintStatus();
  if (cols.includes(state.selCol)) state.selCol = -1;
  if (cols.includes(state.activeCol)) state.activeCol = -1;
  state.ext = null;
  layout();
  paintCell();
  render();
}

function showAllColumns() {
  state.hidden.clear();
  paintStatus();
  state.ext = null;
  layout();
  paintCell();
  render();
}

// Moves `c` one place left or right among the shown columns.
function moveColumn(c, dir) {
  const shown = state.lay.shown;
  const i = shown.indexOf(c);
  const other = shown[i + dir];
  if (other === undefined) return;
  const order = state.order;
  const a = order.indexOf(c);
  const b = order.indexOf(other);
  [order[a], order[b]] = [order[b], order[a]];
  state.ext = null; // what lies between its ends is not the same any more
  layout();
  paintCell();
  scrollToColumn(c);
  render();
}

function filterByColumn(c) {
  setFilterColumn(c);
  filterInput().focus();
}

// ---------- menus ----------

function headerMenu(c, x, y, keyboard) {
  const shown = state.lay.shown;
  const pos = shown.indexOf(c);
  const sorted = state.sort && state.sort.col === c;
  const busy = state.applying;
  const hiddenCount = state.hidden.size;
  const cols = columnsWith(c);
  showMenu(x, y, [
    { label: tr("sortAsc"), action: () => setSort(c, false), disabled: busy },
    { label: tr("sortDesc"), action: () => setSort(c, true), disabled: busy },
    { label: tr("sortClear"), action: () => setSort(null), disabled: busy || !sorted },
    "-",
    { label: tr("filterByColumn"), action: () => filterByColumn(c) },
    "-",
    { label: tr("copyColumn"), hint: "Ctrl+C", action: () => copySelection() },
    { label: tr("copyWithNames"), action: () => copySelection({ names: true }) },
    { label: tr("copyColumnName"), action: () => copyColumnName(c) },
    "-",
    { label: tr("freezeColumnsHere"), action: () => freezeColumnsThrough(c) },
    { label: tr("unfreezeColumns"), action: () => freezeColumnsThrough(null), disabled: state.lay.frozen.length === 0 },
    "-",
    { label: tr("moveLeft"), action: () => moveColumn(c, -1), disabled: pos <= 0 },
    { label: tr("moveRight"), action: () => moveColumn(c, 1), disabled: pos >= shown.length - 1 },
    { label: tr("hideColumn"), action: () => hideColumns(cols), disabled: cols.length >= shown.length },
    { label: tr("showHidden", { n: hiddenCount }), action: showAllColumns, disabled: hiddenCount === 0 },
    "-",
    { label: tr("addColumnLeft"), hint: "Ctrl+Shift+=", action: () => addColumn(c, false), disabled: busy },
    { label: tr("addColumnRight"), action: () => addColumn(c, true), disabled: busy },
    { label: tr("deleteColumns", { columns: tr("columns", { n: cols.length }) }), hint: "Ctrl+-", action: () => deleteColumns(cols), disabled: busy || cols.length >= shown.length },
  ], keyboard);
}

function cellMenu(d, c, x, y, keyboard) {
  const frozen = state.frozenRows > 0 || state.lay.frozen.length > 0;
  const sel = selection();
  const { kind } = sel;
  const rows = rowsText(sel.to - sel.from + 1);
  const columns = tr("columns", { n: sel.cols.length });
  const all = sel.cols.length >= state.lay.shown.length;
  showMenu(x, y, [
    { label: tr("copyCell"), hint: "Ctrl+C", action: () => copySelection(), disabled: kind === "rows" },
    { label: tr("copyRow"), hint: "Ctrl+Shift+C", action: () => copySelection({ wholeRows: true }), disabled: kind === "cols" },
    { label: tr("copyWithNames"), action: () => copySelection({ names: true }) },
    "-",
    { label: tr("addRowsAbove", { rows }), hint: kind === "rows" ? "Ctrl+Shift+=" : "", action: () => addRows(false), disabled: state.applying || kind === "cols" },
    { label: tr("addRowsBelow", { rows }), action: () => addRows(true), disabled: state.applying || kind === "cols" },
    { label: tr("deleteRows", { rows }), hint: kind === "rows" ? "Ctrl+-" : "", action: deleteRows, disabled: state.applying || (kind === "cols" && !all) },
    { label: tr("deleteColumns", { columns }), hint: kind === "cols" ? "Ctrl+-" : "", action: () => deleteColumns(), disabled: state.applying || all },
    "-",
    { label: tr("freezeRowsHere"), action: () => freezeRows(d + 1) },
    { label: tr("freezePanes"), action: () => freezePanes(d, c), disabled: c < 0 },
    { label: tr("unfreezeAll"), action: unfreezeAll, disabled: !frozen },
  ], keyboard);
}

viewport.addEventListener("contextmenu", (e) => {
  e.preventDefault();
  if (!state.path) return;
  const hcell = e.target.closest(".hcell");
  if (hcell && hcell.dataset.col !== undefined && !e.target.closest(".row")) {
    const c = Number(hcell.dataset.col);
    if (columnsWith(c).length === 1) selectColumn(c);
    headerMenu(c, e.clientX, e.clientY);
    return;
  }
  const hit = rowTarget(e);
  if (!hit) {
    if (isBare()) showMenu(e.clientX, e.clientY, [{ label: tr("addRow"), hint: "Ctrl+Shift+=", action: () => addRows(true) }]);
    return;
  }
  // A click on the selection is about all of it.
  const sel = selection();
  const inside = sel && hit.d >= sel.from && hit.d <= sel.to
    && (sel.kind === "rows" || sel.cols.includes(hit.col));
  if (!inside) select(hit.d, hit.col);
  cellMenu(hit.d, hit.col, e.clientX, e.clientY);
});

// ---------- copy ----------

async function copyText(text) {
  if (text.includes("\0")) throw "the clipboard cannot hold"; // it would end there
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // Fallback for webviews that refuse the async clipboard API.
    const ta = document.createElement("textarea");
    ta.value = text;
    document.body.append(ta);
    ta.select();
    const done = document.execCommand("copy");
    ta.remove();
    focusGrid();
    if (!done) throw "copy failed";
  }
}

// Display cells are cut for speed, so copies fetch the full row. The row id
// is looked up directly, as its block may not be cached.
async function fullRow(d) {
  const t = state;
  const { ids } = await invoke("get_rows", { tab: t.id, start: source(d), count: 1, view: t.view !== null });
  if (ids.length === 0) throw "row out of range";
  return invoke("get_row_text", { tab: t.id, row: ids[0] });
}

// Copies what `make` returns and says `done`. A later copy, or other rows in
// the grid, make it out of date.
let copyGen = 0;
let copied = null; // what was copied last: { text, one }, `one` for a cell alone
async function copyFrom(t, make, done, one = true) {
  const gen = (copyGen = next());
  const { cacheGen } = t;
  setMessage(tr("copying"), false, t);
  try {
    const text = await make();
    if (gen !== copyGen) return;
    if (cacheGen !== t.cacheGen) {
      if (t.msg === tr("copying")) setMessage("", false, t);
      return;
    }
    copied = { text, one };
    await copyText(text);
    setMessage(done, false, t);
  } catch (e) {
    if (gen === copyGen) setMessage(tr("copyError", { error: errorText(e) }), true, t);
  }
}

const copyColumnName = (c) => copyFrom(state, () => columnLabel(c), tr("columnNameCopied"));

// Copies the selection as tab-separated text, which spreadsheets split into
// cells again. `wholeRows` takes every shown column of the selected rows,
// `names` puts the column names on top. One cell alone is copied as it is.
async function copySelection({ wholeRows = false, names = false } = {}) {
  const t = state;
  // What was just typed counts, unless it was refused.
  if (!(await cellSaved) || t !== state) return;
  const sel = selection();
  if (!sel || t.id === null) return;
  const cols = wholeRows ? t.lay.shown : sel.cols;
  const count = sel.to - sel.from + 1;
  if (count === 0 && !names) return;
  if (sel.kind === "cells" && count === 1 && cols.length === 1 && !names) {
    copyFrom(t, async () => (await fullRow(sel.from))[cols[0]] ?? "", tr("cellCopied"));
    return;
  }
  const quote = (s) => (/[\t\n\r"]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s);
  const head = names ? `${cols.map((c) => quote(columnLabel(c, t))).join("\t")}\n` : "";
  const request = {
    tab: t.id, start: sel.from + (t.view ? 0 : offset(t)), count, cols, view: t.view !== null,
    rest: wholeRows || isWholeRows(sel) ? t.widths.length : null,
  };
  const size = { rows: rowsText(count), columns: tr("columns", { n: cols.length }) };
  copyFrom(t, async () => {
    const text = head + (await invoke("copy_cells", request));
    // A line break at the end stands for no row, so an empty last one needs two.
    return text.endsWith("\n") ? `${text}\n` : text;
  }, tr("rangeCopied", size), false);
}
