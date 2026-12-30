"use strict";
// Notices when another program changes an open file. The rows were found when
// it was opened, so they no longer fit what is in it now.

// "same", "changed" or "gone".
const fileState = (t) => invoke("file_state", { tab: t.id }).catch(() => "same");

let recheck = 0; // timer of a check put off

// Asks to reopen the active tab's file if it has changed. Whoever says no is
// not asked again until the next save.
async function checkFile() {
  clearTimeout(recheck);
  const t = state;
  const { gen } = t;
  const here = () => t === state && gen === t.gen;
  // What is under way goes first.
  const busy = () => openDialog() || editing || undoing || t.applying;
  const later = () => { clearTimeout(recheck); recheck = setTimeout(checkFile, 500); };
  if (t.id === null || t.told === "changed") return;
  if (busy()) { later(); return; }
  const now = await fileState(t);
  await cellSaved; // text just typed into a cell counts as unsaved
  if (!here() || now === "same" || t.told === now) return;
  if (busy()) { later(); return; }
  t.told = now;
  if (now === "gone") { setMessage(tr("fileGone"), true, t); return; }
  const text = tr(t.edits.dirty ? "fileChangedUnsaved" : "fileChanged", { name: baseName(t.path) });
  const reopen = await confirmDiscard(text, "reopen");
  if (gen !== t.gen) return;
  if (!reopen) { setMessage(tr("fileChangedKept"), true, t); return; }
  for (const f of t.filters) f.col = ""; // the columns can be others now
  openPath(t.path, t);
}

listen("tauri://focus", checkFile);
