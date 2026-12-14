"use strict";

const byId = id => document.getElementById(id);
const roles = ["Sales", "Inventory", "Procurement", "Finance", "Accounting"];
const examples = {
  stock: {
    title: "Stock transfer", from: "Sales", to: "Inventory",
    expected: "100", reported: "98", corrected: "100",
    before: "Inventory is two units short. A recount confirms all 100 units. Update the report and watch both diagonal counts.",
    after: "Both agents now agree. The stock task cleared from both lists.",
    action: "Correct to 100"
  },
  invoice: {
    title: "Invoice posting", from: "Finance", to: "Accounting",
    expected: "Posted", reported: "Failed", corrected: "Failed",
    before: "Accounting could not post the invoice. Withdraw the request and leave the decision to a person.",
    after: "Finance withdrew this request. The failure stays on record. The invoice is still unposted.",
    action: "Withdraw for review"
  },
  supply: {
    title: "Supply request", from: "Inventory", to: "Procurement",
    expected: "Ack", reported: "No reply", corrected: "Ack",
    before: "The deadline passed without an acknowledgement. Procurement can still send a late reply.",
    after: "Procurement acknowledged the request. This task has cleared from both lists.",
    action: "Send acknowledgement"
  }
};
const tasks = Object.keys(examples);
const changes = [];
const arrow = '<svg aria-hidden="true"><use href="#arrow"/></svg>';
let selected = "stock";

function involves(id, agent) {
  const item = examples[id];
  return item.from === agent || item.to === agent;
}

function openTasks(agent) {
  return tasks.filter(id => involves(id, agent) && !changes.includes(id));
}

function cell(row, column) {
  const count = row === column;
  const id = count ? row : tasks.find(key => involves(key, row) && involves(key, column));
  if (!id) return '<td aria-label="No task">·</td>';
  const item = examples[id];
  const closed = changes.includes(id);
  const css = count ? "count" : closed ? "closed" : "open";
  const label = count ? "Open tasks" : row === item.from ? "Expected" : "Reported";
  const value = count ? openTasks(row).length : row === item.from ? item.expected :
    closed ? item.corrected : item.reported;
  const name = count ? row : row + " to " + column;
  return `<td><button class="${css}" data-cell="${id}" aria-pressed="${selected === id}"
    aria-label="${name}, ${label} ${value}">${value}<small>${label}</small></button></td>`;
}

function render() {
  byId("summary").textContent = (tasks.length - changes.length) + " open · " + roles.length + " agents";
  byId("undo").disabled = changes.length === 0;
  byId("matrix").innerHTML = `<thead><tr><th></th>${roles.map(role =>
    `<th scope="col"><span class="long">${role}</span><abbr class="short" title="${role}">${role.slice(0, 3)}</abbr></th>`
  ).join("")}</tr></thead><tbody>${roles.map(role =>
    `<tr><th scope="row">${role}</th>${roles.map(col => cell(role, col)).join("")}</tr>`
  ).join("")}</tbody>`;
  document.querySelectorAll("[data-example]").forEach(button =>
    button.setAttribute("aria-pressed", String(button.dataset.example === selected)));
  const item = examples[selected];
  const detail = byId("detail");
  const apply = byId("apply");
  apply.hidden = !item;
  if (!item) {
    const ids = openTasks(selected);
    detail.innerHTML = `<h3>${selected}</h3>
      <p>${ids.length ? "Select an open task to inspect both statements." : "This agent has no open tasks."}</p>
      ${ids.map(id => `<button data-example="${id}">${examples[id].title} ${arrow}</button>`).join("")}`;
    return;
  }
  const done = changes.includes(selected);
  detail.innerHTML = `<h3>${item.title}</h3>
    <div class="pair">${item.from} ${arrow} ${item.to}</div>
    <div class="row"><span>Expected</span><b>${item.expected}</b></div>
    <div class="row"><span>Reported</span><b class="${done ? "" : "open"}">${done ? item.corrected : item.reported}</b></div>
    <p>${done ? item.after : item.before}</p>`;
  apply.innerHTML = (done ? (changes.length === tasks.length ? "Replay demo" : "Next open task") : item.action) + arrow;
}

function reset() {
  changes.length = 0;
  selected = "stock";
  render();
}

byId("apply").onclick = () => {
  if (!changes.includes(selected)) changes.push(selected);
  else if (changes.length === tasks.length) return reset();
  else selected = tasks.find(id => !changes.includes(id));
  render();
};
byId("undo").onclick = () => {
  selected = changes.pop();
  render();
};
byId("restart").onclick = reset;

document.addEventListener("click", event => {
  const button = event.target.closest("[data-cell], [data-example], [data-try]");
  if (!button) return;
  const {cell, example, try: start} = button.dataset;
  if (start) changes.length = 0;
  const index = cell ? button.closest("td").cellIndex : 0;
  const row = cell ? button.closest("tr").rowIndex : 0;
  selected = cell || example || start;
  render();
  if (cell) byId("matrix").rows[row].cells[index].querySelector("button").focus({preventScroll: true});
  if (example && !button.isConnected) byId("apply").focus({preventScroll: true});
});

const toggle = byId("toggle");
function menu(open) {
  toggle.setAttribute("aria-expanded", String(open));
  byId("nav").classList.toggle("visible", open);
}
toggle.onclick = () => menu(!byId("nav").classList.contains("visible"));
byId("nav").onclick = () => menu(false);
document.addEventListener("keydown", event => {
  if (event.key === "Escape" && byId("nav").classList.contains("visible")) {
    menu(false);
    toggle.focus();
  }
});

const command = byId("command");
const commands = {linux: command.textContent, windows: "python -B drivers/erp.py --server bin/diagonal-server.exe"};
const feedback = byId("copy").querySelector("span");
const platforms = document.querySelectorAll("[data-os]");
platforms.forEach(button => {
  button.onclick = () => {
    command.textContent = commands[button.dataset.os];
    platforms.forEach(tab => tab.setAttribute("aria-pressed", String(tab === button)));
    feedback.textContent = "Copy";
  };
});
byId("copy").onclick = async () => {
  try {
    await navigator.clipboard.writeText(command.textContent);
    feedback.textContent = "Copied";
  } catch {
    const range = document.createRange();
    range.selectNodeContents(command);
    const selection = window.getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    feedback.textContent = "Use Ctrl/Cmd+C";
  }
};
render();
