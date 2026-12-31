"use strict";

// The filter bar: one row of controls per condition. The conditions belong to
// the tab; the bar shows those of the active one.

const MAX_CONDITIONS = 5; // more would push the grid off a small window
const TEXT_OPS = ["contains", "regex"];

// What a new tab starts with.
const blankCondition = () => ({ col: "", op: "contains", value: "", matchCase: false });

// The conditions to apply, or null if none says anything. A text condition
// without a text is left out; comparing with an empty value finds empty cells.
function typedFilter(t) {
  const conditions = t.filters.filter((f) => !TEXT_OPS.includes(f.op) || f.value !== "").map((f) => ({ ...f }));
  if (conditions.length === 0) return null;
  return { conditions, any: t.filterAny && conditions.length > 1 };
}

// Whether the bar shows other conditions than those applied.
const isPending = (t) => t.totalRows > 0 && JSON.stringify(typedFilter(t)) !== JSON.stringify(t.applied);

function paintPending() {
  const pending = isPending(state);
  $("btn-apply").classList.toggle("pending", pending);
  $("btn-apply").title = tr(pending ? "filterPending" : "apply.tip");
  $("f-hint").textContent = tr(pending ? "filterPending" : "filter.hint");
  $("f-hint").classList.toggle("pending", pending);
}

// Same, as the backend takes it.
const filterRequest = (f) => ({
  any: f.any,
  conditions: f.conditions.map((c) => ({
    column: c.col === "" ? null : Number(c.col), op: c.op, value: c.value, match_case: c.matchCase,
  })),
});

const OP_SIGNS = { eq: "=", ne: "!=", gt: ">", ge: ">=", lt: "<", le: "<=" };
// Built when shown, so it follows a change of language.
const opLabel = (op) => OP_SIGNS[op] ?? tr(`op.${op}`);

// What to highlight for an applied filter, per condition. A comparison marks
// the whole cell, which is only right when every shown row meets it.
function filterMarks(filter) {
  return filter.conditions.map((f) => {
    let re = null;
    if (f.op === "contains") re = textPattern(f.value, f.matchCase);
    else if (f.op === "regex") re = regexPattern(f.value, f.matchCase);
    return {
      col: f.col === "" ? null : Number(f.col), op: f.op, value: f.value, re,
      whole: !TEXT_OPS.includes(f.op) && !filter.any,
    };
  });
}

const conditionRows = () => [...$("f-conds").children];

// Shows the tab's conditions. Rows are kept, so a focused control stays so.
function paintFilters() {
  const { filters } = state;
  const box = $("f-conds");
  while (box.children.length > filters.length) box.lastElementChild.remove();
  while (box.children.length < filters.length) {
    box.append($("f-row").content.cloneNode(true));
    applyStaticText(box.lastElementChild);
  }
  conditionRows().forEach((row, i) => {
    const f = filters[i];
    row.querySelector(".f-op").value = f.op;
    // Setting the same text again would move the cursor to its end.
    const value = row.querySelector(".f-value");
    if (value.value !== f.value) value.value = f.value;
    row.querySelector(".f-case").checked = f.matchCase;
    row.querySelector(".f-remove").hidden = filters.length === 1;
    paintCase(row, f);
  });
  $("filter-bar").classList.toggle("multi", filters.length > 1);
  $("f-any").hidden = filters.length === 1;
  $("f-any").value = state.filterAny ? "any" : "all";
  $("btn-add").disabled = filters.length >= MAX_CONDITIONS;
  // A control keeps the focus when the tab changes, without a focus event.
  const focused = conditionRows().indexOf(document.activeElement.closest(".f-row"));
  if (focused >= 0) state.filterCur = focused;
  refreshColumnSelect();
  paintPending();
}

// Case only matters where text is tested for being the same.
function paintCase(row, f) {
  row.querySelector(".f-case-label").hidden = !["contains", "regex", "eq", "ne"].includes(f.op);
}

// Fills the column lists, which follow the header row and the file.
function refreshColumnSelect() {
  conditionRows().forEach((row, i) => {
    const frag = document.createDocumentFragment();
    frag.append(new Option(tr("anyCell"), ""));
    for (let c = 0; c < state.widths.length; c++) frag.append(new Option(columnLabel(c), String(c)));
    const sel = row.querySelector(".f-col");
    sel.replaceChildren(frag);
    paintColumn(sel, state.filters[i]);
  });
}

function paintColumn(sel, f) {
  sel.value = f.col;
  if (sel.value !== f.col) sel.value = "";
}

function readCondition(row) {
  const f = {
    col: row.querySelector(".f-col").value,
    op: row.querySelector(".f-op").value,
    value: row.querySelector(".f-value").value,
    matchCase: row.querySelector(".f-case").checked,
  };
  state.filters[conditionRows().indexOf(row)] = f;
  paintCase(row, f);
  paintPending();
}

// Takes the conditions as shown. A column the file no longer has shows as
// any cell, and must be applied as that.
const readConditions = () => conditionRows().forEach(readCondition);

// Whether a header click may choose the column of the condition last used. One
// that is filled in keeps its column, as columns are also selected to sort,
// hide or copy them. A comparison is filled in
// once it has a column, as an empty value finds empty cells.
function takesColumn() {
  const f = state.filters[state.filterCur];
  return TEXT_OPS.includes(f.op) ? f.value === "" : f.col === "";
}

// Points the condition last used at column `c`.
function setFilterColumn(c) {
  const f = state.filters[state.filterCur];
  f.col = String(c);
  paintColumn(conditionRows()[state.filterCur].querySelector(".f-col"), f);
  paintPending();
}

const filterInput = () => conditionRows()[state.filterCur].querySelector(".f-value");

function addCondition() {
  if (state.filters.length >= MAX_CONDITIONS) return;
  state.filterCur = state.filters.push(blankCondition()) - 1;
  paintFilters();
  scheduleRender(); // the grid has another height now
  filterInput().focus();
}

function removeCondition(i) {
  state.filters.splice(i, 1);
  state.filterCur = Math.min(i, state.filters.length - 1);
  paintFilters();
  scheduleRender();
  filterInput().focus();
}

// Back to one condition without a value.
function resetFilters() {
  state.filters = [{ ...state.filters[0], op: "contains", value: "" }];
  state.filterAny = false;
  state.filterCur = 0;
  paintFilters();
}

const rowOf = (e) => e.target.closest(".f-row");
for (const type of ["input", "change"]) {
  $("f-conds").addEventListener(type, (e) => readCondition(rowOf(e)));
}
$("f-conds").addEventListener("focusin", (e) => { state.filterCur = conditionRows().indexOf(rowOf(e)); });
$("f-conds").addEventListener("click", (e) => {
  if (e.target.matches(".f-remove")) removeCondition(conditionRows().indexOf(rowOf(e)));
});
$("f-conds").addEventListener("keydown", (e) => {
  if (e.target.matches(".f-value, .f-case") && isEnter(e)) applyView("filter");
});
$("f-any").addEventListener("change", () => { state.filterAny = $("f-any").value === "any"; paintPending(); });
$("btn-add").addEventListener("click", addCondition);
