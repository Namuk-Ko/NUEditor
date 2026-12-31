"use strict";
// "Join" dialog: adds columns of another file to the rows of the active tab
// where the keys are the same, and writes the result to a new file. Uses state,
// invoke and helpers from main.js, save.js and outside.js.

const joinDialog = $("join-dialog");
const MAX_KEYS = 5;
let join = null; // what the open dialog is about, see openJoinDialog

const jNote = (text, isError = false) => {
  $("j-note").textContent = text;
  $("j-note").classList.toggle("error", isError);
};

// Names of a tab's columns, also of one that was never shown.
async function columnsOf(t) {
  const cells = await invoke("join_columns", { tab: t.id });
  const names = cells.map((name, c) => (t.headerOn && name.slice(0, 200)) || letterName(c));
  const seen = new Map();
  for (const name of names) seen.set(name, (seen.get(name) ?? 0) + 1);
  // Names that repeat get their letter, to tell them apart.
  return names.map((name, c) => (seen.get(name) > 1 ? `${name} (${letterName(c)})` : name));
}

// Waits until a tab's file can be read or has failed to open.
async function loaded(t, show = () => {}) {
  for (;;) {
    const { gen } = t;
    const s = t.id === null ? null : await invoke("status", { tab: t.id }).catch(() => null);
    if (t.closed || t.msgError || t.totalRows > 0) return;
    if (gen === t.gen && s && s.state === "ready" && s.rows === 0) return;
    show(t.msg);
    await new Promise((r) => setTimeout(r, 100));
  }
}

async function openJoinDialog() {
  if (!(await confirmCell())) return;
  if (openDialog() || state.id === null || state.totalRows === 0) return;
  if (state.applying) { setMessage(tr("joinWhileApplying"), true); return; }
  const t = state;
  const { gen } = t;
  let left;
  try {
    left = await columnsOf(t);
  } catch (e) {
    if (gen === t.gen) setMessage(errorText(e), true, t);
    return;
  }
  if (t !== state || gen !== t.gen || openDialog()) return;
  join = {
    t, left,
    other: null, right: [],  // the tab whose columns are added, and their names
    chosen: false,           // the user picked columns; they stay when a key changes
    pick: 0,                 // bumps when another file is chosen
    ask: 0,                  // changes when the count is no longer up to date
    count: null,             // { request, info } once counted
    lossy: null,             // the path waiting for a yes to substitutes
    changeAccepted: false,
    busy: null,              // "native" while the system asks for a file, "check" or "write"
  };
  $("j-case").checked = true;
  $("j-zeros").checked = false;
  $("j-numbers").checked = false;
  $("j-inner").value = "";
  $("j-first").value = "";
  $("j-pending").hidden = !isPending(t);
  $("j-view-row").hidden = t.view === null;
  $("j-view").checked = t.view !== null;
  if (t.view) $("j-view-count").textContent = rowsText(t.view.count);
  const moved = t.order.some((c, i) => c !== i);
  $("j-cols").hidden = t.hidden.size === 0 && !moved;
  $("j-keys").replaceChildren();
  $("j-take").replaceChildren();
  leaveFile();
  jNote("");
  joinDialog.showModal();
  const ready = tabs.filter((o) => o !== t && o.id !== null && o.totalRows > 0);
  if (ready.length === 1) chooseFile(ready[0]);
  paintJoin();
}

// Forgets the file to add, its columns and what was counted.
function leaveFile() {
  Object.assign(join, { other: null, right: [], count: null, ask: next() });
  $("j-fields").hidden = true;
  joinAskLoss(null);
  fillFiles();
  paintJoin();
  return ++join.pick;
}

function fillFiles() {
  const options = [new Option(tr("joinPick"), "")];
  tabs.forEach((o) => {
    if (o !== join.t && o.id !== null && o.totalRows > 0) options.push(new Option(baseName(o.path), String(o.id)));
  });
  options[0].disabled = true;
  options.push(new Option(tr("joinOpen"), "open"));
  $("j-file").replaceChildren(...options);
  $("j-file").value = join.other ? String(join.other.id) : "";
}

// Opens a file in a tab behind the dialog and waits until it can be read.
async function openBehind(path, show) {
  const id = await invoke("tab_of", { path }).catch(() => null);
  let t = tabs.find((o) => o.id === id && id !== null);
  if (!t) {
    t = blankTab();
    t.path = path;
    tabs.push(t);
    renderTabs();
    await openPath(path, t);
  }
  await loaded(t, show);
  return t;
}

// Whether the dialog is still about `j`, and about the file chosen last.
const choosing = (j, pick) => j === join && pick === j.pick;

async function pickOther() {
  const j = join;
  const pick = leaveFile();
  j.busy = "native";
  paintJoin();
  let path = null;
  try {
    path = await invoke("pick_file", { allFiles: tr("allFiles") });
  } finally {
    j.busy = null;
    if (j === join) paintJoin();
  }
  if (!choosing(j, pick)) return;
  jNote("");
  if (!path) return;
  const t = await openBehind(path, (text) => { if (choosing(j, pick)) jNote(text); });
  if (!choosing(j, pick)) return;
  if (t !== j.t && t.totalRows > 0) { chooseFile(t); return; }
  fillFiles();
  jNote(t === j.t ? tr("joinPick") : t.msgError ? t.msg : tr("joinEmpty"), true);
}

async function chooseFile(t) {
  const j = join;
  const pick = leaveFile();
  $("j-file").value = String(t.id);
  let right;
  try {
    right = await columnsOf(t);
  } catch (e) {
    if (choosing(j, pick)) jNote(errorText(e), true);
    return;
  }
  if (!choosing(j, pick)) return;
  Object.assign(j, { other: t, right, chosen: false, changeAccepted: false });
  fillFiles();
  $("j-fields").hidden = false;
  $("j-keys").replaceChildren();
  addKey();
  $("j-take").replaceChildren(...right.map((name, c) => {
    const label = document.createElement("label");
    label.className = "check";
    const box = Object.assign(document.createElement("input"), { type: "checkbox", value: String(c) });
    const text = Object.assign(document.createElement("span"), { textContent: name, title: name });
    label.append(box, text);
    return label;
  }));
  takeAllButKeys();
  recount();
}

const keyRows = () => [...$("j-keys").children];
const joinKeys = () => keyRows().map((row) => [...row.querySelectorAll("select")].map((s) => Number(s.value)));
const takeBoxes = () => [...$("j-take").querySelectorAll("input")];

// Adds a pair of key columns: the next column that both files have, as that
// is the likely one.
function addKey() {
  const used = joinKeys();
  const l = Math.max(0, join.left.findIndex((name, c) => join.right.includes(name) && !used.some((k) => k[0] === c)));
  const r = Math.max(0, join.right.indexOf(join.left[l]));
  const row = document.createElement("div");
  row.className = "j-key";
  const select = (names, value, label) => {
    const s = document.createElement("select");
    s.setAttribute("aria-label", tr(label));
    s.append(...names.map((name, c) => new Option(name, String(c))));
    s.value = String(value);
    return s;
  };
  const drop = Object.assign(document.createElement("button"), { textContent: "\u00d7", title: tr("joinDropKey") });
  drop.setAttribute("aria-label", tr("joinDropKey"));
  drop.addEventListener("click", () => { row.remove(); joinChanged(); });
  row.append(select(join.left, l, "joinLeftKey"), "=", select(join.right, r, "joinRightKey"), drop);
  $("j-keys").append(row);
}

// The key is in this file already, so it is not added a second time.
function takeAllButKeys() {
  const keys = new Set(joinKeys().map(([, r]) => r));
  for (const box of takeBoxes()) box.checked = !keys.has(Number(box.value));
}

function paintJoin() {
  const j = join;
  if (!j) return;
  const rows = keyRows();
  rows.forEach((row) => { row.lastChild.style.visibility = rows.length > 1 ? "" : "hidden"; });
  const boxes = takeBoxes();
  $("j-all").checked = boxes.length > 0 && boxes.every((b) => b.checked);
  lockControls(joinDialog, joinDialog.querySelectorAll("select, input, button"), j.busy !== null);
  $("j-cancel").disabled = j.busy === "native";
  $("j-add-key").disabled ||= rows.length >= MAX_KEYS;
  const info = j.count && j.count.info;
  $("j-ok").disabled ||= !info || info.rows === 0 || info.too_many || info.too_wide;
}

function joinAskLoss(lossy) {
  join.lossy = lossy;
  $("j-ok").textContent = tr(lossy ? "saveAnyway" : "pickLocation");
}

function joinChanged() {
  if (!join.chosen) takeAllButKeys();
  recount();
}

// Rows of both sides that a count goes through.
const rowsToRead = (j, request) => Math.max(1, (request.view ? j.t.view.count : j.t.totalRows) + j.other.totalRows);

const joinRequest = (j) => ({
  other: j.other.id,
  spec: {
    keys: joinKeys(),
    take: takeBoxes().filter((b) => b.checked).map((b) => ({ col: Number(b.value), name: letterName(Number(b.value)) })),
    suffix: stemOf(j.other.path),
    inner: $("j-inner").value !== "", firstOnly: $("j-first").value !== "",
    matchCase: $("j-case").checked, ignoreZeros: $("j-zeros").checked, numbers: $("j-numbers").checked,
  },
  view: j.t.view !== null && $("j-view").checked,
  header: j.t.headerOn, otherHeader: j.other.headerOn,
});

// Counts the result again after a change. An older count is stopped by the
// backend and its answer is dropped.
async function recount() {
  const j = join;
  const ask = (j.ask = next());
  j.count = null;
  joinAskLoss(null);
  paintJoin();
  const request = joinRequest(j);
  if (request.spec.take.length === 0) {
    invoke("cancel_join_preview");
    jNote(tr("joinNoTake"), true);
    return;
  }
  const current = () => j === join && ask === j.ask;
  const total = rowsToRead(j, request);
  // Most counts are done before this shows anything.
  const timer = setInterval(async () => {
    const done = await invoke("join_progress").catch(() => 0);
    if (current() && !j.count) jNote(tr("joinCounting", { pct: Math.min(100, Math.floor((100 * done) / total)) }));
  }, 200);
  try {
    const info = await invoke("join_preview", { tab: j.t.id, request, ask });
    if (!current()) return;
    j.count = { request, info };
    describeJoin(info);
  } catch (e) {
    if (current()) jNote(errorText(e), true);
  } finally {
    clearInterval(timer);
    if (current()) paintJoin();
  }
}

function describeJoin(info) {
  if (info.too_wide) { jNote(tr("joinTooWide"), true); return; }
  const share = (100 * info.matched) / Math.max(1, info.left_rows);
  // Never "100%" or "0%" for almost all or almost none.
  const pct = info.matched === info.left_rows ? 100 : info.matched === 0 ? 0 : Math.min(99.9, Math.max(0.1, share)).toFixed(1);
  const parts = [tr("joinCount", {
    rows: rowsText(info.left_rows), matched: rowsText(info.matched), n: info.matched, pct, result: rowsText(info.rows), size: formatBytes(info.bytes),
  })];
  if (info.most > 1) parts.push(tr("joinMost", { rows: rowsText(info.most) }));
  if (info.extra_columns > 0) parts.push(tr("joinExtra", { columns: tr("columns", { n: info.extra_columns }) }));
  if (info.too_many) parts.push(tr("joinTooMany"));
  if (info.matched === 0) parts.splice(0, parts.length, nothingText());
  jNote(parts.join(" "), info.too_many || info.matched === 0);
}

// Says which settings could still make keys the same.
function nothingText() {
  const left = [["j-case", true, "matchCase"], ["j-zeros", false, "joinZeros"], ["j-numbers", false, "joinNumbers"]]
    .filter(([id, strict]) => $(id).checked === strict)
    .map(([, , key]) => `"${tr(key)}"`);
  return left.length > 0 ? tr("joinNothingTry", { options: left.join(", ") }) : tr("joinNothing");
}

const stemOf = (path) => baseName(path).replace(/\.(csv|tsv|txt)$/i, "");

async function joinToFile() {
  const j = join;
  if (!j || $("j-ok").disabled) return;
  const { request } = j.count;
  const files = [j.t, j.other];
  const mode = (busy) => { j.busy = busy; if (j === join) paintJoin(); };
  try {
    // Can take long on a network drive; closing the dialog gives up on it.
    mode("check");
    const before = await Promise.all(files.map(fileState));
    if (j !== join) return;
    if (before.includes("changed") && !j.changeAccepted) {
      if (!(await confirmDiscard(tr("saveChanged"), "saveAsIs")) || j !== join) return;
      j.changeAccepted = true;
    }
    const allowLossy = j.lossy !== null;
    mode("native");
    const path = allowLossy ? j.lossy : await pickJoinPath(j);
    if (!path || j !== join) return;
    joinAskLoss(null);
    mode("write");
    const info = await writeJoin(j, { request, path, allowLossy });
    const where = lossyPlace(j.t, info);
    if (!info.saved) {
      if (j !== join) return;
      joinAskLoss(path);
      jNote(tr("lossyAsk", { enc: j.t.enc === "EUC-KR" ? "CP949" : j.t.enc, where }), true);
      return;
    }
    j.busy = null;
    if (j === join) joinDialog.close();
    const done = { name: baseName(path), rows: rowsText(info.rows - offset(j.t)), secs: (info.ms / 1000).toFixed(2), where };
    showJoined(j.t, path, tr(info.lossy_rows > 0 ? "joinedLossy" : "joined", done), files.filter((_, i) => before[i] === "same"));
  } catch (e) {
    if (j !== join) return;
    const cancelled = String(e) === "cancelled";
    jNote(cancelled ? tr("saveCancelled") : errorText(e), !cancelled);
  } finally {
    mode(null);
  }
}

function pickJoinPath(j) {
  const { path, delimUsed } = j.t;
  const ext = { ",": "csv", "\t": "tsv" }[delimUsed] ?? "txt";
  const dir = path.slice(0, path.length - baseName(path).length);
  return invoke("pick_save_path", { dir, name: `${stemOf(path)}_${stemOf(j.other.path)}.${ext}`, allFiles: tr("allFiles") });
}

async function writeJoin(j, args) {
  const rows = Math.max(1, j.count.info.rows);
  const pct = (done, total) => ({ pct: Math.min(100, Math.floor((100 * done) / total)) });
  jNote(tr("saving"));
  const timer = setInterval(async () => {
    const [counted, written] = await Promise.all([invoke("join_progress"), invoke("save_progress", { tab: j.t.id })]).catch(() => [0, 0]);
    if (j !== join || j.busy !== "write") return;
    jNote(written > 0 ? tr("savingPct", pct(written, rows)) : tr("joinCounting", pct(counted, rowsToRead(j, args.request))));
  }, 150);
  try {
    return await invoke("join_save", { tab: j.t.id, ...args });
  } finally {
    clearInterval(timer);
  }
}

// Opens the result, which is written the way the left file is read, and says
// `message` there. `files` are those that had not changed before the save.
async function showJoined(from, path, message, files) {
  const t = blankTab();
  t.path = path;
  t.headerOn = from.headerOn;
  t.encoding = from.encoding;
  t.delim = from.delimUsed;
  t.delimText = DELIMITERS[t.delim] ? null : escapeDelimiter(t.delim);
  t.noticeOff = true;
  tabs.push(t);
  activate(t);
  await openPath(path, t);
  const { gen } = t;
  await loaded(t);
  if (gen !== t.gen || t.msgError) return;
  setMessage(message, false, t);
  const after = await Promise.all(files.map(fileState));
  if (after.includes("changed") && gen === t.gen) setMessage(tr("savedWhileChanged"), true, t);
}

function closeJoinDialog() {
  if (join.busy === "write") invoke("cancel_save", { tab: join.t.id }).catch(() => {});
  else if (join.busy !== "native") joinDialog.close();
}

$("btn-join").addEventListener("click", openJoinDialog);
$("j-ok").addEventListener("click", joinToFile);
$("j-cancel").addEventListener("click", closeJoinDialog);
joinDialog.addEventListener("cancel", (e) => { e.preventDefault(); closeJoinDialog(); });
joinDialog.addEventListener("close", () => {
  // The web view closes a dialog on a second Escape whatever the page says.
  if (join.busy === "write") invoke("cancel_save", { tab: join.t.id }).catch(() => {});
  join = null;
  invoke("cancel_join_preview");
});
$("j-file").addEventListener("change", () => {
  const v = $("j-file").value;
  if (v === "open") pickOther();
  else chooseFile(tabs.find((t) => String(t.id) === v));
});
$("j-add-key").addEventListener("click", () => { addKey(); joinChanged(); });
$("j-keys").addEventListener("change", joinChanged);
$("j-take").addEventListener("change", () => { join.chosen = true; recount(); });
$("j-all").addEventListener("change", () => {
  join.chosen = true;
  for (const box of takeBoxes()) box.checked = $("j-all").checked;
  recount();
});
for (const id of ["j-case", "j-zeros", "j-numbers", "j-inner", "j-first", "j-view"]) $(id).addEventListener("change", recount);
