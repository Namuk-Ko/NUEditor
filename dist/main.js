"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const BLOCK = 200;              // rows per fetch
const CACHE_CHARS = 40_000_000; // LRU budget per tab, in decoded characters

// One counter for every generation number, so values never repeat across
// tabs and a stale response can be told apart by comparing numbers.
let seq = 0;
const next = () => ++seq;

function blankTab() {
  return {
    id: null,         // backend tab id, set once open_file returns
    path: null,
    closed: false,
    gen: 0,           // bumps on every (re)open
    cacheGen: next(), // bumps whenever the row source changes
    totalRows: 0,     // records in the file, including the header row
    cache: new Map(),
    cacheChars: 0,
    pending: new Set(),
    widths: [],
    order: [],        // display order of columns (display-only, file untouched)
    hidden: new Set(),
    frozenThrough: -1, // columns up to this one (display order) stay pinned
    anchor: null,     // scroll target kept by scrollToRow in scaled mode
    frozenRows: 0,    // leading display rows pinned under the header
    lay: { shown: [], left: new Map(), total: 0, frozen: [], frozenW: 0 },
    header: null,
    gutterW: 72,
    selected: -1,     // display row index
    selRow: null,     // { id, cells } of the selected row
    activeCol: -1,
    reveal: false,    // scroll to the selection when the tab is shown again
    findGen: 0,       // bumps with every search, so only the last one counts
    selCol: -1,       // column selected by a header click
    view: null,       // { count, filter } while a filter/sort is active
    applied: null,    // filter behind the view; `filter` is what the bar shows
    viewGen: 0,       // bumps when a pending filter result must be ignored
    sort: null,       // { col, desc }
    applying: false,
    headerOn: true,
    quoteAware: true,
    delim: "",        // delimiter text, or "" to detect
    notice: null,     // { suggestion } while the delimiter looks wrong
    noticeOff: false, // the user chose to keep the delimiter
    delimUsed: ",",   // delimiter the file was read with
    enc: "UTF-8",
    bom: false,
    delimText: null,  // what was typed for a custom delimiter, null for a preset
    dropped: false,   // reopening removed a filter or sort
    size: 0,
    filter: { col: "", op: "contains", value: "", matchCase: false },
    scrollTop: 0,
    scrollLeft: 0,
    msg: "",
    msgError: false,
    progress: 0,
  };
}

let tabs = [];
let state = blankTab(); // the active tab

const offset = (t = state) => (t.headerOn && t.totalRows > 0 ? 1 : 0);
const dataRows = () => (state.view ? state.view.count : Math.max(0, state.totalRows - offset()));
// Index into the current row source: a view position, or a file row.
const source = (d) => (state.view ? d : d + offset());

function setMessage(text, isError = false, t = state) {
  t.msg = text;
  t.msgError = isError;
  if (t === state) paintStatus();
}

function setProgress(pct, t = state) {
  t.progress = pct;
  if (t === state) $("progress-bar").style.width = `${pct}%`;
}

function paintStatus() {
  const el = $("st-msg");
  el.textContent = state.msg;
  el.classList.toggle("error", state.msgError);
  $("st-file").textContent = state.path || "파일 없음";
  $("st-file").title = state.path || "";
  $("st-meta").textContent = metaText(state);
  $("progress-bar").style.width = `${state.progress}%`;
}

// Syncs every control outside the grid with the active tab.
function paintChrome() {
  paintStatus();
  $("opt-header").checked = state.headerOn;
  $("opt-quote").checked = state.quoteAware;
  paintDelimiter();
  paintButtons();
  $("f-op").value = state.filter.op;
  $("filter").value = state.filter.value;
  paintNotice();
  $("f-case").checked = state.filter.matchCase;
  paintCase();
  refreshColumnSelect();
  paintInspector();
  renderTabs();
}

// Buttons that would do nothing right now are disabled.
function paintButtons() {
  const ready = state.totalRows > 0;
  for (const id of ["btn-find", "btn-prev"]) $(id).disabled = !ready;
  for (const id of ["btn-save", "btn-apply", "btn-clear"]) $(id).disabled = !ready || state.applying;
  $("opt-header").disabled = state.applying;
}

// Size, rows without the header, and how the file was read.
function metaText(t) {
  if (t.totalRows === 0) return "";
  const rows = (t.totalRows - offset(t)).toLocaleString();
  return `${rows}행 | ${formatBytes(t.size)} | ${t.enc === "EUC-KR" ? "CP949" : t.enc} | 구분자 ${delimiterName(t.delimUsed)}`;
}

function clearSelection(t) {
  t.selected = -1;
  t.selRow = null;
  t.activeCol = -1;
  t.reveal = false;
  if (t === state) paintInspector();
}

function resetCache(t = state) {
  t.cacheGen = next();
  t.cache = new Map();
  t.cacheChars = 0;
  t.pending = new Set();
}

// ---------- tabs ----------

const baseName = (p) => p.split(/[\\/]/).pop();

function renderTabs() {
  const frag = document.createDocumentFragment();
  tabs.forEach((t) => {
    const el = document.createElement("div");
    el.className = t === state ? "tab active" : "tab";
    el.title = `${t.path}\n다음 탭: Ctrl+Tab`;
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = baseName(t.path);
    const close = document.createElement("button");
    close.className = "close";
    close.textContent = "×";
    close.title = "닫기 (Ctrl+W)";
    close.addEventListener("click", (e) => { e.stopPropagation(); closeTab(t); });
    el.addEventListener("mousedown", (e) => {
      if (e.button === 1) { e.preventDefault(); closeTab(t); }
      else if (e.button === 0 && !e.target.closest(".close")) activate(t);
    });
    el.append(name, close);
    frag.append(el);
  });
  $("tabs").replaceChildren(frag);
}

function activate(t) {
  if (t === state) return;
  hideMenu();
  state.scrollTop = viewport.scrollTop;
  state.scrollLeft = viewport.scrollLeft;
  state = t;
  paintChrome();
  render(); // sizes the canvas so the saved scroll position fits
  viewport.scrollTop = t.scrollTop;
  viewport.scrollLeft = t.scrollLeft;
  if (t.reveal) {
    t.reveal = false;
    scrollToRow(t.selected);
    scrollToColumn(t.activeCol);
  }
  render();
}

function closeTab(t) {
  t.closed = true;
  t.gen = next();
  t.viewGen = next();
  if (t.id !== null) invoke("close_tab", { tab: t.id });
  const i = tabs.indexOf(t);
  if (i >= 0) tabs.splice(i, 1);
  if (t === state) {
    const nextTab = tabs[Math.min(i, tabs.length - 1)];
    if (nextTab) {
      state = blankTab(); // so activate() does not save into the closed tab
      activate(nextTab);
    } else {
      state = blankTab();
      paintChrome();
      render();
    }
  } else {
    renderTabs();
  }
}

// ---------- open / load ----------

// Opens `path` in a new tab, or reopens tab `t` in place.
async function openPath(path, t = null) {
  if (!path) return;
  if (!t) {
    t = blankTab();
    t.path = path;
    tabs.push(t);
    activate(t);
  }
  const gen = (t.gen = next());
  abandonApply(t);
  resetCache(t);
  clearSelection(t);
  // Kept until a file opens, as reopening twice in a row clears it only once.
  t.dropped ||= t.applied !== null || t.sort !== null;
  Object.assign(t, {
    path, totalRows: 0, widths: [], order: [], hidden: new Set(), frozenThrough: -1, frozenRows: 0,
    anchor: null,
    header: null, selCol: -1, view: null, applied: null, sort: null,
    notice: null, scrollTop: 0, scrollLeft: 0,
  });
  layout(t);
  setMessage("파일 여는 중...", false, t);
  if (t === state) {
    viewport.scrollTop = 0;
    viewport.scrollLeft = 0;
    paintChrome();
    render();
  }
  let id;
  try {
    id = await invoke("open_file", {
      path, quoteAware: t.quoteAware, delimiter: t.delim || null, tab: t.id,
    });
  } catch (e) {
    if (gen === t.gen) setMessage(errorText(e), true, t);
    return;
  }
  if (t.closed) { invoke("close_tab", { tab: id }); return; }
  t.id = id;
  pollStatus(t, gen, performance.now());
}

async function pollStatus(t, gen, started) {
  if (gen !== t.gen) return;
  let s;
  try {
    s = await invoke("status", { tab: t.id });
  } catch (e) {
    return; // closed meanwhile
  }
  if (gen !== t.gen) return;
  const pct = s.total > 0 ? (100 * s.progress) / s.total : 100;
  setProgress(s.state === "loading" ? pct : 0, t);
  if (s.state === "loading") {
    setMessage(`파일 여는 중... ${pct.toFixed(0)}%`, false, t);
    setTimeout(() => pollStatus(t, gen, started), 100);
    return;
  }
  if (s.state === "error") {
    setMessage(errorText(s.error), true, t);
    return;
  }
  const secs = ((performance.now() - started) / 1000).toFixed(2);
  t.totalRows = s.rows;
  t.delimUsed = s.delimiter;
  t.enc = s.encoding;
  t.bom = s.bom;
  t.gutterW = Math.max(56, 20 + 8 * s.rows.toLocaleString().length);
  t.size = s.total;
  t.notice = s.check_delimiter && !t.noticeOff ? { current: s.delimiter, suggestion: s.suggestion } : null;
  if (s.suspect_quotes) {
    setMessage(`짝이 안 맞는 따옴표가 있어 행이 합쳐졌을 수 있습니다. '따옴표 인식'을 꺼 주세요.${t.dropped ? " 필터와 정렬은 해제했습니다." : ""}`, true, t);
  } else {
    setMessage(`파일을 열었습니다 (${secs}초)${t.dropped ? ". 필터와 정렬은 해제했습니다." : ""}`, false, t);
  }
  t.dropped = false;
  if (t === state) {
    paintStatus();
    paintButtons();
    paintNotice();
    render();
  }
}

// Every place that names or offers a delimiter uses this list.
const DELIMITERS = { ",": "쉼표 (,)", "\t": "탭", "|": "파이프 (|)", ";": "세미콜론 (;)", "¶": "필크로우 (¶)" };
const delimiterName = (d) => DELIMITERS[d] ?? (d === " " ? "공백" : `'${escapeDelimiter(d)}'`);

// What to type for a delimiter: blanks and control characters as \t or \xHH.
const escapeDelimiter = (d) =>
  d.replace(/[\x00-\x20\x7f-\xa0]/g, (c) => (c === "\t" ? "\\t" : `\\x${c.charCodeAt(0).toString(16).padStart(2, "0")}`));

// The reverse: \t and \xHH turned into the characters they stand for.
const unescapeDelimiter = (text) =>
  text.replace(/\\t|\\x([0-9a-f]{2})/gi, (m, hex) => (hex ? String.fromCharCode(parseInt(hex, 16)) : "\t"));

const validDelimiter = (d) => d !== "" && !/["\r\n]/.test(d);
const BAD_DELIMITER = "구분자를 입력해 주세요. 따옴표와 줄바꿈은 쓸 수 없습니다.";

for (const id of ["opt-delim", "save-delim"]) {
  for (const [d, name] of Object.entries(DELIMITERS)) $(id).append(new Option(name, d));
  $(id).append(new Option("직접 입력", "custom"));
}

function formatBytes(n) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i ? 1 : 0)} ${units[i]}`;
}

// ---------- row cache ----------

// Returns { id, cells } for a source index of the active tab, or null while
// it loads.
function getRow(src) {
  const b = Math.floor(src / BLOCK);
  const block = state.cache.get(b);
  if (!block) { fetchBlock(state, b); return null; }
  state.cache.delete(b); // refresh LRU position
  state.cache.set(b, block);
  const k = src - b * BLOCK;
  return k < block.rows.length ? { id: block.ids[k], cells: block.rows[k] } : null;
}

async function fetchBlock(t, b) {
  if (t.pending.has(b) || t.id === null) return;
  const cacheGen = t.cacheGen;
  const inView = t.view !== null;
  t.pending.add(b);
  try {
    const block = await invoke("get_rows", { tab: t.id, start: b * BLOCK, count: BLOCK, view: inView });
    if (cacheGen !== t.cacheGen) return;
    block.chars = block.rows.reduce((n, r) => n + r.reduce((m, c) => m + c.length, 0), 0);
    t.cache.set(b, block);
    t.cacheChars += block.chars;
    while (t.cacheChars > CACHE_CHARS && t.cache.size > 1) {
      const oldest = t.cache.keys().next().value;
      t.cacheChars -= t.cache.get(oldest).chars;
      t.cache.delete(oldest);
    }
    absorbColumns(t, block.rows, !inView && b === 0);
    if (t === state) scheduleRender();
  } catch (e) {
    if (cacheGen === t.cacheGen) setMessage(errorText(e), true, t);
  } finally {
    if (cacheGen === t.cacheGen) t.pending.delete(b);
  }
}

// Column widths are measured from the file's first block only, so they stay
// put while scrolling. Later blocks only add columns at the default width.
function absorbColumns(t, rows, measure) {
  const widths = t.widths;
  const before = widths.length;
  for (const row of rows) {
    for (let c = 0; c < row.length; c++) {
      if (widths[c] === undefined) widths[c] = measure ? 60 : DEFAULT_COL_W;
      if (measure) widths[c] = Math.max(widths[c], Math.min(360, 24 + 8 * displayLength(row[c])));
    }
  }
  if (measure && rows.length > 0) t.header = rows[0];
  layout(t);
  if (t === state && (measure || widths.length !== before)) refreshColumnSelect();
}

function displayLength(s) {
  let n = 0;
  for (const ch of s.slice(0, 60)) n += ch.charCodeAt(0) > 0x2e80 ? 2 : 1;
  return n;
}

function letterName(c) {
  let s = "";
  for (let n = c + 1; n > 0; n = Math.floor((n - 1) / 26)) {
    s = String.fromCharCode(65 + ((n - 1) % 26)) + s;
  }
  return s;
}

function columnLabel(c, t = state) {
  if (t.headerOn && t.header && t.header[c] !== undefined && t.header[c] !== "") return t.header[c];
  return letterName(c);
}

function refreshColumnSelect() {
  const sel = $("f-col");
  const frag = document.createDocumentFragment();
  const all = new Option("행 전체", "");
  frag.append(all);
  for (let c = 0; c < state.widths.length; c++) frag.append(new Option(columnLabel(c), String(c)));
  sel.replaceChildren(frag);
  sel.value = state.filter.col;
  if (sel.value !== state.filter.col) sel.value = "";
}

// Original data row number (1-based) of a file row id.
const rowNumber = (id) => id - offset() + 1;

// ---------- search / goto ----------

// Finds the next (or previous) row containing the search text, wrapping.
async function findNext(backward = false) {
  const t = state;
  const query = $("search").value;
  const matchCase = $("search-case").checked;
  if (!query || t.totalRows === 0 || t.id === null) return;
  const cacheGen = t.cacheGen;
  const gen = (t.findGen = next());
  const stale = () => gen !== t.findGen || cacheGen !== t.cacheGen;
  const inView = t.view !== null;
  const off = inView ? 0 : offset(t);
  const g = geometry();
  const here = t.selected >= 0 ? t.selected : g.frozenRows + g.first - (backward ? 0 : 1);
  const from = backward ? here : here + 1;
  setMessage("검색 중...", false, t);
  try {
    let hit = await invoke("find", { tab: t.id, query, fromRow: from + off, view: inView, backward, matchCase });
    // A match in the header row does not count; search on past it.
    if (!stale() && hit !== null && hit < off) {
      hit = await invoke("find", { tab: t.id, query, fromRow: backward ? 0 : off, view: false, backward, matchCase });
    }
    if (stale()) {
      // A newer search has its own message; otherwise the rows changed.
      if (gen === t.findGen && t.msg === "검색 중...") setMessage("", false, t);
      return;
    }
    if (hit === null || hit < off) {
      setMessage(`검색 결과가 없습니다: ${query.slice(0, 50)}`, false, t);
      return;
    }
    const { ids, rows } = await invoke("get_rows", { tab: t.id, start: hit, count: 1, view: inView });
    if (stale()) return;
    const d = hit - off;
    const re = textPattern(query, matchCase);
    // Point at the matching cell too: in a wide file it is often off screen.
    const col = t.lay.shown.find((c) => occurrences(rows[0]?.[c] ?? "", re).length > 0) ?? -1;
    const wrapped = backward ? d >= from : d < from;
    const notes = [];
    if (wrapped) notes.push(backward ? "끝에서 다시 검색" : "처음부터 다시 검색");
    if (col < 0) notes.push("숨긴 열이나 화면에서 잘린 부분에 있음");
    const row = (ids[0] - offset(t) + 1).toLocaleString();
    setMessage(`${row}행에서 찾았습니다${notes.length ? ` (${notes.join(", ")})` : ""}`, false, t);
    const found = rows[0] ? { id: ids[0], cells: rows[0] } : null;
    if (t !== state) {
      Object.assign(t, { selected: d, activeCol: col, selCol: -1, selRow: found, reveal: true });
      return;
    }
    select(d, col, found);
    scrollToRow(d);
    scrollToColumn(col);
  } catch (e) {
    if (!stale()) setMessage(`검색 오류: ${errorText(e)}`, true, t);
  }
}

// Goes to the row with this number in the "#" column.
async function gotoRow() {
  const t = state;
  const n = parseInt($("goto").value, 10);
  const total = t.totalRows - offset(t);
  if (!Number.isFinite(n) || total <= 0) return;
  if (n < 1 || n > total) {
    setMessage(`1부터 ${total.toLocaleString()}까지 입력해 주세요`, true);
    return;
  }
  let d = n - 1;
  if (t.view) {
    const cacheGen = t.cacheGen;
    try {
      d = await invoke("locate", { tab: t.id, row: n - 1 + offset(t) });
    } catch (e) {
      setMessage(errorText(e), true, t);
      return;
    }
    if (t !== state || cacheGen !== t.cacheGen) return;
    if (d === null) {
      setMessage(`${n.toLocaleString()}행은 지금 필터 결과에 없습니다`, true);
      return;
    }
  }
  setMessage("");
  select(d, -1);
  scrollToRow(d);
}

// ---------- filter / sort ----------

const TEXT_OPS = ["contains", "regex"];

function readFilter() {
  state.filter = {
    col: $("f-col").value, op: $("f-op").value, value: $("filter").value, matchCase: $("f-case").checked,
  };
  paintCase();
  return state.filter;
}

// Case only matters where text is tested for being the same.
function paintCase() {
  $("f-case-label").hidden = !["contains", "regex", "eq", "ne"].includes(state.filter.op);
}

const OP_LABELS = { contains: "포함", regex: "정규식", eq: "=", ne: "!=", gt: ">", ge: ">=", lt: "<", le: "<=" };

// What to highlight for a filter, and its label.
function filterMarks(f) {
  const col = f.col === "" ? null : Number(f.col);
  let re = null;
  if (f.op === "contains") {
    re = textPattern(f.value, f.matchCase);
  } else if (f.op === "regex") {
    // The backend uses Rust regex; JS accepts nearly all of it. Without a
    // working translation the rows still show, just without marks.
    let src = f.value;
    let flags = f.matchCase ? "g" : "gi";
    if (src.startsWith("(?i)")) { src = src.slice(4); flags = "gi"; }
    try { re = new RegExp(src, flags + "u"); } catch {
      try { re = new RegExp(src, flags); } catch { re = null; }
    }
  }
  return { col, op: f.op, value: f.value, re, label: `${OP_LABELS[f.op] ?? f.op} ${f.value}` };
}

// Korean text for every error the engine returns. An unknown one is shown as
// it is, after a Korean introduction.
const ERRORS = [
  [/^cannot (open|map) file: (.*)/s, "파일을 열지 못했습니다", 2],
  [/^UTF-16 files/, "UTF-16 파일은 아직 열 수 없습니다. UTF-8로 저장한 파일을 열어 주세요."],
  [/^the delimiter does not exist in (EUC-KR|UTF-8|the encoding of the open file)$/, "이 구분자는 열린 파일의 인코딩에 없는 문자라 쓸 수 없습니다"],
  [/^the delimiter does not exist in this encoding/, "이 구분자는 선택한 인코딩으로 저장할 수 없습니다"],
  [/^unsupported delimiter/, "이 구분자는 쓸 수 없습니다"],
  [/^invalid regex: (.*)/s, "정규식이 올바르지 않습니다", 1],
  [/^choose a column to compare/, "값을 비교하려면 열을 골라 주세요"],
  [/^text is too long/, "글자가 너무 깁니다"],
  [/^too many rows/, "행이 너무 많아 필터와 정렬을 쓸 수 없습니다"],
  [/^tab is closed/, "닫힌 탭입니다"],
  [/^file is still loading/, "파일을 여는 중입니다. 잠시 뒤에 다시 해 주세요."],
  [/^no filter is active/, "필터나 정렬이 이미 해제되었습니다"],
  [/^row out of range/, "없는 행입니다"],
  [/^the row is too long to copy/, "행이 너무 길어 복사할 수 없습니다"],
  [/^a row is too long/, "한 행이 너무 길어 저장할 수 없습니다. '따옴표 인식'이 켜져 있으면 끄고 다시 저장해 주세요."],
  [/^the file is open/, "지금 열려 있는 파일에는 덮어쓸 수 없습니다. 다른 이름을 골라 주세요."],
  [/^cannot (create|write|replace) file: (.*)/s, "파일을 저장하지 못했습니다", 2],
  [/^cancelled/, "취소했습니다"],
];

function errorText(e) {
  const s = String(e);
  for (const [pattern, text, detail] of ERRORS) {
    const m = s.match(pattern);
    // The regex engine draws the spot over several lines; its last line says why.
    if (m) return detail ? `${text} (${m[detail].trim().split("\n").pop().replace(/^error: /, "")})` : text;
  }
  return `예상하지 못한 문제가 생겼습니다 (${s})`;
}

// Filters and sorts the active tab. `what` says what the user did: "filter"
// applies the conditions in the bar, while "sort" and "header" keep the ones
// already applied, whatever the bar shows by now.
async function applyView(what, prevSort = state.sort) {
  const t = state;
  if (t.totalRows === 0 || t.applying || t.id === null) return;
  const prevApplied = t.applied;
  if (what === "filter") {
    const typed = readFilter();
    const text = TEXT_OPS.includes(typed.op);
    if (!text && typed.col === "") {
      setMessage(errorText("choose a column to compare"), true, t);
      return;
    }
    t.applied = text && typed.value === "" ? null : { ...typed };
  }
  const f = t.applied;
  if (!f && !t.sort) {
    clearView(t, what === "sort" ? "정렬을 해제했습니다" : "필터를 해제했습니다");
    return;
  }
  // Opening, clearing or closing bumps viewGen, so a result that arrives
  // after that is dropped.
  const viewGen = (t.viewGen = next());
  const stale = () => viewGen !== t.viewGen;
  t.applying = true;
  if (t === state) paintButtons();
  const timer = setInterval(async () => {
    let p;
    try { p = await invoke("view_progress", { tab: t.id }); } catch { return; }
    if (!t.applying || stale() || !p.phase) return;
    const pct = p.total > 0 ? (100 * p.done) / p.total : 0;
    setProgress(pct, t);
    // Ordering comes after the keys are read and has no progress of its own.
    const step = p.phase === "filter" ? "필터 적용 중" : pct < 100 ? "정렬 중" : "정렬 마무리 중";
    setMessage(`${step}... ${pct.toFixed(0)}%`, false, t);
  }, 150);
  try {
    const info = await invoke("apply_view", {
      tab: t.id,
      filter: f ? { column: f.col === "" ? null : Number(f.col), op: f.op, value: f.value, match_case: f.matchCase } : null,
      sort: t.sort ? { column: t.sort.col, desc: t.sort.desc } : null,
      header: t.headerOn,
    });
    if (stale()) return;
    t.view = { count: info.count, filter: f && filterMarks(f) };
    resetCache(t);
    clearSelection(t);
    t.scrollTop = 0;
    if (t === state) { hideMenu(); viewport.scrollTop = 0; }
    const secs = (info.ms / 1000).toFixed(2);
    const done = what === "sort" && !t.sort ? "정렬을 해제했습니다"
      : what === "sort" || !f ? "정렬했습니다" : `필터 결과 ${info.count.toLocaleString()}행`;
    setMessage(`${done} (${secs}초)`, false, t);
  } catch (e) {
    if (stale()) return;
    // The backend keeps the previous result, so the conditions go back too.
    t.sort = prevSort;
    t.applied = prevApplied;
    if (what === "header") {
      t.headerOn = !t.headerOn;
      resetCache(t);
      if (t === state) paintChrome();
    }
    const name = what === "sort" || !f ? "정렬" : "필터";
    if (String(e) === "cancelled") setMessage(`${name} 적용을 취소했습니다`, false, t);
    else setMessage(`${name} 오류: ${errorText(e)}`, true, t);
  } finally {
    clearInterval(timer);
    if (stale()) return;
    t.applying = false;
    setProgress(0, t);
    if (t === state) { paintButtons(); render(); }
  }
}

// A pending apply_view result is dropped from here on, so release its lock
// on the controls instead of waiting for a sort that cannot be stopped.
function abandonApply(t) {
  t.viewGen = next();
  t.applying = false;
  setProgress(0, t);
  if (t === state) paintButtons();
}

async function clearView(t, message) {
  abandonApply(t);
  t.applied = null;
  t.sort = null;
  if (t.id !== null) await invoke("clear_view", { tab: t.id }).catch(() => {});
  t.view = null;
  resetCache(t);
  clearSelection(t);
  t.scrollTop = 0;
  setMessage(message, false, t);
  if (t === state) {
    hideMenu();
    viewport.scrollTop = 0;
    render();
  }
}

function toggleSort(c) {
  if (state.totalRows === 0 || state.applying) return;
  const prev = state.sort;
  if (!prev || prev.col !== c) state.sort = { col: c, desc: false };
  else if (!prev.desc) state.sort = { col: c, desc: true };
  else state.sort = null;
  applyView("sort", prev);
}

// ---------- events ----------

async function pickAndOpen() {
  const path = await invoke("pick_file");
  if (path) openPath(path);
}

$("btn-open").addEventListener("click", pickAndOpen);
$("btn-find").addEventListener("click", () => findNext());
$("btn-prev").addEventListener("click", () => findNext(true));
$("btn-apply").addEventListener("click", () => applyView("filter"));
$("btn-clear").addEventListener("click", () => {
  $("filter").value = "";
  readFilter();
  clearView(state, "필터와 정렬을 해제했습니다");
});
for (const id of ["f-col", "f-op", "f-case"]) $(id).addEventListener("change", readFilter);
$("filter").addEventListener("input", readFilter);

// Enter confirms a typed value, except the Enter that ends Korean composition
// (WebKit reports that one only through keyCode 229).
function onEnter(id, action) {
  $(id).addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.isComposing && e.keyCode !== 229) action(e);
  });
}

onEnter("filter", () => applyView("filter"));
onEnter("search", (e) => findNext(e.shiftKey));
onEnter("goto", gotoRow);
onEnter("delim-custom", typeDelimiter);
// Matches in visible cells are highlighted while typing.
$("search").addEventListener("input", scheduleRender);
$("search-case").addEventListener("change", scheduleRender);
$("opt-header").addEventListener("change", () => {
  state.headerOn = $("opt-header").checked;
  // Row numbers and column names depend on the header row; resetting the
  // cache also drops a find that was computed with the old offset.
  resetCache();
  clearSelection(state);
  refreshColumnSelect();
  paintStatus();
  if (state.view) applyView("header"); else render();
});
$("opt-quote").addEventListener("change", () => {
  state.quoteAware = $("opt-quote").checked;
  if (state.path) openPath(state.path, state);
});

// Asks about the delimiter when the rows do not split evenly with it.
function paintNotice() {
  const n = state.notice;
  $("notice").hidden = !n;
  if (!n) return;
  const now = `현재 구분자: ${delimiterName(n.current)}.`;
  $("notice-text").textContent = n.suggestion
    ? `구분자 확인이 필요합니다. ${now} 이 파일은 ${delimiterName(n.suggestion[0])} 기준으로 나누면 ${n.suggestion[1]}열로 맞습니다. 변경할까요?`
    : `구분자 확인이 필요합니다. ${now} 이 구분자로는 열이 고르게 나뉘지 않습니다.`;
  $("notice-ok").textContent = n.suggestion ? "변경" : "구분자 설정";
}

$("notice-ok").addEventListener("click", () => {
  const { suggestion } = state.notice;
  if (!suggestion) { $("opt-delim").focus(); $("opt-delim").showPicker?.(); return; }
  const preset = [...$("opt-delim").options].some((o) => o.value === suggestion[0]);
  setDelimiter(suggestion[0], preset ? null : escapeDelimiter(suggestion[0]));
});
$("notice-no").addEventListener("click", () => {
  state.notice = null;
  state.noticeOff = true;
  paintNotice();
});

function setDelimiter(delim, text) {
  state.noticeOff = false;
  state.delim = delim;
  state.delimText = text;
  state.filter.col = ""; // the columns change, so the old number means another one
  if (state.path) openPath(state.path, state);
}

// Shows the delimiter in use, dropping one that was typed but not confirmed.
function paintDelimiter() {
  $("opt-delim").value = state.delimText === null ? state.delim : "custom";
  $("delim-custom").hidden = state.delimText === null;
  $("delim-custom").value = state.delimText ?? "";
}

// Choosing "custom" only shows the input; the file reopens once one is typed.
$("opt-delim").addEventListener("change", () => {
  if ($("opt-delim").value !== "custom") { setDelimiter($("opt-delim").value, null); return; }
  $("delim-custom").hidden = false;
  $("delim-custom").focus();
});
$("delim-custom").addEventListener("blur", () => {
  // Switching to another app is not giving up.
  if (document.hasFocus()) paintDelimiter();
});

function typeDelimiter() {
  const text = $("delim-custom").value;
  const delim = unescapeDelimiter(text);
  if (validDelimiter(delim)) setDelimiter(delim, text);
  else setMessage(BAD_DELIMITER, true);
}
viewport.addEventListener("scroll", scheduleRender, { passive: true });
window.addEventListener("resize", scheduleRender);

const typing = () => document.activeElement.matches("input:not([type=checkbox]), select, textarea");

window.addEventListener("keydown", (e) => {
  if ($("save-dialog").open) return; // the dialog handles its own keys
  const mod = e.ctrlKey || e.metaKey;
  const key = e.key.toLowerCase();
  // Escape closes what is open or stops what is running.
  if (e.key === "Escape") {
    if (!menu.hidden) hideMenu();
    else if (document.activeElement === $("delim-custom")) $("delim-custom").blur();
    else if (state.applying) invoke("cancel_view", { tab: state.id }).catch(() => {});
    return;
  }
  if (mod && key === "o") { e.preventDefault(); pickAndOpen(); }
  else if (mod && key === "s") { e.preventDefault(); openSaveDialog(); }
  else if (mod && key === "f") { e.preventDefault(); $("search").select(); }
  else if (mod && key === "g") { e.preventDefault(); $("goto").select(); }
  else if (mod && key === "l") { e.preventDefault(); $("filter").select(); }
  else if (mod && key === "w") { e.preventDefault(); if (tabs.includes(state)) closeTab(state); }
  else if (mod && e.key === "Tab" && tabs.length > 1) {
    e.preventDefault();
    const i = tabs.indexOf(state);
    activate(tabs[(i + (e.shiftKey ? tabs.length - 1 : 1)) % tabs.length]);
  }
  else if (e.key === "F3") { e.preventDefault(); findNext(e.shiftKey); }
  else if (typing()) { /* leave keys to the focused field */ }
  // Ctrl+C copies the selected cell unless the user selected text to copy.
  else if (mod && key === "c" && state.selected >= 0 && window.getSelection().isCollapsed) {
    e.preventDefault();
    if (e.shiftKey || state.activeCol < 0) copyRow(state.selected);
    else copyCell(state.selected, state.activeCol);
  }
  else if (state.path && navigate(e)) { e.preventDefault(); viewport.focus(); }
});

listen("tauri://drag-drop", (e) => {
  // Opening switches tabs, and the save dialog is about the current one.
  if ($("save-dialog").open) return;
  const paths = (e.payload && e.payload.paths) || [];
  for (const p of paths) openPath(p);
});

paintChrome();
render();
