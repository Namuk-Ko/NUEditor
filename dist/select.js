"use strict";
// What is selected in the grid: a cell, a block of cells, rows or columns, and
// the mouse and keys that change it. The selection starts at `selected` and
// `activeCol` (or `selCol`) and reaches to `ext`, if that is set.

// { from, to, cols } of the selection as display rows and columns in display
// order, with `kind` "cells", "rows" or "cols". Null if nothing is selected.
function selection() {
  const { shown } = state.lay;
  const { ext, selected, activeCol, selCol } = state;
  const kind = selCol >= 0 ? "cols" : selected < 0 ? null : activeCol >= 0 ? "cells" : "rows";
  if (!kind) return null;
  const span = (a, b) => [Math.min(a, b), Math.max(a, b)];
  const [from, to] = kind === "cols" ? [0, dataRows() - 1] : span(selected, ext ? ext.d : selected);
  if (kind === "rows") return { kind, from, to, cols: shown };
  const first = shown.indexOf(kind === "cols" ? selCol : activeCol);
  const [a, b] = span(first, ext ? shown.indexOf(ext.c) : first);
  return { kind, from, to, cols: shown.slice(a, b + 1) };
}

// Whether the selection is whole rows, whatever columns they have.
const isWholeRows = (sel) => sel.kind !== "cells" && sel.cols.length === state.lay.shown.length;

// `row` can be passed when the caller has it and the cache may not.
function select(d, col, row = d >= 0 ? getRow(source(d)) : null) {
  Object.assign(state, { selected: d, selRow: row, activeCol: col, selCol: -1, ext: null, tabFrom: -1 });
  paintCell();
  scheduleRender();
}

// Header click: selects the whole column, and makes it the filter target while
// the condition is still empty.
function selectColumn(c) {
  clearSelection(state);
  state.selCol = c;
  paintCell();
  if (takesColumn()) setFilterColumn(c);
  scheduleRender();
}

// Widens the selection to its columns or rows as a whole.
function selectWhole(kind) {
  const sel = selection();
  if (!sel || sel.kind === kind || sel.to < sel.from) return;
  if (kind === "cols") {
    selectColumn(sel.cols[0]);
    if (sel.cols.length > 1) extend(-1, sel.cols.at(-1));
  } else {
    select(sel.from, -1);
    if (sel.to > sel.from) extend(sel.to, -1);
  }
}

function selectAll() {
  const { shown } = state.lay;
  if (shown.length === 0) return;
  clearSelection(state);
  state.selCol = shown[0];
  extend(-1, shown.at(-1));
}

// Moves the end of the selection to display row `d` and column `c`; whichever
// the kind of selection does not use is ignored.
function extend(d, c) {
  const { ext } = state;
  if (ext && ext.d === d && ext.c === c) return;
  state.ext = { d, c };
  paintCell();
  scheduleRender();
}

// Arrow keys, PageUp/PageDown, Home/End (columns), Ctrl+Home/End (rows). With
// Shift they move the end of the selection.
function navigate(e) {
  const n = dataRows();
  if (n === 0) return false;
  const shown = state.lay.shown;
  const g = geometry();
  const page = Math.max(1, Math.floor(g.viewH / ROW_H) - 1);
  const sel = e.shiftKey ? selection() : null;
  const from = (sel && state.ext) || { d: state.selected, c: state.selCol >= 0 ? state.selCol : state.activeCol };
  let d = from.d >= 0 ? from.d : g.frozenRows + g.first;
  let pos = shown.indexOf(from.c);
  const mod = e.ctrlKey || e.metaKey;
  if (from.d < 0 && !sel && !mod && e.key.startsWith("Arrow")) {
    // Nothing is selected yet, or a column: starts at the top.
    select(d, pos >= 0 ? from.c : shown[0] ?? -1);
    scrollToRow(d);
    return true;
  }
  switch (e.key) {
    case "ArrowDown": d += mod ? n : 1; break;
    case "ArrowUp": d -= mod ? n : 1; break;
    case "PageDown": d += page; break;
    case "PageUp": d -= page; break;
    case "ArrowRight": pos = mod ? shown.length - 1 : pos + 1; break;
    case "ArrowLeft": pos = mod ? 0 : Math.max(0, pos - 1); break;
    case "Home": if (mod) { d = 0; viewport.scrollTop = 0; } else pos = 0; break;
    case "End": if (mod) d = n - 1; else pos = shown.length - 1; break;
    default: return false;
  }
  d = Math.max(0, Math.min(n - 1, d));
  pos = Math.max(-1, Math.min(shown.length - 1, pos));
  const col = pos >= 0 ? shown[pos] : -1;
  if (sel) {
    extend(sel.kind === "cols" ? -1 : d, sel.kind === "rows" ? -1 : col);
    if (sel.kind !== "cols") scrollToRow(d);
    if (sel.kind !== "rows") scrollToColumn(col);
    return true;
  }
  select(d, col);
  scrollToRow(d);
  scrollToColumn(col);
  return true;
}

// ---------- mouse ----------

// Rows live both in the scrolling layer and (frozen) in the header.
function rowTarget(e) {
  const rowEl = e.target.closest(".row");
  if (!rowEl) return null;
  const cellEl = e.target.closest(".cell");
  const col = cellEl && cellEl.dataset.col !== undefined ? Number(cellEl.dataset.col) : -1;
  return { d: Number(rowEl.dataset.row), col };
}

// On a Mac, Ctrl+click opens the menu.
const isPress = (e) => e.button === 0 && !(e.ctrlKey && navigator.platform.startsWith("Mac"));

viewport.addEventListener("mousedown", (e) => {
  const hit = isPress(e) && rowTarget(e);
  if (!hit) return;
  // Text marked elsewhere would be copied instead of the cells.
  window.getSelection().removeAllRanges();
  const again = hit.d === state.selected && hit.col === state.activeCol && !state.ext;
  if (e.detail === 2 && again && hit.col >= 0 && !e.shiftKey) {
    e.preventDefault(); // or the grid would take the focus back
    startCell();
    return;
  }
  if (e.shiftKey && state.selected >= 0) {
    // From a cell to a row number: whole rows from there.
    if (hit.col < 0) state.activeCol = -1;
    extend(hit.d, state.activeCol < 0 ? -1 : hit.col);
  } else {
    select(hit.d, hit.col);
  }
  dragSelection(e);
});

// Called for a press on a column name.
function pressColumn(e, c) {
  if (e.shiftKey && state.selCol >= 0) extend(-1, c);
  else selectColumn(c);
  dragSelection(e);
}

// Follows the mouse until the button is up. Past an edge of the grid the rows
// and columns scroll, faster further out.
function dragSelection(e) {
  const t = state;
  let at = null; // null until the mouse moves, so a click stays a click
  const step = () => {
    if (!at) return;
    if (t !== state || editing || !selection()) { stop(); return; }
    const { kind } = selection();
    const d = kind === "cols" ? -1 : rowAt(at.y);
    const c = kind === "rows" ? -1 : columnAt(at.x);
    if (!t.ext && d === (kind === "cols" ? -1 : t.selected) && c === (kind === "cols" ? t.selCol : t.activeCol)) return;
    extend(d, c);
    if (d >= 0) keepRowInView(d);
    scrollToColumn(c);
  };
  const move = (ev) => {
    if (ev.buttons === 0) { stop(); return; } // released where the page cannot see it
    if (at || Math.abs(ev.clientX - e.clientX) + Math.abs(ev.clientY - e.clientY) > 3) at = { x: ev.clientX, y: ev.clientY };
  };
  const timer = setInterval(step, 40);
  const stop = () => {
    clearInterval(timer);
    window.removeEventListener("mousemove", move);
    window.removeEventListener("mouseup", up);
  };
  const up = () => { step(); stop(); };
  window.addEventListener("mousemove", move);
  window.addEventListener("mouseup", up);
}

// Display row under the mouse, or one further on if it is past an edge.
function rowAt(y) {
  const g = geometry();
  const box = viewport.getBoundingClientRect();
  const top = box.top + g.topH;
  const bottom = box.top + viewport.clientHeight;
  const full = Math.max(1, Math.floor(g.viewH / ROW_H));
  const speed = (px) => 1 + Math.floor(px / 15);
  let d;
  if (y >= bottom) d = g.frozenRows + g.first + full - 1 + speed(y - bottom);
  else if (y >= top) {
    const i = Math.floor((y - top + (g.scaled ? 0 : viewport.scrollTop % ROW_H)) / ROW_H);
    // Scaled scrolling moves by whole rows, so the cut one at the bottom would
    // scroll on and on.
    d = g.frozenRows + g.first + (g.scaled ? Math.min(i, full - 1) : i);
  }
  // Over the frozen rows: they are meant once nothing is left to scroll.
  else if (g.first > 0 && state.selected >= g.frozenRows) d = g.frozenRows + g.first - speed(top - y);
  else d = Math.floor((y - box.top - HEAD_H) / ROW_H);
  return Math.max(0, Math.min(g.n - 1, d));
}

// Column under the mouse, or the next one if it is past an edge.
function columnAt(x) {
  const { shown, left, frozen, frozenW } = state.lay;
  const from = viewport.getBoundingClientRect().left + state.gutterW;
  const scrolled = x - from + viewport.scrollLeft;
  const start = state.selCol >= 0 ? state.selCol : state.activeCol;
  const under = (px) => shown.findLast((c) => left.get(c) <= px) ?? shown[0];
  if (x < from + frozenW) {
    if (viewport.scrollLeft === 0 || frozen.includes(start)) return under(x - from);
    // The last column that is still partly hidden on the left.
    return shown.findLast((c) => left.get(c) < viewport.scrollLeft + frozenW) ?? shown[0];
  }
  const right = from - state.gutterW + viewport.clientWidth;
  if (x < right) return under(scrolled);
  const edge = viewport.scrollLeft + right - from;
  return shown.find((c) => left.get(c) + state.widths[c] > edge) ?? shown.at(-1);
}
