"use strict";
// NetBooty web page: renders /api/state and changes things through the JSON API.
// Each PC's card shows only the buttons that PC supports (pc.abilities).
// The DOM is built with createElement/textContent only: no data ever goes through innerHTML.

const POLL_MS = 5000;
const DIRTY_MS = 60000; // a card with unsaved edits is left alone this long
const LAST_BOOTED = "@last"; // "boot what it booted last"; the PC remembers that itself

let state = null;
const $ = (id) => document.getElementById(id);

// --- helpers -----------------------------------------------------------------

/** h("button", {class: "x", onclick: fn}, "text", child, …): attributes, listeners and children. */
function h(tag, attrs, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v == null || v === false) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? "" : v);
  }
  for (const c of children.flat()) {
    if (c != null && c !== false && c !== "") el.append(c);
  }
  return el;
}

// Icons: 24x24 outlines drawn here (no icon font, nothing fetched). `solid` ones are filled.
const ICONS = {
  power: ["M12 3v9", "M6.3 6.8a8 8 0 1 0 11.4 0"],
  restart: ["M20 12a8 8 0 1 1-2.6-5.9", "M20 4v5h-5"],
  wake: ["M13 2 4 14h7l-1 8 9-12h-7z"],
  pc: ["M4 4h16a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1z", "M8 20h8", "M12 16v4"],
  terminal: ["M5 7l5 5-5 5", "M12 17h7"],
  info: ["M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18z", "M12 11v5", "M12 8h.01"],
  alert: ["M12 4 2.5 20h19z", "M12 10v4", "M12 17h.01"],
  check: ["M5 12.5l4.5 4.5L19 7.5"],
  clock: ["M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18z", "M12 7.5V12l3 2"],
  arrow: ["M5 12h14", "M13 6l6 6-6 6"],
  plus: ["M12 5v14", "M5 12h14"],
  close: ["M6 6l12 12", "M18 6 6 18"],
  copy: ["M9 9h10a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H9a1 1 0 0 1-1-1V10a1 1 0 0 1 1-1z",
    "M5 15H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h10a1 1 0 0 1 1 1v1"],
  sliders: ["M4 6h10", "M18 6h2", "M16 4a2 2 0 1 0 0 4a2 2 0 0 0 0-4z", "M4 12h4", "M12 12h8",
    "M10 10a2 2 0 1 0 0 4a2 2 0 0 0 0-4z", "M4 18h10", "M18 18h2", "M16 16a2 2 0 1 0 0 4a2 2 0 0 0 0-4z"],
  windows: { solid: true, d: ["M3 5.6 10.4 4.6v6.9H3z", "M11.6 4.4 21 3v8.5h-9.4z", "M3 12.5h7.4v6.9L3 18.4z", "M11.6 12.5H21V21l-9.4-1.4z"] },
};

function icon(name) {
  const spec = ICONS[name];
  const solid = !Array.isArray(spec);
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("class", solid ? "icon solid" : "icon");
  svg.setAttribute("aria-hidden", "true");
  for (const d of solid ? spec.d : spec) {
    const p = document.createElementNS("http://www.w3.org/2000/svg", "path");
    p.setAttribute("d", d);
    svg.append(p);
  }
  return svg;
}

/** The icon for a boot target, guessed from its name. */
const osIcon = (target) => icon(target.toLowerCase().includes("win") ? "windows" : "terminal");

/** A confirmation dialog; resolves to true when confirmed. */
function ask({ title, text, ok, danger }) {
  return new Promise((resolve) => {
    const cancel = h("button", { type: "button" }, "Cancel");
    const yes = h("button", { type: "button", class: danger ? "primary danger" : "primary" }, ok);
    const d = h("dialog", { class: "modal confirm", "aria-label": title },
      h("h2", null, title), text && h("p", null, text),
      h("div", { class: "modal-actions" }, cancel, yes));
    cancel.addEventListener("click", () => d.close("no"));
    yes.addEventListener("click", () => d.close("ok"));
    d.addEventListener("click", (e) => e.target === d && d.close("no")); // a click on the backdrop
    d.addEventListener("close", () => {
      d.remove();
      resolve(d.returnValue === "ok");
    });
    document.body.append(d);
    d.showModal();
    yes.focus();
  });
}

function ago(ts) {
  if (!ts) return "never";
  const d = Math.max(0, Math.floor(state.now - ts));
  if (d < 60) return "just now";
  if (d < 3600) return `${Math.floor(d / 60)}m ago`;
  if (d < 86400) return `${Math.floor(d / 3600)}h ago`;
  return `${Math.floor(d / 86400)}d ago`;
}

const splitTargets = (s) => s.split(/[\s,]+/).filter(Boolean);
const targetLabel = (t) => (t === LAST_BOOTED ? "last booted" : t);

function toast(msg, error) {
  const t = h("div", { class: error ? "toast error" : "toast", role: error ? "alert" : "status" },
    icon(error ? "alert" : "check"), h("span", null, msg));
  t.addEventListener("click", () => t.remove());
  $("toasts").append(t);
  setTimeout(() => t.remove(), error ? 8000 : 3200);
}

async function api(method, path, body) {
  const opts = { method, headers: {} };
  if (body !== undefined) {
    opts.headers["Content-Type"] = "application/json";
    opts.body = JSON.stringify(body);
  }
  let r;
  try {
    r = await fetch("/api" + path, opts);
  } catch {
    throw Object.assign(new Error("Can't reach the NetBooty server."), { offline: true });
  }
  if (r.status === 401) {
    location.href = "/login";
    throw new Error("Logged out");
  }
  const data = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(data.error || `${r.status} ${r.statusText}`);
  return data;
}

/** Run an API call for a control, report the outcome, then refresh. */
async function act(ctrl, method, path, body, done) {
  const card = ctrl.closest("[data-key]");
  ctrl.disabled = true;
  try {
    const data = await api(method, path, body);
    if (card) {
      delete card.dataset.dirty;
      card.dataset.force = "1";
    }
    const msg = typeof done === "function" ? done(data) : done;
    if (msg) toast(msg);
  } catch (e) {
    toast(e.message, true);
    // A select that saves on change should show the server's value again; typed text stays.
    if (card && ctrl.tagName === "SELECT") card.dataset.force = "1";
  }
  ctrl.disabled = false;
  await refresh();
}

// --- keyed rendering ---------------------------------------------------------

/** Is the user in the middle of something in this card? */
function busy(el) {
  if (el.dataset.dirty && Date.now() - Number(el.dataset.dirty) < DIRTY_MS) return true;
  const a = document.activeElement;
  return el.contains(a) && a.matches("input:not([readonly]), select");
}

/** Replace `container`'s children by `nodes` (each with data-key), keeping
 *  unchanged and busy ones, the open state of <details> and the focus. */
function patch(container, nodes) {
  const old = new Map();
  for (const c of container.children) if (c.dataset.key) old.set(c.dataset.key, c);
  const focusKey = document.activeElement?.dataset?.k;
  const out = nodes.map((n) => {
    const html = n.outerHTML;
    n.dataset.html = html;
    const prev = old.get(n.dataset.key);
    if (!prev) return n;
    if (!prev.dataset.force && (prev.dataset.html === html || busy(prev))) return prev;
    for (const d of prev.querySelectorAll("details[data-k]")) {
      const nd = n.querySelector(`details[data-k="${CSS.escape(d.dataset.k)}"]`);
      if (nd) nd.open = d.open;
    }
    return n;
  });
  const same = out.length === container.children.length && out.every((n, i) => container.children[i] === n);
  if (!same) container.replaceChildren(...out);
  if (focusKey && (!document.activeElement || document.activeElement === document.body)) {
    container.querySelector(`[data-k="${CSS.escape(focusKey)}"]`)?.focus();
  }
}

// Typing in a field marked data-dirty holds back refreshes of its card.
document.addEventListener("input", (e) => {
  if (!e.target.matches("[data-dirty]")) return;
  const card = e.target.closest("[data-key]");
  if (card) card.dataset.dirty = String(Date.now());
});

// --- PCs tab -----------------------------------------------------------------

// state -> [class, label]
const STATES = {
  on: ["on", "On"],
  off: ["off", "Off"],
  waking: ["busy", "Waking…"],
  restarting: ["busy", "Restarting…"],
  stopping: ["busy", "Turning off…"],
  unknown: ["off", "Unknown"],
  unavailable: ["off", "Unavailable"],
};
const UP = ["on", "restarting", "stopping"];

/** The OS a PC is running: {target, sure}. `sure` when its agent says so, else a guess from its last boot. */
function running(pc) {
  const p = pc.power;
  if (p.state !== "on" || !p.running || p.running === LAST_BOOTED) return { target: null, sure: false };
  return { target: p.running, sure: !!p.reported };
}

/** The words after the state: what it runs, or since when. */
function detail(pc) {
  const p = pc.power;
  switch (p.state) {
    case "on":
      if (p.reported) return p.os || p.running || null;
      if (!pc.abilities.boot_app) return p.os_hint ? `replies like ${p.os_hint}` : p.since ? `since ${ago(p.since)}` : null;
      if (p.running === null || p.running === undefined) return "OS unknown";
      if (p.running === LAST_BOOTED) return "probably what it booted before";
      return `probably ${p.running || "its default OS"}`;
    case "off":
      return p.since ? `since ${ago(p.since)}` : null;
    case "waking":
      return p.since ? `sent ${ago(p.since)}` : null;
    case "unknown":
      return pc.ip || pc.from ? "checking…" : "no address yet";
    case "unavailable":
      return "cannot ping from this server";
    default:
      return null;
  }
}

function field(label, ...controls) {
  return h("label", { class: "field" }, h("span", { class: "label" }, label), ...controls);
}

function notice(kind, ...children) {
  return h("div", { class: kind === "warn" ? "notice warn" : "notice" },
    icon(kind === "warn" ? "alert" : "info"), h("div", null, ...children));
}

/** One button per OS. What a tap does depends on the PC's state; the server decides (POST …/boot). */
function osButtons(pc, path, k) {
  const now = running(pc);
  const up = UP.includes(pc.power.state);
  return pc.targets.map((t) => {
    const current = !!now.target && now.target.toLowerCase() === t.toLowerCase();
    const next = pc.once === t && !(current && now.sure);
    const cap = current ? (now.sure ? "Running now" : "Probably running")
      : next ? "At next boot"
      : !up ? "Wake into it" : pc.abilities.agent ? "Switch to it" : "At next restart";
    const cls = ["os", current && (now.sure ? "current" : "probable"), next && "next"].filter(Boolean).join(" ");
    return h("button", {
      class: cls, "data-k": k("os:" + t), "aria-pressed": current ? "true" : "false", "aria-label": `${t}: ${cap}`,
      onclick: async (e) => {
        const btn = e.currentTarget;
        if (current && now.sure) return;
        if (pc.abilities.agent && !(await ask({
          title: `Restart ${pc.name} into ${t}?`,
          text: `It is running ${now.target || "another OS"} now. Anything unsaved there is lost.`,
          ok: "Restart",
        }))) return;
        act(btn, "POST", `${path}/boot`, { target: t }, (r) => r.message);
      },
    }, h("span", { class: "os-icon" }, osIcon(t)),
      h("span", { class: "os-text" }, h("span", { class: "os-name" }, t), h("span", { class: "os-cap" }, cap)),
      h("span", { class: "os-go" }, icon(current && now.sure ? "check" : next ? "clock" : "arrow")));
  });
}

function powerButtons(pc, path, k) {
  const out = [];
  if (pc.abilities.wake && !UP.includes(pc.power.state)) {
    out.push(h("button", {
      "data-k": k("wake"), class: "primary",
      title: pc.abilities.boot_app ? "Wake it into the OS it boots by default" : null,
      onclick: (e) => act(e.currentTarget, "POST", `${path}/wake`, {}, `Wake-up packet sent to ${pc.name}`),
    }, icon("wake"), "Wake"));
  }
  if (pc.abilities.agent) {
    out.push(h("button", {
      "data-k": k("restart"),
      onclick: async (e) => {
        const btn = e.currentTarget;
        if (await ask({ title: `Restart ${pc.name}?`, text: "It comes back in the OS it is running now.", ok: "Restart" })) {
          act(btn, "POST", `${path}/restart`, {}, `${pc.name} is restarting`);
        }
      },
    }, icon("restart"), "Restart"));
    out.push(h("button", {
      "data-k": k("off"), class: "danger",
      onclick: async (e) => {
        const btn = e.currentTarget;
        if (await ask({ title: `Turn ${pc.name} off?`, text: "Anything unsaved on it is lost.", ok: "Turn off", danger: true })) {
          act(btn, "POST", `${path}/off`, {}, `${pc.name} is turning off`);
        }
      },
    }, icon("power"), "Off"));
  }
  return out;
}

/** What is missing for more buttons, in one line. */
function hint(pc) {
  const a = pc.abilities;
  const up = pc.power.state === "on";
  if (pc.agent?.new_key) return null; // its own notice says what to do
  if (pc.power.state === "unavailable") return `Power status unavailable: ${pc.power.error}`;
  if (up && a.boot_app && !a.agent) {
    return "This OS has no agent, so the PC cannot be restarted from here. An OS you pick is used at its next restart.";
  }
  if (up && !a.boot_app && !a.agent) return "Restart and Off need the agent on this PC. See its settings.";
  if (!a.wake && !up) return "No MAC address yet, so it cannot be woken. Enter it in its settings.";
  return null;
}

function pcCard(pc) {
  const id = pc.id;
  const path = `/pcs/${encodeURIComponent(id)}`;
  const k = (s) => `${id}:${s}`;
  const [stateClass, stateText] = STATES[pc.power.state] || ["off", "Checking…"];
  const os = pc.abilities.boot_app ? osButtons(pc, path, k) : [];
  const note = hint(pc);
  const info = detail(pc);
  // The avatar shows what is running, when that is known.
  const now = running(pc);
  const face = now.target ? osIcon(now.target)
    : pc.power.state === "on" && /windows/i.test(pc.power.os || pc.power.os_hint || "") ? icon("windows") : icon("pc");

  return h("article", { class: "card pc", "data-key": "pc:" + id, "data-state": pc.power.state },
    h("div", { class: "pc-head" },
      h("div", { class: "avatar" }, face),
      h("div", { class: "pc-title" },
        h("h2", { class: "name", title: pc.name }, pc.name),
        h("div", { class: "status", title: pc.power.summary },
          h("span", { class: `state ${stateClass}` }, stateText),
          info && h("span", { class: "detail" }, info))),
      h("div", { class: "pc-actions" },
        powerButtons(pc, path, k),
        h("button", {
          class: "ghost square settings-btn", "data-k": k("settings"), "aria-label": `Settings of ${pc.name}`, title: "Settings",
          onclick: () => openSheet({ kind: "pc", id }),
        }, icon("sliders")))),
    pc.power.wake_failed && notice("warn",
      "It did not wake. Check Wake-on-LAN in the BIOS (ErP off) and in the OS's network card settings."),
    pc.agent?.new_key && notice("warn",
      `A new agent answers for this PC${pc.agent.os ? ` (${pc.agent.os})` : ""}. Accept it if you just installed the `,
      "agent in another OS on this PC, or reinstalled it.", h("br"),
      h("button", {
        "data-k": k("accept"),
        onclick: (e) => act(e.currentTarget, "POST", `${path}/agent/accept`, { key: pc.agent.new_key }, "Agent accepted"),
      }, "Accept this agent")),
    os.length > 0 && h("div", { class: "os-row", role: "group", "aria-label": "Operating system" }, os),
    note && notice("info", note));
}

function renderPcs() {
  const n = state.requests.length;
  const nodes = [];
  if (n) {
    nodes.push(h("a", { class: "banner", href: "#/pair", "data-key": "waiting" },
      `${n} new PC${n > 1 ? "s" : ""} waiting for approval`, icon("arrow")));
  }
  if (!state.pcs.length) {
    nodes.push(h("div", { class: "empty", "data-key": "empty" },
      h("div", { class: "avatar" }, icon("pc")),
      h("strong", null, "No PCs yet"),
      "Add any PC by its MAC address to wake it from here, or pair one that has the boot app or the agent.",
      h("div", { class: "form-actions" },
        h("button", { class: "primary", onclick: () => openSheet({ kind: "add" }) }, icon("plus"), "Add PC"),
        h("a", { class: "button", href: "#/pair" }, "Pair a PC"))));
  }
  nodes.push(...state.pcs.map(pcCard));
  patch($("view-pcs"), nodes);
  const on = state.pcs.filter((pc) => pc.power.state === "on").length;
  const total = state.pcs.length;
  $("summary").textContent = !total ? "Nothing here yet" : total === 1 ? (on ? "1 PC, on" : "1 PC, off") : `${total} PCs, ${on} on`;
}

// --- sheet: a PC's settings, or the form for adding one ----------------------------

let sheet = null; // {kind: "pc", id} or {kind: "add"}

function openSheet(what) {
  sheet = what;
  $("sheet-body").replaceChildren();
  renderSheet();
  if (sheet && !$("sheet").open) $("sheet").showModal();
}

function closeSheet() {
  if ($("sheet").open) $("sheet").close();
}

function renderSheet() {
  if (!sheet) return;
  const pc = sheet.kind === "pc" ? state.pcs.find((p) => p.id === sheet.id) : null;
  if (sheet.kind === "pc" && !pc) return closeSheet(); // it was removed
  patch($("sheet-body"), [pc ? settingsSheet(pc) : addSheet()]);
}

function sheetFrame(key, title, sub, body, foot) {
  return h("div", { class: "sheet-inner", "data-key": key },
    h("div", { class: "sheet-head" },
      h("div", null, h("h2", null, title), sub && h("p", null, sub)),
      h("button", { class: "ghost square", type: "button", "aria-label": "Close", onclick: closeSheet }, icon("close"))),
    h("div", { class: "sheet-body" }, body),
    foot && h("div", { class: "sheet-foot" }, foot));
}

function agentSettings(pc, path, k) {
  const a = pc.agent;
  const code = state.pairing.code;
  const rows = [];
  let text = "Not installed. With the agent, this page can restart the PC, turn it off and tell which OS is running.";
  if (a) {
    text = a.online ? `Connected, running ${a.os || "an OS"}${a.target ? ` (target ${a.target})` : ""}.`
      : a.seen ? `Not connected. Last heard ${ago(a.seen)}${a.os ? ` from ${a.os}` : ""}.` : "Installed, not heard from yet.";
    if (a.keeps_order && a.online) text += " It keeps NetBooty first in the boot order.";
  }
  rows.push(h("p", { class: "muted" }, text));
  if (code) {
    const target = pc.abilities.boot_app ? " --target <target>" : "";
    const cmd = h("input", { class: "code", readonly: true, "data-k": k("agent-cmd"), "aria-label": "Agent install command",
      value: `sudo netbooty-agent install '${code}' --id ${pc.id}${target}`, onfocus: (e) => e.target.select() });
    rows.push(h("p", { class: "inline" }, cmd,
      h("button", { type: "button", onclick: () => copy(cmd) }, icon("copy"), "Copy")));
    rows.push(h("p", { class: "muted" }, "Run this on the PC to install the agent",
      pc.abilities.boot_app ? ", once in each OS with that OS's target name" : "",
      ". On Windows, from an administrator prompt: ", h("code", null, "netbooty-agent.exe install …"),
      " with the same arguments."));
  }
  if (a?.keys) {
    const s = a.keys > 1 ? "s" : "";
    rows.push(h("p", null, h("button", {
      "data-k": k("forget"), class: "danger",
      onclick: async (e) => {
        const btn = e.currentTarget;
        if (await ask({
          title: `Forget the agent${s} of ${pc.name}?`,
          text: "Restart and Off stop working until an agent connects again; the first one that does is trusted.",
          ok: "Forget", danger: true,
        })) act(btn, "POST", `${path}/agent/forget`, {}, `Agent${s} forgotten`);
      },
    }, `Forget agent${s}`)));
  }
  return rows;
}

function settingsSheet(pc) {
  const id = pc.id;
  const path = `/pcs/${encodeURIComponent(id)}`;
  const k = (s) => `set:${id}:${s}`;
  const none = (text, attrs) => h("option", { value: "", ...attrs }, text);
  const opts = (selected, first) => [
    first,
    ...[...pc.targets, LAST_BOOTED].map((t) => h("option", { value: t, selected: t === selected }, targetLabel(t))),
  ];

  // Always a definite choice; a PC without one (set over the API or CLI) shows a placeholder.
  const boots = h("select", {
    "data-k": k("boots"),
    onchange: (e) => act(e.target, "POST", `${path}/choice`, { target: e.target.value },
      `${pc.name} boots ${targetLabel(e.target.value)}`),
  }, opts(pc.choice, pc.choice ? null : none("not set", { disabled: true, selected: true })));

  const once = h("select", {
    "data-k": k("once"), class: pc.once ? "pending" : null,
    onchange: (e) => act(e.target, "POST", `${path}/once`, { target: e.target.value || null },
      e.target.value ? `${pc.name} boots ${targetLabel(e.target.value)} next time` : "One-time choice cancelled"),
  }, opts(pc.once, none("no one-time choice")));

  const name = h("input", { "data-k": k("name"), "data-dirty": true, value: pc.name, required: true, maxlength: 63 });
  const targets = h("input", { "data-k": k("targets"), "data-dirty": true, value: pc.targets.join(", "),
    placeholder: "none (no boot app)" });
  const mac = h("input", { "data-k": k("mac"), "data-dirty": true, value: pc.mac || "", class: "code",
    placeholder: "learned when seen on", autocomplete: "off", spellcheck: "false" });
  const ip = h("input", { "data-k": k("ip"), "data-dirty": true, value: pc.ip || "", class: "code",
    placeholder: pc.from || "found by MAC when on", autocomplete: "off", spellcheck: "false", inputmode: "decimal" });
  const save = h("button", { class: "primary", "data-k": k("save") }, "Save");
  // One Save for the four fields: only what changed is sent.
  const saveAll = async (e) => {
    e.preventDefault();
    const card = save.closest("[data-key]");
    save.disabled = true;
    try {
      const n = name.value.trim();
      const t = splitTargets(targets.value);
      if (n !== pc.name || t.join(",") !== pc.targets.join(",")) await api("POST", path, { name: n, targets: t });
      if (mac.value.trim() !== (pc.mac || "")) await api("POST", `${path}/mac`, { mac: mac.value.trim() || null });
      if (ip.value.trim() !== (pc.ip || "")) await api("POST", `${path}/ip`, { ip: ip.value.trim() || null });
      toast("Saved");
    } catch (err) {
      toast(err.message, true);
    }
    if (card) {
      delete card.dataset.dirty;
      card.dataset.force = "1";
    }
    save.disabled = false;
    await refresh();
  };
  const seen = pc.last_seen ? `Boot app asked ${ago(pc.last_seen)} from ${pc.from}`
    : pc.abilities.boot_app ? "Boot app has not asked yet" : "No boot app";

  return sheetFrame("settings:" + id, pc.name, seen, [
    pc.abilities.boot_app && h("div", { class: "group" },
      h("h3", null, "Boot"),
      h("div", { class: "controls" }, field("Boots by default", boots), field("Next boot only", once))),
    h("form", { class: "group", onsubmit: saveAll },
      h("h3", null, "This PC"),
      h("div", { class: "controls" },
        field("Name", name),
        field("Boot targets", targets),
        field("MAC address", mac),
        field("IP address", ip)),
      h("div", { class: "form-actions" }, save)),
    h("div", { class: "group" }, h("h3", null, "Agent"), agentSettings(pc, path, k)),
  ], [
    h("span", { title: id }, `ID ${id.slice(0, 8)}…`),
    h("button", {
      class: "danger", "data-k": k("remove"),
      onclick: async (e) => {
        const btn = e.currentTarget;
        if (await ask({
          title: `Remove ${pc.name}?`,
          text: "It disappears from this page. Its boot app and agent get no answer until it is approved again.",
          ok: "Remove", danger: true,
        })) act(btn, "DELETE", path, undefined, `${pc.name} removed`);
      },
    }, "Remove this PC"),
  ]);
}

/** A PC known by its MAC address only: nothing is installed on it. */
function addSheet() {
  const name = h("input", { "data-k": "add:name", "data-dirty": true, required: true, maxlength: 63, placeholder: "e.g. nas",
    autofocus: true });
  const mac = h("input", { "data-k": "add:mac", "data-dirty": true, required: true, class: "code",
    placeholder: "aa:bb:cc:dd:ee:ff", autocomplete: "off", spellcheck: "false" });
  const ip = h("input", { "data-k": "add:ip", "data-dirty": true, class: "code", placeholder: "optional",
    autocomplete: "off", spellcheck: "false", inputmode: "decimal" });
  const add = h("button", { class: "primary", "data-k": "add:go" }, "Add PC");
  return sheetFrame("add", "Add a PC", "By its MAC address, for Wake-on-LAN", [
    h("form", {
      class: "group",
      onsubmit: async (e) => {
        e.preventDefault();
        const n = name.value.trim();
        add.disabled = true;
        try {
          await api("POST", "/pcs", { name: n, mac: mac.value.trim(), ip: ip.value.trim() || null });
          toast(`${n} added`);
          closeSheet();
        } catch (err) {
          toast(err.message, true);
        }
        add.disabled = false;
        refresh();
      },
    },
      h("p", { class: "muted" }, "Nothing is installed on it: this page can wake it and show whether it is on. ",
        "The agent and the boot app can be added later. To add a PC that already has them, ",
        h("a", { href: "#/pair", onclick: closeSheet }, "pair it"), " instead."),
      h("div", { class: "controls" }, field("Name", name), field("MAC address", mac), field("IP address", ip)),
      h("div", { class: "form-actions" }, add,
        h("button", { type: "button", onclick: closeSheet }, "Cancel"))),
  ]);
}

// --- Pair tab ----------------------------------------------------------------

function requestCard(r) {
  const k = (s) => `req:${r.id}:${s}`;
  const name = h("input", { "data-k": k("name"), "data-dirty": true, value: r.hostname || "", required: true,
    maxlength: 63, placeholder: "PC name" });
  const targets = h("input", { "data-k": k("targets"), "data-dirty": true, value: (r.targets || []).join(", "),
    placeholder: "none, or e.g. windows, linux" });
  // A request from a PC that is already listed (by its MAC address) is offered as that PC.
  const as = h("select", { "data-k": k("as"), "data-dirty": true },
    h("option", { value: "" }, "a new PC"),
    state.pcs.map((pc) => h("option", { value: pc.id, selected: pc.id === r.match }, `${pc.name} (already listed)`)));
  const approve = h("button", { class: "primary", "data-k": k("approve") }, "Approve");
  const from = [r.from && `from ${r.from}`, `last seen ${ago(r.last_seen)}`].filter(Boolean).join(" · ");
  return h("article", { class: "card", "data-key": "req:" + r.id },
    h("div", { class: "req-head" },
      h("h2", { class: "name" }, r.hostname || "Unnamed PC"),
      h("span", { class: "sub" }, from, " · ", h("span", { title: r.id }, `ID ${r.id.slice(0, 8)}…`))),
    h("form", {
      onsubmit: (e) => {
        e.preventDefault();
        const n = name.value.trim();
        const merged = state.pcs.find((pc) => pc.id === as.value);
        act(approve, "POST", `/requests/${encodeURIComponent(r.id)}/approve`,
          { name: merged ? merged.name : n, targets: splitTargets(targets.value), merge: as.value || null },
          `${merged ? merged.name : n} approved: it's on the PCs tab`);
      },
    },
      h("div", { class: "controls" },
        field("Name", name),
        field("Boot targets", targets),
        state.pcs.length > 0 && field("Add as", as)),
      h("p", { class: "form-actions" }, approve,
        h("button", {
          type: "button", "data-k": k("dismiss"),
          onclick: (e) => act(e.target, "POST", `/requests/${encodeURIComponent(r.id)}/dismiss`, undefined, "Dismissed"),
        }, "Dismiss"))));
}

async function copy(input) {
  try {
    await navigator.clipboard.writeText(input.value);
  } catch {
    // navigator.clipboard needs https (or localhost); plain http on the LAN falls back to this.
    input.focus();
    input.select();
    if (!document.execCommand("copy")) {
      toast("Copy failed: select the command and copy it yourself.", true);
      return;
    }
  }
  toast("Copied");
}

function pairCard(pairing) {
  if (!pairing.code) {
    return h("article", { class: "card", "data-key": "pair" },
      h("p", { class: "err" }, "The server has not published a key yet. Is it running?"));
  }
  const cmd = h("input", { class: "code", readonly: true, value: `sudo netbooty-setup pair '${pairing.code}'`,
    "data-k": "pair:cmd", "aria-label": "Pairing command", onfocus: (e) => e.target.select() });
  return h("article", { class: "card", "data-key": "pair" },
    h("ol", { class: "steps" },
      h("li", null,
        h("strong", null, "Run this on the PC"),
        h("p", { class: "muted" }, "It ties the PC to this server. You can also paste the code into ",
          h("code", null, "sudo netbooty-setup"), ", or let the PC find the server with ",
          h("code", null, "sudo netbooty-setup pair --discover"), "."),
        h("div", { class: "inline" }, cmd,
          h("button", { type: "button", onclick: () => copy(cmd) }, icon("copy"), "Copy"),
          h("a", { class: "button", href: "/pairing.txt", download: "netbooty-pairing.txt" }, "Download"))),
      h("li", null,
        h("strong", null, "Check the fingerprint"),
        h("p", { class: "muted" }, "The PC shows the server's key fingerprint when pairing. It must match:"),
        h("div", { class: "chips" }, pairing.fingerprints.map((f) => h("code", { class: "chip" }, f)))),
      h("li", null,
        h("strong", null, "Approve it here"),
        h("p", { class: "muted" }, "The PC shows up under New PCs the first time its boot app or its agent ",
          "contacts this server."))));
}

function renderPair() {
  const reqs = state.requests;
  const news = [h("h2", { class: "section", "data-key": "h-new" }, "New PCs")];
  if (reqs.length) news.push(...reqs.map(requestCard));
  else {
    news.push(h("p", { class: "muted", "data-key": "no-new" }, "None. A PC appears here when its boot app or its ",
      "agent first contacts this server, or when it runs ", h("code", null, "netbooty-setup announce"), "."));
  }
  const pair = [h("h2", { class: "section", "data-key": "h-pair" }, "Pair a PC"), pairCard(state.pairing)];
  // Waiting PCs need a decision, so they go first.
  patch($("view-pair"), reqs.length ? [...news, ...pair] : [...pair, ...news]);
}

// --- shell -------------------------------------------------------------------

function route() {
  const pair = location.hash === "#/pair";
  closeSheet();
  $("page-pcs").hidden = pair;
  $("view-pair").hidden = !pair;
  for (const [tab, on] of [["tab-pcs", !pair], ["tab-pair", pair]]) {
    if (on) $(tab).setAttribute("aria-current", "page");
    else $(tab).removeAttribute("aria-current");
  }
}

function render() {
  const n = state.requests.length;
  $("badge").hidden = !n;
  $("badge").textContent = String(n);
  document.title = n ? `(${n}) NetBooty` : "NetBooty";
  renderPcs();
  renderPair();
  renderSheet();
}

async function load() {
  try {
    state = await api("GET", "/state");
    $("offline").hidden = true;
    render();
  } catch (e) {
    if (e.offline) $("offline").hidden = false;
  }
}

// One fetch at a time; a refresh asked for during one runs again after it.
let refreshing = null;
let again = false;
function refresh() {
  if (refreshing) {
    again = true;
    return refreshing;
  }
  refreshing = (async () => {
    do {
      again = false;
      await load();
    } while (again);
  })().finally(() => {
    refreshing = null;
  });
  return refreshing;
}

window.addEventListener("hashchange", route);
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) refresh();
});
setInterval(() => {
  if (!document.hidden) refresh();
}, POLL_MS);
route();
refresh();

$("add-pc").addEventListener("click", () => openSheet({ kind: "add" }));
$("sheet").addEventListener("click", (e) => e.target === $("sheet") && closeSheet()); // a click on the backdrop
$("sheet").addEventListener("close", () => {
  if ($("sheet").open) return; // it was opened again before this event arrived
  sheet = null;
  $("sheet-body").replaceChildren();
});
