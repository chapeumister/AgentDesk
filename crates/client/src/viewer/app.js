"use strict";

const connection = document.querySelector("#connection");
const selectedPanel = document.querySelector(".selected");
const title = document.querySelector("#machine-title");
const state = document.querySelector("#machine-state");
const machines = document.querySelector("#machines");
const events = document.querySelector("#events");
const eventEmpty = document.querySelector("#event-empty");
const diagnostic = document.querySelector("#diagnostic");
const diagnosticEmpty = document.querySelector("#diagnostic-empty");
const preview = document.querySelector("#window-preview");
const previewImage = document.querySelector("#preview-image");

const time = new Intl.DateTimeFormat("pt-BR", { hour: "2-digit", minute: "2-digit", second: "2-digit" });
const descriptions = {
  connect: ["Sessão autorizada", "Sessão recusada ou indisponível"],
  probe: ["Diagnóstico recebido", "Diagnóstico indisponível"],
  window_tree: ["Estrutura da janela recebida", "Estrutura não compartilhada"],
  window_preview: ["Prévia da janela recebida", "Prévia não compartilhada"],
  disconnect: ["Sessão encerrada", "Sessão indisponível para encerrar"],
};

let selected = null;
let lastPayload = "";
let snapshot = { machines: [], events: [] };
let fresh = false;

function status(text, unavailable = false) {
  if (connection.textContent !== text) connection.textContent = text;
  connection.toggleAttribute("data-unavailable", unavailable);
}

function render() {
  const active = new Set(snapshot.machines.map(({ machine }) => machine));
  const labels = new Set([...active, ...snapshot.events.map(({ machine }) => machine)]);
  if (!labels.has(selected)) selected = labels.values().next().value ?? null;

  title.textContent = selected ?? "Sessões";
  selectedPanel.toggleAttribute("data-active", fresh && active.has(selected));
  state.textContent = selected
    ? (!fresh ? "Último estado recebido" : (active.has(selected) ? "Sessão ativa" : "Sessão encerrada"))
    : "Nenhuma sessão conectada";

  const focus = document.activeElement?.dataset.machine;
  let focusAfterRender;
  machines.replaceChildren();
  for (const label of labels) {
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = label;
    button.dataset.machine = label;
    button.setAttribute("aria-pressed", String(label === selected));
    button.addEventListener("click", () => {
      selected = label;
      render();
    });
    machines.append(button);
    if (focus === label) focusAfterRender = button;
  }
  focusAfterRender?.focus();

  const activity = snapshot.events.filter(({ machine }) => machine === selected);
  events.replaceChildren();
  eventEmpty.hidden = activity.length > 0;
  for (const entry of activity) {
    const label = descriptions[entry.action]?.[entry.ok ? 0 : 1];
    if (!label) continue;
    const item = document.createElement("li");
    item.className = "event";
    item.toggleAttribute("data-failed", !entry.ok);
    const clock = document.createElement("time");
    const date = new Date(entry.time);
    if (Number.isFinite(date.valueOf()) && entry.time > 0) {
      clock.dateTime = date.toISOString();
      clock.textContent = time.format(date);
    }
    const text = document.createElement("span");
    text.textContent = label;
    item.append(clock, text);
    events.append(item);
  }

  const card = activity.find(({ card }) => typeof card === "string")?.card;
  diagnostic.textContent = card ?? "";
  diagnostic.hidden = !card;
  diagnosticEmpty.hidden = !!card;
  const latestImage = fresh && active.has(selected)
    ? activity.find(({ preview_jpeg }) => typeof preview_jpeg === "string")?.preview_jpeg
    : null;
  const validImage = typeof latestImage === "string" && latestImage.length <= 13336 && /^[A-Za-z0-9+/]+={0,2}$/.test(latestImage);
  preview.hidden = !validImage;
  if (validImage) previewImage.src = "data:image/jpeg;base64," + latestImage;
  else previewImage.removeAttribute("src");
}

const accessKey = "agentdesk.viewer";
let generation = 0;
let timer;

async function refresh(token, ticket) {
  try {
    const response = await fetch("/api/state", {
      headers: { Authorization: "Bearer " + token },
      cache: "no-store",
      signal: AbortSignal.timeout(4000),
    });
    if (ticket !== generation) return;
    if (response.status === 401) {
      try { sessionStorage.removeItem(accessKey); } catch {}
      snapshot = { machines: [], events: [] };
      fresh = false;
      render();
      status("Abra o endereço do visualizador exibido pelo cliente AgentDesk.", true);
      return;
    }
    if (!response.ok) throw new Error("Viewer status is unavailable");
    const data = await response.json();
    if (ticket !== generation) return;
    const serialized = JSON.stringify(data);
    const wasFresh = fresh;
    fresh = true;
    if (serialized !== lastPayload || !wasFresh) {
      snapshot = data;
      lastPayload = serialized;
      render();
    }
    status("Visualizador conectado");
  } catch {
    if (ticket !== generation) return;
    if (fresh) {
      fresh = false;
      render();
    }
    status("Conexão com o cliente interrompida", true);
  }
  timer = setTimeout(() => refresh(token, ticket), 2000);
}

function connect() {
  clearTimeout(timer);
  const ticket = ++generation;
  const fragment = location.hash.slice(1);
  let token = /^[A-Za-z0-9_-]{43}$/.test(fragment) ? fragment : null;
  try {
    if (token) sessionStorage.setItem(accessKey, token);
    else token = sessionStorage.getItem(accessKey);
  } catch {
    // The current address works even when the browser blocks session storage.
  }
  if (token && fragment) history.replaceState(null, "", "/");
  if (token) {
    void refresh(token, ticket);
  } else {
    status("Abra o endereço do visualizador exibido pelo cliente AgentDesk.", true);
    state.textContent = "Visualizador sem sessão";
  }
}

window.addEventListener("hashchange", connect);
connect();
