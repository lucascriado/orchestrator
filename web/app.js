const $ = (s, el = document) => el.querySelector(s);
/** Cria elementos sem innerHTML: textos de agentes nunca viram HTML. */
function h(tag, props = {}, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (v == null || v === false) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "class") el.className = v;
    else if (k in el && k !== "list") el[k] = v;
    else el.setAttribute(k, v === true ? "" : v);
  }
  el.append(...kids.flat().filter((k) => k != null && k !== false));
  return el;
}

const STATUS = {
  queued: "na fila", running: "rodando", done: "pronta", attention: "precisa de você", failed: "falhou", cancelled: "parada",
};
const MODES = {
  padrao: "padrão: executa e revisa", rapido: "rápido: só executa", completo: "completo: planeja, executa e revisa",
  gestor: "gestor: ele decide quem participa",
};
const ROLES = { manage: "coordena", plan: "planeja", execute: "executa", review: "revisa" };
const PROVIDERS = { claude: "Claude Code", opencode: "OpenCode" };
const active = (t) => t.status === "queued" || t.status === "running";

let S = { tasks: [], projects: [], agents: [], settings: {} };
let view = null; // { update?(), term?(event), resync?(), close?() }

let toastTimer;
function toast(msg) {
  const el = $("#toast");
  el.textContent = msg;
  el.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (el.hidden = true), 6000);
}

async function api(method, path, body) {
  let res;
  try {
    res = await fetch("/api" + path, {
      method,
      headers: body ? { "content-type": "application/json" } : {},
      body: body && JSON.stringify(body),
    });
  } catch {
    throw new Error("o servidor não respondeu; o orchestrator está aberto?");
  }
  if (!res.ok) {
    const text = await res.text();
    let msg = text;
    try { msg = JSON.parse(text).error; } catch {}
    throw Object.assign(new Error(msg || `erro ${res.status}`), { status: res.status });
  }
  return res;
}
/** Roda uma ação de botão: trava o botão e mostra o erro, se houver. */
const act = (fn) => async (e) => {
  const b = e?.currentTarget;
  if (b) b.disabled = true;
  try { await fn(e); } catch (err) { toast(err.message); }
  if (b) b.disabled = false;
};

/* ── terminais ── */
const THEME = {
  background: "#0c0c0c", foreground: "#dbdbdb", cursor: "#dbdbdb", selectionBackground: "#4b4b4b",
  red: "#ff6b5e", green: "#4cc38a", yellow: "#e5a84b", blue: "#4f8bff",
};
function terminal(outer, opts = {}) {
  // O ajuste de colunas ignora o padding do elemento, então ele fica no de fora.
  const host = h("div", { class: "fit" });
  outer.append(host);
  const term = new Terminal({
    fontFamily: "OpenMono, ui-monospace, Menlo, Consolas, monospace", fontSize: 13, lineHeight: 1.25,
    theme: THEME, scrollback: 10000, convertEol: true, disableStdin: true, ...opts,
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(host);
  const ro = new ResizeObserver(() => { if (host.clientWidth && host.clientHeight) fit.fit(); });
  ro.observe(host);
  fit.fit();
  return { term, close() { ro.disconnect(); term.dispose(); } };
}

/* ── campo com @menção ── */
function mentionBox(attrs, onSubmit) {
  const box = h("div", { class: "suggest", hidden: true });
  const ta = h("textarea", attrs);
  let items = [], idx = 0;
  const token = () => /(^|[^\p{L}\p{N}_-])@([\p{L}\p{N}_-]*)$/u.exec(ta.value.slice(0, ta.selectionStart));
  const pick = (a) => {
    const at = ta.selectionStart - token()[2].length;
    ta.setRangeText(a.id + " ", at, ta.selectionStart, "end");
    ta.focus();
    refresh();
    ta.dispatchEvent(new Event("input"));
  };
  function refresh() {
    const m = token();
    items = m ? S.agents.filter((a) => a.id.startsWith(m[2].toLowerCase()) && a.id !== m[2].toLowerCase()) : [];
    idx = Math.min(idx, Math.max(0, items.length - 1));
    box.hidden = !items.length;
    box.replaceChildren(...items.map((a, i) =>
      h("button", { type: "button", class: i === idx ? "on" : "", onmousedown: (e) => { e.preventDefault(); pick(a); } },
        "@" + a.id, h("span", { class: "weak" }, ROLES[a.role]))));
  }
  ta.addEventListener("input", refresh);
  ta.addEventListener("click", refresh);
  ta.addEventListener("blur", () => (box.hidden = true));
  ta.addEventListener("keydown", (e) => {
    if (e.isComposing) return;
    if (!box.hidden) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        idx = (idx + (e.key === "ArrowDown" ? 1 : items.length - 1)) % items.length;
        return refresh();
      }
      if (e.key === "Tab" || e.key === "Enter") { e.preventDefault(); return pick(items[idx]); }
      if (e.key === "Escape") return void (box.hidden = true);
    }
    if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); onSubmit(); }
  });
  return { ta, box };
}

/* ── início ── */
function home() {
  if (!S.projects.length) {
    return h("div", { class: "page" },
      h("h1", {}, "Escolha um projeto"),
      h("p", {}, "Os agentes trabalham dentro da pasta que você escolher."),
      h("button", { class: "primary", onclick: () => pickFolder(() => route()) }, "Escolher pasta"));
  }
  const submit = act(async () => {
    const t = await (await api("POST", "/tasks", { text: ta.value, project_id: project.value, mode: mode.value })).json();
    localStorage.project = project.value;
    localStorage.mode = mode.value;
    location.hash = "#/t/" + t.id;
  });
  const { ta, box } = mentionBox({ rows: 5, placeholder: "O que precisa ser feito? Use @ para escolher os agentes.", "aria-label": "Nova tarefa" }, submit);
  const project = h("select", { "aria-label": "Pasta de trabalho" });
  const where = h("p", { class: "weak small", style: "margin:8px 0 0;overflow-wrap:anywhere" });
  const showPath = () => (where.textContent = "Trabalha em " + (S.projects.find((p) => p.id === project.value)?.path ?? ""));
  const fill = (id) => {
    project.replaceChildren(...S.projects.map((p) => h("option", { value: p.id, title: p.path }, p.name)));
    if (S.projects.some((p) => p.id === id)) project.value = id;
    showPath();
  };
  project.addEventListener("change", showPath);
  const mode = h("select", { "aria-label": "Fluxo" }, Object.entries(MODES).map(([k, v]) => h("option", { value: k }, v)));
  fill(localStorage.project);
  if (MODES[localStorage.mode]) mode.value = localStorage.mode;
  setTimeout(() => ta.focus());
  return h("div", { class: "page" },
    h("h1", {}, "Nova tarefa"),
    h("div", { class: "composer" }, ta, box,
      h("div", { class: "row" }, project, h("button", { onclick: () => pickFolder((p) => fill(p.id)) }, "Escolher pasta"), mode, h("span", { class: "grow" }),
        h("button", { class: "primary", onclick: submit }, "Executar")), where),
    h("h2", {}, "Agentes"),
    h("div", { class: "list" }, S.agents.map((a) =>
      h("div", { class: "item" }, h("div", { class: "row" }, h("b", {}, "@" + a.id), h("span", {}, ROLES[a.role]),
        h("span", { class: "grow" }), h("span", { class: "weak small" }, a.model))))),
    h("p", { class: "weak small", style: "margin-top:16px" },
      "Sem menção, o executor é escolhido pelas palavras-chave de cada agente."));
}

/** Navega pelas pastas do computador e devolve o projeto escolhido. */
function pickFolder(done) {
  let at = "";
  const path = h("input", { "aria-label": "Caminho da pasta", spellcheck: false });
  const drives = h("div", { class: "row" });
  const list = h("div", { class: "folders" });
  const error = h("p", { class: "s-failed small", role: "alert", hidden: true });
  const fail = (msg) => { error.textContent = msg ?? ""; error.hidden = !msg; };
  let last = 0;
  async function open(to) {
    const n = ++last;
    try {
      const r = await (await api("GET", "/folders?path=" + encodeURIComponent(to))).json();
      if (n !== last) return false;
      at = r.path;
      path.value = r.path;
      fail();
      drives.replaceChildren(...(r.drives.length > 1 ? r.drives.map((d) => h("button", { onclick: () => open(d) }, d)) : []));
      list.replaceChildren(
        ...(r.parent ? [h("button", { onclick: () => open(r.parent) }, "↑ voltar")] : []),
        ...r.folders.map((f) => h("button", { onclick: () => open(f.path) }, h("span", {}, f.name), f.git && h("span", { class: "weak" }, "git"))),
        ...(r.folders.length ? [] : [h("p", { class: "weak" }, "Não há pastas aqui dentro.")]));
      list.scrollTop = 0;
      localStorage.folder = r.path;
      return true;
    } catch (e) {
      if (n === last) fail(e.message);
      return false;
    }
  }
  const use = async (e) => {
    const b = e.currentTarget;
    b.disabled = true;
    try {
      // O caminho digitado vale mesmo sem Enter.
      if (path.value.trim() !== at && !(await open(path.value))) return;
      let res;
      try {
        res = await api("POST", "/projects", { path: at });
      } catch (err) {
        if (err.status !== 409) throw err;
        if (!confirm("Esta pasta ainda não usa git, que mostra o que cada tarefa mudou. Criar um repositório nela?")) return;
        res = await api("POST", "/projects", { path: at, init: true });
      }
      const project = await res.json();
      localStorage.project = project.id;
      await load();
      dialog.close();
      done(project);
    } catch (err) {
      fail(err.message);
    } finally {
      b.disabled = false;
    }
  };
  path.addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); open(path.value); } });
  const dialog = h("dialog", { "aria-label": "Escolher pasta", onclose: () => dialog.remove() },
    h("h2", {}, "Escolher pasta"), path, drives, list, error,
    h("div", { class: "row" }, h("span", { class: "grow" }),
      h("button", { class: "plain", onclick: () => dialog.close() }, "Cancelar"),
      h("button", { class: "primary", onclick: use }, "Usar esta pasta")));
  document.body.append(dialog);
  dialog.showModal();
  open(localStorage.folder ?? "").then((ok) => ok || open(""));
}

/* ── tarefa ── */
const secs = (s) => {
  const n = Math.round(((s.ended ?? Date.now()) - s.started) / 1000);
  return n < 60 ? `${n}s` : `${Math.floor(n / 60)}m${String(n % 60).padStart(2, "0")}s`;
};
const kilo = (n) => (n < 1000 ? String(n) : (n / 1000).toFixed(1).replace(".", ",") + "k");

function taskView(id) {
  const get = () => S.tasks.find((t) => t.id === id);
  if (!get()) return h("div", { class: "page" }, h("h1", {}, "Tarefa não encontrada"), h("p", {}, h("a", { href: "#/" }, "Criar uma nova")));
  const main = $("#main");
  main.className = "task";
  const head = h("div", { class: "thead" });
  const body = h("div", { class: "panes" });
  const diffEl = h("pre", { class: "diff", hidden: true });
  const panes = new Map();
  let showDiff = false;

  const send = act(async () => {
    await api("POST", `/tasks/${id}/message`, { text: ta.value });
    ta.value = "";
    if (showDiff) toggleDiff();
  });
  const { ta, box } = mentionBox({ "aria-label": "Mensagem" }, () => !btn.disabled && send());
  const btn = h("button", { class: "primary", onclick: send }, "Enviar");
  const reply = h("div", { class: "reply composer" }, box, h("div", { class: "row" }, h("div", { class: "grow" }, ta), btn));

  async function loadDiff() {
    let text;
    try { text = await (await api("GET", `/tasks/${id}/diff`)).text(); } catch (e) { text = ""; toast(e.message); }
    if (!text.trim()) return diffEl.replaceChildren(h("span", { class: "weak" }, "Nenhuma mudança."));
    diffEl.replaceChildren(...text.trimEnd().split("\n").map((l) => {
      const c = l.startsWith("diff --git") ? "f" : l.startsWith("@@") ? "h"
        : /^(\+\+\+|---|index )/.test(l) ? "weak" : l[0] === "+" ? "a" : l[0] === "-" ? "d" : "";
      return h("span", { class: c }, l || " ");
    }));
  }
  function toggleDiff() {
    showDiff = !showDiff;
    diffEl.hidden = !showDiff;
    body.hidden = showDiff;
    if (showDiff) loadDiff();
    update();
  }

  async function loadPane(p) {
    p.queue = [];
    try {
      const buf = new Uint8Array(await (await api("GET", `/tasks/${id}/log/${encodeURIComponent(p.agent)}`)).arrayBuffer());
      p.term.reset();
      p.term.write(buf);
      p.end = buf.length;
    } catch (e) { toast(e.message); }
    const q = p.queue;
    p.queue = null;
    q.forEach((e) => write(p, e));
  }
  const write = (p, e) => {
    if (p.queue) return p.queue.push(e);
    if (e.end > p.end) { p.term.write(e.data); p.end = e.end; }
  };
  function pane(agent) {
    const info = h("span");
    const host = h("div", { class: "term" });
    const el = h("section", { class: "pane", "aria-label": "Terminal de @" + agent },
      h("div", { class: "bar" }, h("b", {}, "@" + agent), info), host);
    if (!panes.size) body.replaceChildren();
    body.append(el);
    const t = terminal(host);
    const p = { agent, el, info, term: t.term, close: t.close, end: 0, queue: null };
    panes.set(agent, p);
    loadPane(p);
  }

  function update() {
    const t = get();
    if (!t) return void (location.hash = "#/");
    const project = S.projects.find((p) => p.id === t.project_id);
    for (const s of t.steps) if (!panes.has(s.agent)) pane(s.agent);
    body.classList.toggle("two", panes.size > 1);
    if (!panes.size) {
      body.replaceChildren(h("div", { class: "empty" }, t.status === "queued" ? "Esperando a outra tarefa deste projeto terminar." : "Nenhum agente rodou."));
    }
    for (const p of panes.values()) {
      const mine = t.steps.filter((s) => s.agent === p.agent);
      const last = mine.at(-1);
      p.el.classList.toggle("live", last.status === "running");
      const tok = mine.reduce((a, s) => [a[0] + s.tokens.input, a[1] + s.tokens.output], [0, 0]);
      const model = S.agents.find((a) => a.id === p.agent)?.model ?? "";
      p.info.textContent = [model, tok[1] ? `${kilo(tok[0])} ↑ ${kilo(tok[1])} ↓` : "", secs(last)].filter(Boolean).join(" · ");
    }
    const trail = t.steps.flatMap((s, i) => [i ? h("i", {}, "→") : null,
      h("span", { class: "s-" + s.status, title: STATUS[s.status] }, `@${s.agent} ${secs(s)}`)]);
    head.replaceChildren(
      h("div", { class: "title" }, t.text),
      h("div", { class: "row" },
        h("b", { class: "s-" + t.status }, STATUS[t.status]),
        h("div", { class: "trail grow" }, trail),
        project && h("span", { class: "weak", title: project.path }, project.name),
        h("button", { onclick: toggleDiff }, showDiff ? "Ver terminais" : "Ver mudanças"),
        active(t) && h("button", { onclick: act(() => api("POST", `/tasks/${id}/cancel`)) }, "Parar"),
        ["failed", "cancelled"].includes(t.status) && h("button", { onclick: act(() => api("POST", `/tasks/${id}/retry`)) }, "Tentar de novo"),
        !active(t) && h("button", { class: "plain", onclick: act(async () => {
          if (confirm("Apagar a tarefa e o histórico dela? Os arquivos do projeto não mudam.")) await api("DELETE", `/tasks/${id}`);
        }) }, "Apagar")),
      t.reason && h("div", { class: "note", style: t.status === "failed" ? "border-color:var(--bad)" : t.status === "done" ? "border-color:var(--ok)" : "" }, t.reason));
    btn.disabled = active(t);
    ta.disabled = active(t);
    ta.placeholder = active(t) ? "Aguarde ou pare a tarefa para responder." : "Continue a tarefa. Sem @, vai para o último executor.";
  }

  main.replaceChildren(head, body, diffEl, reply);
  update();
  let was = get().status;
  const clock = setInterval(() => get()?.status === "running" && update(), 1000);
  view = {
    update() {
      update();
      const now = get()?.status;
      if (showDiff && now !== was) loadDiff();
      was = now;
    },
    term: (e) => e.task === id && panes.has(e.agent) && write(panes.get(e.agent), e),
    resync: () => panes.forEach(loadPane),
    close() { clearInterval(clock); panes.forEach((p) => p.close()); },
  };
}

/* ── agentes ── */
const field = (label, input, cls = "") => h("label", { class: cls }, label, input);
const options = (map, value) => {
  const s = h("select", {}, Object.entries(map).map(([k, v]) => h("option", { value: k }, v)));
  s.value = value;
  return s;
};
/** Modelos do Zen sem "-free" são cobrados por uso, fora da assinatura Go. */
const paid = (a) => a.provider === "opencode" && a.model && !a.model.startsWith("opencode-go/") && !/-free$/.test(a.model);

const CLAUDE_MODELS = {
  "claude-opus-5-6": "Opus 5.6", "claude-sonnet-5-6": "Sonnet 5.6", "claude-haiku-5-5": "Haiku 5.5", "claude-fable-5-2": "Fable 5.2",
};
const START = {
  claude: { model: "claude-opus-5-6", effort: "medium" },
  opencode: { model: "opencode-go/deepseek-v4.1-flash", effort: "" },
};
const EFFORTS = { claude: ["low", "medium", "high", "xhigh", "max"], opencode: ["minimal", "low", "medium", "high", "max"] };
let opencodeModels = null; // null = ainda não consultado

/** Lista de modelos da CLI do agente; "outro" abre um campo livre. */
function modelPicker(a, changed) {
  const OTHER = "\0outro";
  const sel = h("select");
  const free = h("input", { spellcheck: false, "aria-label": "Identificador do modelo", placeholder: a.provider === "claude" ? "claude-…" : "provedor/modelo", hidden: true });
  const opt = (value, label) => h("option", { value }, label);
  const group = (label, items) => items.length && h("optgroup", { label }, items);
  function fill() {
    let groups, known;
    if (a.provider === "claude") {
      known = Object.keys(CLAUDE_MODELS);
      groups = Object.entries(CLAUDE_MODELS).map(([v, l]) => opt(v, l));
    } else {
      known = opencodeModels ?? [];
      const go = known.filter((m) => m.startsWith("opencode-go/"));
      const gratis = known.filter((m) => !go.includes(m) && m.endsWith("-free"));
      const rest = known.filter((m) => !go.includes(m) && !gratis.includes(m));
      const short = (m) => opt(m, m.slice(m.indexOf("/") + 1));
      groups = [group("Assinatura Go", go.map(short)), group("Gratuitos", gratis.map(short)),
        group("Podem cobrar por uso", rest.map((m) => opt(m, m)))];
    }
    const current = a.model && !known.includes(a.model)
      && opt(a.model, a.model + (a.provider === "opencode" && opencodeModels?.length ? " (não aparece na sua conta)" : ""));
    sel.replaceChildren(...[current, ...groups, opt(OTHER, "outro…")].filter(Boolean));
    if (free.hidden) sel.value = a.model;
    else sel.value = OTHER;
  }
  sel.addEventListener("input", () => {
    free.hidden = sel.value !== OTHER;
    if (free.hidden) a.model = sel.value;
    else { free.value = a.model; free.focus(); free.select(); }
    changed();
  });
  free.addEventListener("input", () => { a.model = free.value.trim(); changed(); });
  fill();
  return { el: h("div", { class: "picker" }, sel, free), fill };
}

function agentsView() {
  const list = h("div", { class: "list" });
  const draft = structuredClone(S.agents);
  let pickers = [];
  const kept = new Map(); // agente → o que ele usava em cada CLI
  api("GET", "/models").then((r) => r.json()).then((ms) => {
    opencodeModels = ms;
    pickers.forEach((p) => p.fill());
  }).catch((e) => toast(e.message));
  function swap(a, to) {
    const mem = kept.get(a) ?? {};
    mem[a.provider] = { model: a.model, effort: a.effort };
    kept.set(a, mem);
    Object.assign(a, mem[to] ?? START[to], { provider: to });
  }

  function render() {
    pickers = [];
    list.replaceChildren(...draft.map((a, i) => {
      const bind = (el, key, parse = (v) => v, again) => {
        el.addEventListener("input", () => { a[key] = parse(el.value); warn(); if (again) render(); });
        return el;
      };
      const note = h("div", { class: "note" }, "Este modelo pode ser cobrado por uso, fora da assinatura. Prefira opencode-go/… ou um que termine em -free.");
      const warn = () => (note.hidden = !paid(a));
      warn();
      const exec = a.role === "execute";
      const picker = modelPicker(a, warn);
      pickers.push(picker);
      const cli = options(PROVIDERS, a.provider);
      cli.addEventListener("input", () => { swap(a, cli.value); render(); });
      const levels = EFFORTS[a.provider];
      const efforts = { "": "padrão", ...Object.fromEntries((a.effort && !levels.includes(a.effort) ? [a.effort, ...levels] : levels).map((e) => [e, e])) };
      return h("div", { class: "item" },
        h("div", { class: "row" }, h("b", { class: "grow" }, "@" + (a.id || "novo")),
          h("button", { class: "plain", onclick: () => { draft.splice(i, 1); render(); } }, "Remover")),
        h("div", { class: "grid" },
          field("nome", bind(h("input", { value: a.id, spellcheck: false }), "id")),
          field("papel", bind(options(ROLES, a.role), "role", undefined, true)),
          field("CLI", cli),
          field("modelo", picker.el, "wide"),
          field("esforço", bind(options(efforts, a.effort), "effort")),
          exec && field("permissão", bind(options({ dev: "editar e comandos de dev", total: "total, sem restrição" }, a.permission), "permission")),
          field("instruções", bind(h("textarea", { rows: 2, value: a.instructions }), "instructions"), "wide"),
          exec && field("palavras-chave para escolher este agente quando não há @",
            bind(h("input", { value: a.keywords.join(" ") }), "keywords", (v) => v.split(/[\s,]+/).filter(Boolean)), "wide")),
        note);
    }));
  }
  render();
  return h("div", { class: "page" },
    h("h1", {}, "Agentes"),
    h("p", {}, "Quem coordena, planeja ou revisa só lê arquivos. Só executores editam o projeto."),
    list,
    h("div", { class: "row", style: "margin-top:16px" },
      h("button", { class: "primary", onclick: act(async () => { await api("PUT", "/agents", draft); await load(); route(); toast("Agentes salvos."); }) }, "Salvar"),
      h("button", { onclick: () => {
        draft.push({ id: "", role: "execute", provider: "claude", ...START.claude, permission: "dev", instructions: "", keywords: [] });
        render();
      } }, "Adicionar agente")));
}

/* ── contas ── */
function accountsView() {
  const body = h("div", { class: "list" }, h("div", { class: "item weak" }, "Consultando as CLIs…"));
  let session = null;
  const INFO = {
    claude: { install: "npm install -g @anthropic-ai/claude-code", about: "Usa a sua assinatura Claude (Pro ou Max).", actions: { login: "Conectar" } },
    opencode: { install: "npm install -g opencode-ai", about: "Usa a sua assinatura OpenCode Go. O terminal pede a chave da assinatura, que fica em opencode.ai/auth.", actions: { login: "Conectar OpenCode Go", outro: "Outro provedor" } },
  };
  function open(provider, action, slot) {
    session?.close();
    const host = h("div", { class: "term" });
    slot.replaceChildren(h("div", { class: "login" }, host));
    const t = terminal(host, { disableStdin: false, cursorBlink: true, convertEol: false });
    const ws = new WebSocket(`ws://${location.host}/ws/pty/${provider}/${action}?cols=${t.term.cols}&rows=${t.term.rows}`);
    ws.binaryType = "arraybuffer";
    const tx = (m) => ws.readyState === 1 && ws.send(JSON.stringify(m));
    ws.onmessage = (e) => t.term.write(typeof e.data === "string" ? e.data : new Uint8Array(e.data));
    t.term.onData((d) => tx({ in: d }));
    t.term.onResize(({ cols, rows }) => tx({ resize: [cols, rows] }));
    ws.onclose = () => { if (session === me) { t.term.write("\r\n\x1b[2mterminal encerrado\x1b[0m\r\n"); refresh(true); } };
    const me = (session = { slot, close() { session = null; ws.close(); t.close(); slot.replaceChildren(); } });
    t.term.focus();
    slot.scrollIntoView({ block: "nearest" });
  }
  async function refresh(keep) {
    let acc;
    try { acc = await (await api("GET", "/accounts")).json(); } catch (e) { return toast(e.message); }
    const kept = keep && session?.slot;
    body.replaceChildren(...Object.entries(INFO).map(([id, info]) => {
      const a = acc[id];
      const slot = kept && kept.dataset.id === id ? kept : h("div", { "data-id": id });
      const state = !a.installed ? ["failed", "não instalado"] : a.connected ? ["done", "conectado"] : ["attention", "não conectado"];
      return h("div", { class: "item" },
        h("div", { class: "row" }, h("b", {}, PROVIDERS[id]), h("span", { class: "s-" + state[0] }, state[1]),
          h("span", { class: "grow" }),
          a.installed && Object.entries(info.actions).map(([k, label]) =>
            h("button", { onclick: () => open(id, k, slot) }, k === "login" && a.connected ? "Reconectar" : label)),
          a.installed && a.connected && h("button", { class: "plain", onclick: () => open(id, "logout", slot) }, "Sair")),
        h("div", { class: "small" }, a.installed ? [info.about, " ", h("span", { class: "weak" }, [a.detail, a.version].filter(Boolean).join(" · "))]
          : ["Instale com ", h("code", {}, info.install), " e reabra o orchestrator."]),
        a.ignored_env.length > 0 && h("div", { class: "note" },
          `${a.ignored_env.join(" e ")} está no ambiente e é ignorada, para não cobrar por uso.`),
        slot);
    }));
  }
  refresh();
  view = { close() { session?.close(); } };
  return h("div", { class: "page" },
    h("h1", {}, "Contas"),
    h("p", {}, "O login é feito pela própria CLI, no terminal abaixo. O orchestrator não vê nem guarda suas credenciais."),
    body,
    h("div", { class: "row", style: "margin-top:16px" }, h("button", { onclick: act(() => refresh(true)) }, "Verificar de novo")));
}

/* ── ajustes ── */
function settingsView() {
  const s = { ...S.settings };
  const num = (key, scale = 1) => {
    const el = h("input", { type: "number", min: 0, step: "any", value: s[key] / scale });
    el.addEventListener("input", () => (s[key] = Math.round(Number(el.value) * scale)));
    return el;
  };
  return h("div", { class: "page" },
    h("h1", {}, "Ajustes"),
    h("p", {}, "Os limites que impedem os agentes de ficar em círculo. Ao bater em um deles, a tarefa para e espera você."),
    h("div", { class: "grid" },
      field("correções pedidas pelo revisor", num("max_fix_rounds")),
      field("execuções por rodada", num("max_steps")),
      field("tempo máximo por agente (min)", num("step_timeout_secs", 60)),
      field("tempo máximo em silêncio (min)", num("idle_timeout_secs", 60))),
    h("div", { class: "row", style: "margin-top:16px" },
      h("button", { class: "primary", onclick: act(async () => { await api("PUT", "/settings", s); toast("Ajustes salvos."); }) }, "Salvar")),
    h("h2", {}, "Projetos"),
    h("div", { class: "list" }, S.projects.map((p) => h("div", { class: "item" }, h("div", { class: "row" },
      h("b", {}, p.name), h("span", { class: "grow weak small", style: "overflow-wrap:anywhere" }, p.path),
      h("button", { class: "plain", onclick: act(async () => { await api("DELETE", "/projects/" + p.id); await load(); route(); }) }, "Remover"))))),
    h("div", { style: "margin-top:16px" }, h("button", { onclick: () => pickFolder(() => route()) }, "Escolher pasta")));
}

/* ── navegação ── */
const PAGES = { "": ["Tarefas", home], agentes: ["Agentes", agentsView], contas: ["Contas", accountsView], ajustes: ["Ajustes", settingsView] };
const here = () => location.hash.replace(/^#\/?/, "").split("/");

function chrome() {
  const [page, id] = here();
  $("#nav").replaceChildren(...Object.entries(PAGES).map(([k, [label]]) =>
    h("a", { href: "#/" + k, "aria-current": (k === page || (k === "" && page === "t")) && "page" }, label)));
  const sorted = [...S.tasks].sort((a, b) => b.created - a.created);
  const side = $("#tasks");
  side.hidden = !sorted.length;
  side.replaceChildren(h("a", { href: "#/", "aria-current": page === "" && "page" }, "+ nova tarefa"), ...sorted.map((t) => {
    const cur = active(t) && t.steps.at(-1);
    return h("a", { href: "#/t/" + t.id, "aria-current": page === "t" && t.id === id && "page" },
      h("span", { class: "t" }, t.text),
      h("small", {}, h("span", { class: "s-" + t.status }, STATUS[t.status]), cur ? ` · @${cur.agent}` : ""));
  }));
}
function route() {
  view?.close?.();
  view = null;
  chrome();
  const [page, id] = here();
  const main = $("#main");
  main.className = "";
  const el = page === "t" ? taskView(id) : (PAGES[page] ?? PAGES[""])[1]();
  if (el) main.replaceChildren(el);
}

async function load() {
  S = await (await api("GET", "/state")).json();
}
let first = true;
function connect() {
  const ws = new WebSocket(`ws://${location.host}/ws`);
  ws.onopen = async () => {
    $("#offline").hidden = true;
    try { await load(); } catch { return ws.close(); }
    if (first) route(); else { chrome(); view?.update?.(); view?.resync?.(); }
    first = false;
  };
  ws.onmessage = async (m) => {
    const e = JSON.parse(m.data);
    if (e.type === "term") return view?.term?.(e);
    if (e.type === "task") {
      const i = S.tasks.findIndex((t) => t.id === e.task.id);
      if (i < 0) S.tasks.push(e.task); else S.tasks[i] = e.task;
    } else if (e.type === "deleted") S.tasks = S.tasks.filter((t) => t.id !== e.id);
    else await load().catch(() => {});
    chrome();
    view?.update?.();
    if (e.type === "resync") view?.resync?.();
  };
  ws.onclose = () => { $("#offline").hidden = false; setTimeout(connect, 1500); };
}

addEventListener("hashchange", route);
// O xterm mede a fonte ao abrir; sem isso as colunas saem erradas.
await Promise.all([document.fonts.load("13px OpenMono"), document.fonts.load("700 13px OpenMono")]).catch(() => {});
connect();
