"use strict";
// Context menus for header and cells, and the actions they run: sort, freeze
// panes, hide and move columns, copy. Column changes are display-only.

const menu = $("menu");

// items: { label, action, disabled?, hint? } or "-" for a separator.
function showMenu(x, y, items) {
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
}

function hideMenu() {
  menu.hidden = true;
}

window.addEventListener("mousedown", (e) => { if (!menu.hidden && !menu.contains(e.target)) hideMenu(); });
window.addEventListener("blur", hideMenu);
viewport.addEventListener("scroll", hideMenu, { passive: true });

// ---------- actions ----------

function setSort(c, desc) {
  if (state.totalRows === 0 || state.applying) return;
  const prev = state.sort;
  state.sort = c === null ? null : { col: c, desc };
  applyView("sort", prev);
}

// Frozen columns must leave room to scroll the rest.
function setFrozenThrough(c) {
  const prev = state.frozenThrough;
  state.frozenThrough = c;
  layout();
  if (state.lay.frozenW > (viewport.clientWidth - state.gutterW) * 0.7) {
    state.frozenThrough = prev;
    layout();
    setMessage("고정할 열이 너무 넓습니다 (화면 폭의 70%까지)", true);
    return false;
  }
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
    setMessage(`행은 최대 ${maxFrozenRows()}개까지 고정할 수 있습니다 (화면 높이의 절반)`, true);
    return false;
  }
  state.frozenRows = count;
  viewport.scrollTop = 0;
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
  render();
}

function hideColumn(c) {
  if (state.lay.shown.length <= 1) return;
  state.hidden.add(c);
  if (state.selCol === c) state.selCol = -1;
  if (state.activeCol === c) state.activeCol = -1;
  paintInspector();
  layout();
  render();
}

function showAllColumns() {
  state.hidden.clear();
  layout();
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
  layout();
  scrollToColumn(c);
  render();
}

function filterByColumn(c) {
  state.filter.col = String(c);
  refreshColumnSelect();
  $("filter").focus();
}

// ---------- menus ----------

function headerMenu(c, x, y) {
  const shown = state.lay.shown;
  const pos = shown.indexOf(c);
  const sorted = state.sort && state.sort.col === c;
  const busy = state.applying;
  const hiddenCount = state.hidden.size;
  showMenu(x, y, [
    { label: "오름차순 정렬", action: () => setSort(c, false), disabled: busy },
    { label: "내림차순 정렬", action: () => setSort(c, true), disabled: busy },
    { label: "정렬 해제", action: () => setSort(null), disabled: busy || !sorted },
    "-",
    { label: "이 열로 필터", action: () => filterByColumn(c) },
    { label: "열 이름 복사", action: () => copyColumnName(c) },
    "-",
    { label: "여기까지 열 고정", action: () => freezeColumnsThrough(c) },
    { label: "열 고정 해제", action: () => freezeColumnsThrough(null), disabled: state.lay.frozen.length === 0 },
    "-",
    { label: "왼쪽으로 이동", action: () => moveColumn(c, -1), disabled: pos <= 0 },
    { label: "오른쪽으로 이동", action: () => moveColumn(c, 1), disabled: pos >= shown.length - 1 },
    { label: "열 숨기기", action: () => hideColumn(c), disabled: shown.length <= 1 },
    { label: `숨긴 열 모두 표시 (${hiddenCount})`, action: showAllColumns, disabled: hiddenCount === 0 },
  ]);
}

function cellMenu(d, c, x, y) {
  const frozen = state.frozenRows > 0 || state.lay.frozen.length > 0;
  showMenu(x, y, [
    { label: "셀 복사", hint: "Ctrl+C", action: () => copyCell(d, c), disabled: c < 0 },
    { label: "행 복사", hint: "Ctrl+Shift+C", action: () => copyRow(d) },
    "-",
    { label: "여기까지 행 고정", action: () => freezeRows(d + 1) },
    { label: "틀 고정 (위쪽 행, 왼쪽 열)", action: () => freezePanes(d, c), disabled: c < 0 },
    { label: "고정 모두 해제", action: unfreezeAll, disabled: !frozen },
  ]);
}

viewport.addEventListener("contextmenu", (e) => {
  e.preventDefault();
  if (!state.path) return;
  const hcell = e.target.closest(".hcell");
  if (hcell && hcell.dataset.col !== undefined && !e.target.closest(".row")) {
    const c = Number(hcell.dataset.col);
    selectColumn(c);
    headerMenu(c, e.clientX, e.clientY);
    return;
  }
  const hit = rowTarget(e);
  if (!hit) return;
  select(hit.d, hit.col);
  cellMenu(hit.d, hit.col, e.clientX, e.clientY);
});

// ---------- copy ----------

async function copyText(text) {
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
    if (!done) throw "copy failed";
  }
}

// Display cells are cut for speed, so copies fetch the full row. The row id
// is looked up directly, as its block may not be cached.
async function fullRow(d) {
  const t = state;
  if (t.id === null) return null;
  const { ids } = await invoke("get_rows", { tab: t.id, start: source(d), count: 1, view: t.view !== null });
  if (ids.length === 0) throw "row out of range";
  return invoke("get_row_text", { tab: t.id, row: ids[0] });
}

async function copyColumnName(c) {
  try {
    await copyText(columnLabel(c));
    setMessage("열 이름을 복사했습니다");
  } catch (e) {
    setMessage(`복사 오류: ${errorText(e)}`, true);
  }
}

async function copyCell(d, c) {
  try {
    const cells = await fullRow(d);
    if (!cells) return;
    await copyText(cells[c] ?? "");
    setMessage("셀을 복사했습니다");
  } catch (e) {
    setMessage(`복사 오류: ${errorText(e)}`, true);
  }
}

// Copies the shown columns, in display order, as one tab-separated line.
async function copyRow(d) {
  try {
    const cells = await fullRow(d);
    if (!cells) return;
    const quote = (s) => (/[\t\n\r"]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s);
    await copyText(state.lay.shown.map((c) => quote(cells[c] ?? "")).join("\t"));
    setMessage("행을 복사했습니다 (탭 구분)");
  } catch (e) {
    setMessage(`복사 오류: ${errorText(e)}`, true);
  }
}
