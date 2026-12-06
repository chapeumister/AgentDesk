const get = (id) => document.getElementById(id);
const title = get("title");
const description = get("description");
const indicator = get("indicator");
const buttons = [...document.querySelectorAll("button")];
const keyName = "agentdesk.support";
const fragment = location.hash.slice(1);
let token = /^[A-Za-z0-9_-]{43}$/.test(fragment) ? fragment : null;
try {
  if (token) sessionStorage.setItem(keyName, token);
  else token = sessionStorage.getItem(keyName);
} catch {}
if (fragment) history.replaceState(null, "", "/");

const phases = {
  idle: ["Receber suporte", "Gere um convite e envie a quem vai ajudar neste computador.", "Disponível", "start"],
  starting: ["Gerando convite", "Aguarde um instante.", "Preparando", "stop"],
  waiting: ["Compartilhe o convite", "Envie o convite a quem vai ajudar e mantenha esta janela aberta.", "Aguardando", "copy stop sharing"],
  requested: ["Pedido de diagnóstico", "A pessoa com o convite pode consultar informações sobre este computador. Você decide se permite.", "Aprovação pendente", "approve decline"],
  active: ["Diagnóstico em andamento", "Mantenha esta janela aberta. Você pode encerrar a sessão a qualquer momento.", "Sessão ativa", "stop"],
  ending: ["Encerrando sessão", "Aguarde um instante.", "Encerrando", ""],
  finished: ["Sessão encerrada", "Gere outro convite se precisar de mais ajuda.", "Disponível", "start"],
  relay_unavailable: ["Serviço de conexão indisponível", "Confira se a internet funciona. Se estiver usando um piloto temporário, confirme com quem vai ajudar se o pacote ainda está válido.", "Desconectado", "start"],
  invitation_expired: ["O convite expirou", "Gere um novo convite e envie para quem vai ajudar.", "Disponível", "start"],
  failed: ["Conexão interrompida", "Confira a conexão deste computador e gere um novo convite para tentar outra vez.", "Desconectado", "start"],
  unavailable: ["Painel fechado", "Abra o AgentDesk para continuar.", "Desconectado", ""],
};

let current = null;
let pending = false;
let selectable = false;
let polling = false;
let timer;

function render(view) {
  const phase = view?.phase ?? "unavailable";
  const last = current;
  current = view;
  if (last?.phase === phase && last?.id === view?.id && last?.invite === view?.invite) return;
  const [heading, detail, badge, visible] = phases[phase] ?? phases.unavailable;
  title.textContent = heading;
  description.textContent = detail;
  indicator.textContent = badge;
  indicator.dataset.active = String(phase === "active");
  for (const id of ["start", "copy", "approve", "decline", "stop", "sharing"]) {
    get(id).hidden = !visible.split(" ").includes(id);
  }
  get("modes").hidden = !(view?.internet && visible === "start");
  if (view?.internet && !selectable) {
    get("mode").value = "internet";
    selectable = true;
  }
  get("stop").textContent = phase === "active" ? "Encerrar sessão" : "Cancelar convite";
  get("stop").dataset.active = String(phase === "active");
  get("invite").value = view?.invite ? `AgentDesk\nEndereço ${view.endpoint}\nConvite ${view.invite}` : "";
  get("copy-status").textContent = "";
  get("error").hidden = true;
}

async function api(path, data, keepalive = false) {
  return fetch(`/api/${path}`, {
    method: data ? "POST" : "GET",
    headers: data ? { Authorization: `Bearer ${token}`, "Content-Type": "application/json" }
      : { Authorization: `Bearer ${token}` },
    body: data ? JSON.stringify(data) : undefined,
    keepalive,
    cache: "no-store",
    signal: keepalive ? undefined : AbortSignal.timeout(4000),
  });
}

async function refresh() {
  if (!token || polling) return;
  polling = true;
  try {
    const response = await api("state");
    render(response.ok ? await response.json() : null);
  } catch {
    render(null);
  } finally {
    polling = false;
  }
}

async function act(path, data) {
  if (pending) return;
  pending = true;
  buttons.forEach((button) => { button.disabled = true; });
  try {
    get("error").hidden = true;
    const response = await api(path, data);
    if ([204, 409].includes(response.status)) {
      await refresh();
    } else {
      const mode = data?.mode;
      get("error").textContent = mode === "local"
        ? "Confira se este computador está conectado à rede e tente de novo."
        : "Confira a conexão com a internet e tente de novo.";
      get("error").hidden = false;
    }
  } catch {
    get("error").textContent = "O painel perdeu a conexão. Abra o AgentDesk novamente.";
    get("error").hidden = false;
  } finally {
    pending = false;
    buttons.forEach((button) => { button.disabled = false; });
  }
}

get("start").addEventListener("click", () => act("start", { mode: current?.internet ? get("mode").value : "local" }));
get("approve").addEventListener("click", () => act("decision", { id: current?.id, approve: true }));
get("decline").addEventListener("click", () => act("decision", { id: current?.id, approve: false }));
get("stop").addEventListener("click", () => act("end", { id: current?.id }));
get("copy").addEventListener("click", async () => {
  const input = get("invite");
  try {
    await navigator.clipboard.writeText(input.value);
    get("copy-status").textContent = "Copiado. Cole na conversa com quem vai ajudar.";
  } catch {
    input.focus();
    input.select();
    get("copy-status").textContent = "Pressione Ctrl+C para copiar o convite.";
  }
});

if (token) {
  void refresh();
  timer = setInterval(() => { if (!pending) void refresh(); }, 800);
} else {
  render(null);
}

window.addEventListener("pagehide", () => {
  clearInterval(timer);
  if (token && ["starting", "waiting", "requested", "active", "ending"].includes(current?.phase)) {
    void api("end", { id: current.id }, true).catch(() => {});
  }
});
