"use strict";

const $ = id => document.getElementById(id);
const roles = ["sales", "inventory", "procurement", "finance", "accounting"];
const names = {stock: "Stock transfer", invoice: "Invoice posting", supply: "Supply request"};
const icons = {
  sales: "M3 19h18M5 15l5-6 4 3 6-8m-6 0h6v6",
  inventory: "M12 2 3 7v10l9 5 9-5V7L12 2ZM3 7l9 5 9-5M12 12v10M8 5l9 5",
  procurement: "M3 4h3l3 12h10l2-8H7M10 20h1m6 0h1",
  finance: "M2 9l10-6 10 6H2Zm3 3v6m7-6v6m7-6v6M2 21h20",
  accounting: "M5 3h14v18H5zM9 7h6m-6 4h1m4 0h1m-6 5h1m4 0h1",
  arrow: "M4 12h16m-6-6 6 6-6 6"
};
const icon = name => `<svg aria-hidden="true" viewBox="0 0 24 24"><path d="${icons[name]}"/></svg>`;
const title = name => name[0].toUpperCase() + name.slice(1).toLowerCase();
const value = raw => raw === "MISSING" ? "No reply" : raw === "FAILED" ? "Failed" : title(raw.slice(2));
const open = task => ["MISMATCHED", "OVERDUE"].includes(task.status);
const pair = t => `<span class="pair">${title(t.requester)} ${icon("arrow")} ${title(t.executor)}</span>`;
const badge = t => `<span class="badge ${open(t) ? "open" : ""}">${{
  VALUE: "Mismatch", FAILED: "Failed", DEADLINE: "Overdue"
}[t.reason] || title(t.status)}</span>`;
let state, selection = "stock", busy = false;
const historyView = () => state.revision !== state.latest;

function cell(row, col) {
  const diagonal = row === col;
  const task = Object.values(state.contracts).find(t =>
    (row === t.requester && col === t.executor) || (row === t.executor && col === t.requester));
  if (!diagonal && !task) return '<span class="empty" aria-label="No contract">·</span>';
  const id = diagonal ? row : task.id;
  const expected = task && task.requester === row;
  const label = diagonal ? "Open tasks" : expected ? "Expected" : "Reported";
  const text = diagonal ? state.diagonals[row].rows.length : value(expected ? task.expected : task.reported);
  const css = diagonal ? "count" + (text ? "" : " zero") : open(task) ? "open" : "";
  const full = title(row) + (diagonal ? "" : " to " + title(col)) + ", " + label + " " + text;
  return `<button data-select="${id}" class="${css} ${id === selection ? "selected" : ""}"
    aria-pressed="${id === selection}" aria-label="${full}" title="${full}">${text}<small>${label}</small></button>`;
}

function card(t) {
  return `<button class="task ${t.id === selection ? "selected" : ""}" data-select="${t.id}">
    <span><strong>${names[t.id]}</strong>${pair(t)}</span>${badge(t)}</button>`;
}

function inspector() {
  const t = state.contracts[selection];
  if (!t) {
    const {rows, peers} = state.diagonals[selection];
    return `<div class="eyebrow">On the diagonal</div>
      <h2>${title(selection)}</h2><p>${rows.length} open · ${peers} affected ${peers === 1 ? "partner" : "partners"}</p>
      ${rows.map(card).join("") || "<p>This agent has no open tasks at this revision.</p>"}`;
  }
  const stock = t.id === "stock";
  const difference = Number(t.reported.slice(2)) - 100;
  const text = {
    stock: difference ? `Inventory reported ${Math.abs(difference)} units ${difference < 0 ? "below" : "above"} the request. Report 100 to clear this task for both agents.`
                      : "Both agents agree on 100 units. Enter a different count to reopen the task.",
    invoice: open(t) ? "Accounting could not post the invoice. Withdraw the request for human review. No funds will move."
                     : "Finance withdrew this request for human review. The invoice remains unposted.",
    supply: open(t) ? "Procurement missed the acknowledgement deadline. Send a late reply to clear the task for both agents."
                    : "Procurement sent a late acknowledgement. Both agents now agree."
  }[t.id];
  const action = stock ? "Update count" : t.id === "invoice" ? "Withdraw for review" : "Acknowledge supply";
  return `<div class="line"><span class="eyebrow">Contract inspector</span>${badge(t)}</div>
    <div><h2>${names[t.id]}</h2>${pair(t)}</div>
    <div class="comparison">
      <div class="line"><p>${title(t.requester)} expected</p><strong>${value(t.expected)}</strong></div>
      <div class="line"><p>${title(t.executor)} reported</p><strong class="${open(t) ? "open" : ""}">${value(t.reported)}</strong></div>
    </div><p class="detailtext">${text}</p>
    ${historyView() ? "<p>Read-only snapshot. Return to Live to make changes.</p>" :
       stock || open(t) ? `<form id="edit">
        ${stock ? '<label for="units">New inventory count</label>' : ""}
        <div class="editor">${stock ? `<input id="units" type="number" min="0" max="9999" step="1" value="${difference ? 100 : 98}" required>` : ""}
        <button class="primary">${action} ${icon("arrow")}</button></div></form>` : ""}`;
}

function render() {
  const tasks = Object.values(state.contracts);
  const short = matchMedia("(max-width:680px)").matches;
  $("summary").textContent = `5 agents  ·  3 contracts  ·  ${tasks.filter(open).length} open`;
  $("revision").textContent = "Revision " + state.revision;
  $("prev").disabled = state.revision <= state.start;
  $("next").disabled = $("live").disabled = !historyView();
  $("reset").disabled = historyView();
  $("matrix").innerHTML = `<thead><tr><th></th>${roles.map(name =>
    `<th scope="col" title="${title(name)}">${title(short ? name.slice(0, 3) : name)}</th>`).join("")}</tr></thead>
    <tbody>${roles.map(row => `<tr><th scope="row">${icon(row)}${title(row)}</th>
    ${roles.map(col => "<td>" + cell(row, col) + "</td>").join("")}</tr>`).join("")}</tbody>`;
  $("tasks").innerHTML = tasks.map(card).join("");
  $("detail").innerHTML = inspector();
  if ($("edit")) $("edit").onsubmit = event => {
    event.preventDefault();
    update({action: selection, value: $("units") ? $("units").valueAsNumber : null});
  };
}

function online(ok) {
  $("connection").textContent = ok ? "Local engine" : "Disconnected";
  $("connection").classList.toggle("connected", ok);
}

async function update(change, at, poll = false) {
  if (busy) return;
  if (poll && state) {
    try {
      const cursor = await fetch("/cursor");
      if (!cursor.ok) throw Error();
      const same = state.cursor === await cursor.json();
      if (busy || (same && $("connection").classList.contains("connected"))) return;
    } catch {
      if (busy) return;
    }
  }
  busy = true;
  try {
    const route = change ? "/change" : at ? "/state?at=" + at : "/state";
    let response = await fetch(route, change ? {
      method: "POST", headers: {"Content-Type": "application/json"},
      body: JSON.stringify({...change, cursor: state.cursor})
    } : {});
    let message = "";
    if (response.status === 409 || (response.status === 400 && at)) {
      message = "Another change was recorded. Review the latest values before editing.";
      response = await fetch("/state");
    } else if (poll && state && historyView()) {
      message = "The demo changed in another tab. Showing the latest revision.";
    }
    if (!response.ok) throw Error();
    state = await response.json();
    if (change?.action === "reset") selection = "stock";
    $("notice").textContent = message;
    online(true);
    render();
  } catch {
    online(false);
    $("notice").textContent = "Could not read the local database. Check the Studio process. Retrying…";
  } finally {
    busy = false;
  }
}

document.addEventListener("click", event => {
  const choice = event.target.closest("[data-select]");
  if (!choice || !state) return;
  selection = choice.dataset.select;
  render();
  if (matchMedia("(max-width:980px)").matches) $("detail").scrollIntoView({block:"nearest"});
});
$("prev").onclick = () => update(null, state.revision - 1);
$("next").onclick = () => update(null, state.revision + 1);
$("live").onclick = () => update();
$("reset").onclick = () => {
  if (confirm("Reset all five agents? This clears the demo history in every open tab.")) {
    update({action:"reset", value:null});
  }
};
matchMedia("(max-width:680px)").onchange = () => { if (state) render(); };
update();
setInterval(() => update(null, null, true), 1800);
