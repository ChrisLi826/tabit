/* tabit's Settings sheet: notes, AI defaults, Claude and Codex accounts, what
   this computer does, update, restart.
   The terminal view (remote.html) and Tabit Chat (chat.html) both load it and
   call openTabitSettings(sheet, close) with their own way to show and close a
   sheet; each page styles the markup.
   Only with typing from the phone on. Two of Remote's switches show here too,
   but change only on the computer itself, and the ones that would cut this page
   off are not here: the phone can neither open more to itself nor lock itself out. */
"use strict";
(() => {
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
// --- the language -----------------------------------------------------------
// The texts here are English, and the keys of a table that tabit serves
// (i18n/zh-Hant.json); they are changed where they are shown, by the rules of
// rust/tabit-core/src/lang.rs. Which language is this browser's own choice,
// kept in it; at first the device's. A tabit without the table: English.
// The table is here before a page draws anything: this browser keeps a copy.
const LANGS = [["", "Same as this device"], ["en", "English"], ["zh-Hant", "繁體中文"]];
const langNow = () => { try { return localStorage.getItem("tabit-lang") || ""; } catch (e) { return ""; } };
const wantsChinese = (choice, langs) => choice === "zh-Hant" ||
  (choice !== "en" && /^zh/i.test((langs || []).find((l) => /^(zh|en)/i.test(l)) || ""));
const langBits = (s) => s.split(/(\{\w+\})/).filter(Boolean);
const isPlace = (b) => /^\{\w+\}$/.test(b);
function langTable(all) {
  const t = { exact: new Map(), shapes: [] };
  for (const [k, v] of Object.entries(all)) {
    const key = langBits(k);
    if (!key.some(isPlace)) t.exact.set(k, v);
    else t.shapes.push({ key, zh: langBits(v), text: key.reduce((n, b) => n + (isPlace(b) ? 0 : [...b].length), 0), name: k });
  }
  t.shapes.sort((a, b) => b.text - a.text || (a.name < b.name ? -1 : 1));
  return t;
}
// a place for what a person or a program has named, or typed: shown as it is
const langNamed = /^\{(names?|title|text|files?|dir|path|user|tabs|repo|url|command|cli|tool|editor|packages|key)\}$/;
// what a place may hold
const langFits = (p, s) => s !== "" && (p === "{n}" ? /^[\d.,]+$/.test(s) : p === "{word}" ? !/\s/.test(s) : p === "{file}" || p === "{files}" ? !s.includes(". ") : true);
// what stands in the places of a key, when the text has its shape
function langPlaces(key, s) {
  const out = new Map();
  let open = null;
  for (const [i, b] of key.entries()) {
    if (isPlace(b)) { open = b; continue; }
    const at = !open ? (s.startsWith(b) ? 0 : -1) : i + 1 === key.length ? (s.endsWith(b) ? s.length - b.length : -1) : s.indexOf(b);
    if (at < 0) return null;
    if (open) { out.set(open, s.slice(0, at)); open = null; }
    s = s.slice(at + b.length);
  }
  if (open) out.set(open, s); else if (s) return null;
  return [...out].every(([p, v]) => langFits(p, v)) ? out : null;
}
// one after the other, with a space between Chinese and Latin or a number
const langJoin = (a, b) => a + (/[\u4e00-\u9fff]$/.test(a) && /^[A-Za-z0-9]/.test(b) || /[A-Za-z0-9]$/.test(a) && /^[\u4e00-\u9fff]/.test(b) ? " " : "") + b;
function langWhole(t, s) {
  if (t.exact.has(s)) return t.exact.get(s);
  for (const shape of t.shapes) {
    const got = langPlaces(shape.key, s);
    if (got) return shape.zh.reduce((out, b) => langJoin(out, !isPlace(b) ? b : langNamed.test(b) ? got.get(b) || "" : langText(t, got.get(b) || "")), "");
  }
  return null;
}
// a text as far as the table goes: the whole, else line by line, else sentence by sentence
function langText(t, s) {
  if (!s) return "";
  const v = langWhole(t, s);
  if (v !== null) return v;
  if (s.includes("\n")) return s.split("\n").map((l) => langText(t, l)).join("\n");
  const ends = [...s.matchAll(/[.?] /g)].map((m) => m.index + 1);
  let out = "", from = 0;
  for (;;) {
    const stops = [...ends.filter((e) => e > from), s.length];
    let end = stops[0], piece = s.slice(from, end);
    for (const e of [...stops].reverse()) { const w = langWhole(t, s.slice(from, e)); if (w !== null) { piece = w; end = e; break; } }
    out += (from > 0 && !/[。？：]$/.test(out) ? " " : "") + piece;
    if (end >= s.length) return out;
    from = end + 1;
  }
}
let langZh = null;
const langDone = new Map();                  // lists are drawn again every few seconds: each text once
const T = (s) => {
  if (!langZh || !s) return s;
  s = String(s);
  let v = langDone.get(s);
  if (v === undefined) {
    if (langDone.size > 3000) langDone.clear();
    langDone.set(s, v = langText(langZh, s));
  }
  return v;
};
const langWanted = () => wantsChinese(langNow(), globalThis.navigator?.languages);
const langTake = (text) => { langZh = langTable(JSON.parse(text)); langDone.clear(); };
// the page's own markup: each text and tooltip in it, once. Kept with its English for a newer table
const langMarkup = [];
function langPage() {
  if (!langWanted()) return;
  document.documentElement.lang = "zh-Hant";
  document.title = T(document.title);
  const texts = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  for (let n; (n = texts.nextNode());) if (/[a-z]/i.test(n.data) && !/^(SCRIPT|STYLE)$/.test(n.parentNode.tagName)) langMarkup.push([n.data, "", (v) => { if (v === undefined) return n.data; n.data = v; }]);
  for (const el of document.body.querySelectorAll("[title],[aria-label],[placeholder]")) for (const k of ["title", "aria-label", "placeholder"]) {
    if (el.hasAttribute(k)) langMarkup.push([el.getAttribute(k), "", (v) => { if (v === undefined) return el.getAttribute(k); el.setAttribute(k, v); }]);
  }
  langDraw();
}
function langDraw() {
  for (const m of langMarkup) {
    const [en, was, at] = m, core = en.trim(), zh = T(core);
    if (at() !== (was || en)) continue;      // the page has put something else there
    at(m[1] = zh === core ? en : zh);
  }
}
if (langWanted() && globalThis.document) {
  let had = "";
  try { had = localStorage.getItem("tabit-zh") || ""; if (had) langTake(had); } catch (e) { had = ""; }
  // the first table, or a newer one. With the first the page starts again: it drew itself in English
  fetch("zh-hant.json").then((r) => (r.ok ? r.text() : "")).then((text) => {
    if (!text || text === had) return;
    langTake(text);
    try {
      localStorage.setItem("tabit-zh", text);
      if (!had && localStorage.getItem("tabit-zh") === text) { location.reload(); return; }
    } catch (e) { /* no room: asked for each time */ }
    langDraw();
  }).catch(() => {});
}
// the open sheet says its language: a browser picks the letters' shapes by it
const langMark = () => { const box = $("sheet"); if (box) box.lang = langZh ? "zh-Hant" : "en"; };
// a group with no name of its own is called by its colour
const groupName = (n) => (/^(Red|Orange|Yellow|Green|Teal|Cyan|Blue|Indigo|Purple|Pink|Gray|White|Brown)$/.test(n) ? T(n) : n);
window.tabitLang = { T, groupName, chinese: () => !!langZh, mark: langMark, page: langPage };

const SET_LABELS = {
  ai_use_tmux: "New AI tabs run in tmux",
  ai_claude_bypass: "New Claude tabs skip every permission question (bypass)",
  ai_fresh_on_restore: "New AI tabs do not resume when tabit reopens",
};
const HOST_LABELS = {
  ai_notify: "Show a message on the computer when an agent finishes or needs you",
  ai_sleep_on_pressure: "Memory low: put idle AI tabs to sleep, longest idle first",
  update_check: "Look for a new version once a week",
  chat_computers: "Show the chats of my other computers (same Tailscale account)",
};
const HERE_LABELS = {
  remote_files: "Files and notes can be opened from the phone",
  remote_desk: "The desktop can be seen and used from the phone",
};
const ago = (at) => {
  const m = Math.max(0, Math.round((Date.now() / 1000 - at) / 60));
  return T(m < 1 ? "just now" : m < 60 ? `${m} min ago` : m < 1440 ? `${Math.round(m / 60)} h ago` : `${Math.round(m / 1440)} days ago`);
};
let setTimer = 0;
const fmtSize = (b) => b < 1024 ? `${b} B` : b < 1048576 ? `${(b / 1024).toFixed(1)} KB`
  : b < 1073741824 ? `${(b / 1048576).toFixed(1)} MB` : `${(b / 1073741824).toFixed(2)} GB`;
// text size: this browser's own choice, kept in it; both pages scale their
// fonts by --fs (not the terminal screen, which fits its own columns)
const TEXT_SIZES = [["S", 0.875], ["M", 1], ["L", 1.15], ["XL", 1.3], ["XXL", 1.5]];
const textSize = () => { try { return +localStorage.getItem("textsize") || 1; } catch (e) { return 1; } };
const options = (rows, now) => (rows.some(([id]) => id === now) ? rows : [...rows, [now, now]])
  .map(([id, name]) => `<option value="${esc(id)}"${id === now ? " selected" : ""}>${esc(T(name))}</option>`).join("");
/** The notes: shown or not, the AI that writes them, the daily tidy-up. */
function notesRows(kb) {
  if (!kb.ready) return `<div class="dim">${T("Not set up yet. On the computer: tabit's Settings › Knowledge › Set up…")}</div>`;
  const tick = (k, text, off) => `<label class="check"><input type="checkbox" data-k="${k}" data-again="1"${kb[k] ? " checked" : ""}${off ? " disabled" : ""}> <span>${text}</span></label>`;
  const pick = (k, rows, what) => `<select data-k="${k}" data-again="1" aria-label="${T(what)}" style="flex:1 1 120px;min-width:0;width:auto">${options(rows, kb[k])}</select>`;
  const line = (label, rest) => `<div class="pathline" style="flex-wrap:wrap"><span style="flex:none;white-space:nowrap;min-width:76px">${T(label)}</span>${rest}</div>`;
  const of = (id) => kb.who.find((w) => w.id === id) || { write: [], tidy: [] };
  const who = kb.who.map((w) => [w.id, w.name]);
  const did = (l, bad) => l ? `<div class="${bad ? "err" : "dim"}">${esc(ago(l.at))}${langZh ? "，" : ", "}${esc(l.by)}${langZh ? "：" : ": "}${esc(T(l.said))}</div>` : "";
  let rows = tick("kb_on", `${T("Show my notes in tabit")} <i class="dim">${esc(kb.dir)}</i>`) +
    tick("kb_ai", T("An AI adds notes when a conversation rests (at most 12 a day; uses tokens)"), !kb.kb_on);
  if (kb.kb_on && kb.kb_ai) rows += line("Written by", pick("kb_ai_account", who, "who writes the notes") + pick("kb_ai_model", of(kb.kb_ai_account).write, "model")) + did(kb.wrote);
  if (kb.tidy.has) {
    rows += tick("kb_tidy", T("An AI tidies them every day at 06:00, longer on Sunday (runs setup/kb_organize.sh in your notes with full access; uses tokens)"), !kb.kb_on);
    if (kb.kb_on && kb.kb_tidy) {
      const models = of(kb.kb_tidy_account).tidy;
      rows += line("Tidied by", pick("kb_tidy_account", who, "who tidies the notes") + pick("kb_tidy_model", models, "model on weekdays")) +
        line("on Sunday", pick("kb_tidy_big", models, "model on Sunday") + `<button id="stidy"${kb.tidy.runs ? " disabled" : ""}>${T(kb.tidy.runs ? "Tidying…" : "Tidy now")}</button>`) + did(kb.tidy.last, kb.tidy.last && !kb.tidy.last.ok);
    }
  }
  return rows;
}
const setTextSize = (v) => {
  document.documentElement.style.setProperty("--fs", String(v));
  try { if (v === 1) localStorage.removeItem("textsize"); else localStorage.setItem("textsize", String(v)); } catch (e) {}
};
setTextSize(textSize());
const sizeChips = () => TEXT_SIZES.map(([name, v]) =>
  `<button type="button" data-fs="${v}"${v === textSize() ? ' class="sel"' : ""}>${name}</button>`).join("");
async function admin(op, body) {
  const res = await fetch(`api/admin/${op}`, {
    method: "POST", headers: { "Content-Type": "application/json", "X-Tabit": "1" },
    body: JSON.stringify(body || {}),
  });
  const out = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(out.error || `HTTP ${res.status}`);
  return out;
}
function settingsMsg(text, err) {
  const m = $("smsg");
  if (m) { m.textContent = T(text || ""); m.className = err ? "err" : "smsg"; }
}
// what an account button could not do, and where to say so: right under that
// row, for the end of the sheet is out of sight there
let refused = null;
const acctLine = (c, n) => [...$("sbody").querySelectorAll(".slogin")].find((b) => b.dataset.c === c && b.dataset.n === n)?.closest(".acct");
function showRefused() {
  if (!refused) return;
  const line = refused.at();
  if (!line) { settingsMsg(refused.text, true); return; }
  const m = document.createElement("div");
  m.className = "err"; m.setAttribute("role", "alert"); m.textContent = T(refused.text);
  m.style.cssText = "border-top:0;min-height:0;padding-top:0;scroll-margin:90px 0";   // part of its row; clear of Close
  line.after(m);
  if (!refused.seen) m.scrollIntoView({ block: "nearest" });   // once: a page that asks again must not jump
  refused.seen = true;
}
window.openTabitSettings = (sheet, close) => {
  refused = null;
  sheet(`<h3>${T("Settings")}</h3><div class="shead">${T("Text size (this browser)")}</div><div class="sgrp"><div class="tsize" id="sfs">${sizeChips()}</div>
      <div class="pathline"><label for="slang">${T("Language")}</label><select id="slang">${options(LANGS, langNow())}</select></div></div>
    <div id="sbody" class="dim">${T("Loading…")}</div><div id="smsg" class="smsg"></div>
    <div class="row"><button id="sclose" type="button">${T("Close")}</button></div>`);
  langMark();
  for (const b of $("sfs").querySelectorAll("button")) b.onclick = () => {
    setTextSize(+b.dataset.fs);
    for (const x of $("sfs").querySelectorAll("button")) x.classList.toggle("sel", x === b);
  };
  $("sclose").onclick = () => { clearTimeout(setTimer); close(); };
  $("slang").onchange = () => {              // the whole page again, in that language, and this sheet
    try { if ($("slang").value) localStorage.setItem("tabit-lang", $("slang").value); else localStorage.removeItem("tabit-lang"); } catch (e) { /* this page only */ }
    try { sessionStorage.setItem("tabit-set", "1"); } catch (e) { /* the page only */ }
    location.reload();
  };
  drawSettings();
}
async function drawSettings() {
  clearTimeout(setTimer);
  if (!$("sbody") || !$("sbody").offsetParent) return;   // closed, hidden, or another sheet now
  let st;
  try {
    const res = await fetch("api/admin/state", { cache: "no-store" });
    // a tabit older than this page answers 404 in plain text
    if (res.status === 404) {
      $("sbody").textContent = "";
      settingsMsg("The tabit running now is older than this page. Restart tabit at the computer first.", true);
      return;
    }
    // typing is off: this will not change by asking again
    if (res.status === 403) {
      $("sbody").textContent = "";
      settingsMsg("The other settings need typing, which is off. On the computer: tabit's Settings › Remote › “Allow typing into tabs”.");
      return;
    }
    st = await res.json();
    if (!res.ok) throw new Error(st.error || `HTTP ${res.status}`);
  } catch (e) { settingsMsg(e.message || String(e), true); setTimer = setTimeout(drawSettings, 3000); return; }
  if (!$("sbody")) return;
  const lg = st.login, up = st.update;
  const busy = (lg && (lg.state === "starting" || lg.state === "waiting")) || (up && up.state === "running");
  const again = () => { if (busy) setTimer = setTimeout(drawSettings, 2000); };
  // a list that is open now would shut: a little later
  if (busy && document.activeElement?.tagName === "SELECT" && $("sbody").contains(document.activeElement)) { again(); return; }
  // a code half typed in survives the refresh: only the line under it moves
  const code = $("scode");
  if (code && lg && lg.state === "waiting" && (code.value || document.activeElement === code)) {
    $("slmsg").textContent = T(lg.msg || "");
    again();
    return;
  }
  const group = (title, rows) => `<div class="shead">${title}</div><div class="sgrp">${rows}</div>`;
  // the button is always there: whether a login still works cannot always be checked
  const acctRow = (a) => `<div class="acct"><span>${esc(a.name || T("Default"))}<i>${a.loggedIn
    ? esc(a.email || T("logged in")) + (a.plan ? ` · ${esc(a.plan)}` : "") + ({ expired: ` · <b class="err">${T("login expired")}</b>`, unknown: ` · ${T("not checked")}` }[a.login] || "") : T("not logged in")}</i></span><button class="slogin" data-c="${esc(a.cli || "claude")}" data-n="${esc(a.name)}">${
    T(a.loggedIn ? "Log in again" : "Log in")}</button>${a.name ? `<button class="sdel" data-c="${esc(a.cli || "claude")}" data-n="${esc(a.name)}" title="${T("Remove this account")}" aria-label="${T(`Remove account ${esc(a.name)}`)}">${BIN}</button>` : ""}</div>`;
  const PROG = { claude: "Claude", codex: "Codex" };
  const BIN = '<svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" style="display:block"><path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5"/></svg>';
  const progs = [...new Set(st.accounts.map((a) => a.cli || "claude"))];
  const lgName = lg ? (lg.cli === "codex" ? "Codex " : "") + (lg.account || T("Default")) : "";
  let login = "";
  if (lg && (lg.state === "starting" || lg.state === "waiting") && lg.cli === "codex") {
    // a device code: typed on the login page, and nothing comes back here
    login = `<div class="box"><b>${T(`Log in to ${esc(lgName)}`)}</b>${lg.url && lg.code
      ? `<a class="btnlink" href="${esc(lg.url)}" target="_blank" rel="noopener">${T("1. Open the login page")}</a>
        <label>${T("2. Type this code there")}</label><div class="scodeshow"><b>${esc(lg.code)}</b></div>
        <div class="dim">${T("This turns to ✓ by itself when you are done.")}</div>`
      : `<div class="dim">${T("Starting…")}</div>`}</div>`;
  } else if (lg && (lg.state === "starting" || lg.state === "waiting")) {
    login = `<div class="box"><b>${T(`Log in to ${esc(lgName)}`)}</b>${lg.url
      ? `<a class="btnlink" href="${esc(lg.url)}" target="_blank" rel="noopener">${T("1. Open the login page")}</a>
        <label for="scode">${T("2. Paste the code it shows")}</label>
        <input id="scode" autocapitalize="off" autocorrect="off" spellcheck="false">
        <div class="row"><button id="scodego" class="go">${T("Send code")}</button></div>`
      : `<div class="dim">${T("Starting…")}</div>`}<div id="slmsg" class="dim">${esc(T(lg.msg || ""))}</div></div>`;
  } else if (lg && lg.state === "done") {
    login = `<div class="dim">${T(`✓ ${esc(lgName)} logged in.`)}</div>`;
  } else if (lg && lg.state === "failed") {
    login = `<div class="err">${T(`Login stopped: ${esc(lg.msg || "")}`)}</div>`;
  }
  const ch = ["develop", "python"].includes(st.update_channel) ? st.update_channel : "stable";
  let upd = `<div class="pathline"><label for="supchan">${T("Release channel")}</label><select id="supchan">
      <option value="stable"${ch === "stable" ? " selected" : ""}>${T("Stable (official releases)")}</option>
      <option value="develop"${ch === "develop" ? " selected" : ""}>${T("Develop (includes pre-releases)")}</option>
      <option value="python"${ch === "python" ? " selected" : ""}>${T("Python (tabit 2, the previous version)")}</option>
    </select></div><div class="row"><button id="supcheck">${T("Check for updates")}</button></div><div id="supinfo"></div>`;
  if (up && up.state === "running") {
    upd = `<div class="dim">${T(`Updating to ${esc(up.latest)}… tabit restarts by itself when done.`)}</div>
      <pre class="slog">${esc((up.log || []).slice(-8).join("\n"))}</pre>`;
  } else if (up && up.state === "done") {
    upd = `<div class="dim">${T(`✓ Installed ${esc(up.latest)}. Restarting…`)}</div>`;
  } else if (up && up.state === "failed") {
    upd = `<div class="err">${T(`Update failed: ${esc(up.error)}`)}</div>${upd}`;
  }
  $("sbody").className = "";
  const adding = `<div class="pathline">${progs.length > 1 ? `<select id="snewcli">${progs.map((p) => `<option value="${p}">${PROG[p] || p}</option>`).join("")}</select>` : ""}<input id="snewacct" placeholder="${T("new account name, e.g. work")}" autocapitalize="off"
      autocorrect="off" spellcheck="false"><button id="saddacct">${T("Add")}</button></div>`;
  const checks = (labels, off) => Object.keys(labels).filter((k) => k in st.settings).map((k) => `<label class="check"><input type="checkbox" data-k="${k}"${
    st.settings[k] ? " checked" : ""}${off ? " disabled" : ""}> ${esc(T(labels[k]))}</label>`).join("");
  const host = checks(HOST_LABELS) + (st.settings.ai_notify_urgency ? `<div class="pathline"><label for="surg">${T("How loud that message is")}</label><select id="surg" data-k="ai_notify_urgency">${
    options([["critical", "Stays until you close it"], ["normal", "Normal"], ["low", "Quiet"]], st.settings.ai_notify_urgency)}</select></div>` : "");
  $("sbody").innerHTML = (st.kb ? group(T("Notes"), notesRows(st.kb)) : "") + group(T("AI defaults (new tabs)"), checks(SET_LABELS)) +
    progs.map((p) => group(T(`${PROG[p] || p} accounts`), st.accounts.filter((a) => (a.cli || "claude") === p).map(acctRow).join(""))).join("") +
    login + group(T("Add an account"), adding) +
    (st.uploads ? group(T("Uploads (photos and files sent from the pages, and Nearby)"),
      `<div class="dim">${T(`${fmtSize(st.uploads.bytes)} in ${st.uploads.files} files · ~/.local/share/tabit/uploads`)}</div>
      <div class="pathline"><label for="supauto">${T("Every hour, delete files older than").replace("自動刪除", "自\u2060動\u200b刪\u2060除")}</label>
        <input id="supdays" type="number" min="1" max="3650" inputmode="numeric" aria-label="${T("days")}" value="${st.uploads.keep_days}" style="flex:none;width:4.4em"><span>${T("days")}</span>
        <label class="check"><input type="checkbox" id="supauto"${st.uploads.auto ? " checked" : ""}></label></div>
      <div class="row"><button id="supclean">${T("Delete them now")}</button></div>`) : "") +
    (host ? group(T("On the computer"), host) : "") +
    ("remote_files" in st.settings ? group(T("What the phone may do") + (st.here ? "" : T(" (change it on the computer)")), checks(HERE_LABELS, !st.here)) : "") +
    group(`tabit ${esc(st.version)}`, upd) + `<div class="row"><button id="srestart">${T("Restart tabit")}</button></div>`;
  const run = async (fn, at) => {
    refused = null;
    try { await fn(); settingsMsg(""); } catch (e) {
      const text = e.message || String(e);
      if (at) { refused = { at, text }; settingsMsg(""); } else settingsMsg(text, true);
    }
    drawSettings();
  };
  showRefused();
  for (const c of $("sbody").querySelectorAll("[data-k]")) c.onchange = async () => {
    const tick = c.type === "checkbox";
    try { await admin("set", { [c.dataset.k]: tick ? c.checked : c.value }); settingsMsg("saved"); }
    catch (e) { if (tick) c.checked = !c.checked; settingsMsg(e.message || String(e), true); if (!tick) drawSettings(); }
    c.blur();
    if (c.dataset.again) drawSettings();       // what it opens or closes below it
  };
  if ($("stidy")) $("stidy").onclick = () => run(async () => {
    const res = await fetch("api/kb/tidy", { method: "POST", headers: { "Content-Type": "application/json", "X-Tabit": "1" }, body: "{}" });
    if (!res.ok) throw new Error((await res.json().catch(() => ({}))).error || `HTTP ${res.status}`);
  });
  if ($("supauto")) {
    const days = () => { const n = +$("supdays").value; return Number.isInteger(n) && n >= 1 && n <= 3650 ? n : 0; };
    const kept = st.uploads.keep_days;
    $("supauto").onchange = async () => {
      const on = $("supauto").checked, n = days();
      if (on && (!n || !confirm(T(`Delete files older than ${n} days now, and every hour from now on?`)))) {
        $("supauto").checked = false; if (!n) settingsMsg("days: a whole number, 1 to 3650", true); return;
      }
      try { await admin("set", on ? { uploads_auto_clean: true, uploads_keep_days: n } : { uploads_auto_clean: false }); settingsMsg("saved"); }
      catch (e) { $("supauto").checked = !on; settingsMsg(e.message || String(e), true); }
      drawSettings();
    };
    $("supdays").onchange = async () => {
      const n = days();
      if (!n) { $("supdays").value = kept; settingsMsg("days: a whole number, 1 to 3650", true); return; }
      if ($("supauto").checked && n < kept && !confirm(T(`Files older than ${n} days are deleted now. Go on?`))) { $("supdays").value = kept; return; }
      try { await admin("set", { uploads_keep_days: n }); settingsMsg("saved"); }
      catch (e) { $("supdays").value = kept; settingsMsg(e.message || String(e), true); }
      drawSettings();
    };
    $("supclean").onclick = async () => {
      const n = days();
      if (!n) { settingsMsg("days: a whole number, 1 to 3650", true); return; }
      if (!confirm(T(`Delete uploads older than ${n} days now?\n\nChats that show them can no longer open them.`))) return;
      try {
        const r = await admin("uploads-clean", { days: n });
        settingsMsg(r.deleted.files ? `Deleted ${r.deleted.files} files (${fmtSize(r.deleted.bytes)}).` : `Nothing older than ${n} days.`);
      } catch (e) { settingsMsg(e.message || String(e), true); }
      drawSettings();
    };
  }
  for (const b of $("sbody").querySelectorAll(".slogin")) b.onclick = () => run(() => admin("login-start", { cli: b.dataset.c, name: b.dataset.n }), () => acctLine(b.dataset.c, b.dataset.n));
  for (const b of $("sbody").querySelectorAll(".sdel")) b.onclick = () => {
    if (!confirm(T(`Remove the ${PROG[b.dataset.c] || b.dataset.c} account “${b.dataset.n}”?\n\nThis computer forgets its login. Conversations and settings stay: they are shared.`))) return;
    run(() => admin("account-remove", { cli: b.dataset.c, name: b.dataset.n }), () => acctLine(b.dataset.c, b.dataset.n));
  };
  $("saddacct").onclick = () => run(() => admin("account-add", { cli: $("snewcli") ? $("snewcli").value : "claude", name: $("snewacct").value.trim() }), () => $("saddacct")?.closest(".pathline"));
  if ($("scodego")) $("scodego").onclick = () => run(() => admin("login-code", { code: $("scode").value.trim() }));
  if ($("supchan")) $("supchan").onchange = async () => {
    const val = $("supchan").value;
    $("supinfo").innerHTML = "";
    try { await admin("set", { update_channel: val }); settingsMsg("saved"); }
    catch (e) { settingsMsg(e.message || String(e), true); drawSettings(); }
  };
  if ($("supcheck")) $("supcheck").onclick = async () => {
    $("supinfo").innerHTML = `<div class="dim">${T("Checking…")}</div>`;
    try {
      const r = await admin("update-check");
      const ch = r.channel || ($("supchan") ? $("supchan").value : "stable");
      const canSwitch = !!(r.newer || r.downgrade || r.can_switch);
      if (r.newer) {
        $("supinfo").innerHTML = `<div class="dim">${T(`New (${esc(ch)}): <b>${esc(r.latest)}</b>`)}</div><div class="row"><button id="supgo" class="go">${T("Update now")}</button></div>`;
      } else if (canSwitch) {
        $("supinfo").innerHTML = `<div class="dim">${T(`Switch to ${esc(ch)}: <b>${esc(r.latest)}</b>`)}</div><div class="row"><button id="supgo" class="go">${T("Switch now")}</button></div>`;
      } else {
        $("supinfo").innerHTML = `<div class="dim">${T(`✓ ${esc(r.current)} is the newest (${esc(ch)}).`)}</div>`;
      }
      if ($("supgo")) $("supgo").onclick = () => {
        const verb = r.downgrade ? "Switch" : "Update";
        if (confirm(T(`${verb} to ${r.latest}?\n\ntabit restarts by itself when done: tabs outside tmux close.`))) run(() => admin("update"));
      };
    } catch (e) { $("supinfo").innerHTML = ""; settingsMsg(e.message || String(e), true); }
  };
  $("srestart").onclick = async () => {
    if (!confirm(T("Restart tabit?\n\nTabs outside tmux close and their programs stop. tmux tabs keep running."))) return;
    try { await admin("restart"); settingsMsg("restarting… this page comes back by itself"); }
    catch (e) { settingsMsg(e.message || String(e), true); }
  };
  again();
  if (!busy && st.kb && st.kb.tidy.runs) setTimer = setTimeout(tidyEnds, 5000);
}
/** Until the tidy-up ends, ask only for that: a redraw would take away what is being typed. */
async function tidyEnds() {
  if (!$("stidy") || !$("stidy").offsetParent) return;
  const r = await fetch("api/kb/state").catch(() => null);
  if (r && r.status === 403) { settingsMsg("Tidying… Open Settings again later for the result."); return; }   // this phone may not open files
  const st = r && r.ok ? await r.json().catch(() => null) : null;
  const f = document.activeElement, typing = f && $("sbody").contains(f) && /^(INPUT|SELECT)$/.test(f.tagName) && f.type !== "checkbox";
  if (st && st.tidy && !st.tidy.runs && !typing) drawSettings(); else setTimer = setTimeout(tidyEnds, 5000);
}
})();
