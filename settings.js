/* tabit's Settings sheet: AI defaults, Claude and Codex accounts, update, restart.
   The terminal view (remote.html) and Tabit Chat (chat.html) both load it and
   call openTabitSettings(sheet, close) with their own way to show and close a
   sheet; each page styles the markup.
   Only with typing from the phone on; Remote's own switches stay at the
   computer, so the phone can neither open more to itself nor lock itself out. */
"use strict";
(() => {
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const SET_LABELS = {
  ai_use_tmux: "New AI tabs run in tmux",
  ai_claude_bypass: "Claude starts in bypass (--dangerously-skip-permissions)",
  ai_fresh_on_restore: "New AI tabs start fresh after tabit reopens",
};
let setTimer = 0;
const fmtSize = (b) => b < 1024 ? `${b} B` : b < 1048576 ? `${(b / 1024).toFixed(1)} KB`
  : b < 1073741824 ? `${(b / 1048576).toFixed(1)} MB` : `${(b / 1073741824).toFixed(2)} GB`;
// text size: this browser's own choice, kept in it; both pages scale their
// fonts by --fs (not the terminal screen, which fits its own columns)
const TEXT_SIZES = [["S", 0.875], ["M", 1], ["L", 1.15], ["XL", 1.3], ["XXL", 1.5]];
const textSize = () => { try { return +localStorage.getItem("textsize") || 1; } catch (e) { return 1; } };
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
  if (m) { m.textContent = text || ""; m.className = err ? "err" : "smsg"; }
}
window.openTabitSettings = (sheet, close) => {
  sheet(`<h3>Settings</h3><div class="shead">Text size (this browser)</div><div class="sgrp"><div class="tsize" id="sfs">${sizeChips()}</div></div>
    <div id="sbody" class="dim">Loading…</div><div id="smsg" class="smsg"></div>
    <div class="row"><button id="sclose" type="button">Close</button></div>`);
  for (const b of $("sfs").querySelectorAll("button")) b.onclick = () => {
    setTextSize(+b.dataset.fs);
    for (const x of $("sfs").querySelectorAll("button")) x.classList.toggle("sel", x === b);
  };
  $("sclose").onclick = () => { clearTimeout(setTimer); close(); };
  drawSettings();
};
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
    st = await res.json();
    if (!res.ok) throw new Error(st.error || `HTTP ${res.status}`);
  } catch (e) { settingsMsg(e.message || String(e), true); setTimer = setTimeout(drawSettings, 3000); return; }
  if (!$("sbody")) return;
  const lg = st.login, up = st.update;
  const busy = (lg && (lg.state === "starting" || lg.state === "waiting")) || (up && up.state === "running");
  const again = () => { if (busy) setTimer = setTimeout(drawSettings, 2000); };
  // a code half typed in survives the refresh: only the line under it moves
  const code = $("scode");
  if (code && lg && lg.state === "waiting" && (code.value || document.activeElement === code)) {
    $("slmsg").textContent = lg.msg || "";
    again();
    return;
  }
  const group = (title, rows) => `<div class="shead">${title}</div><div class="sgrp">${rows}</div>`;
  const acctRow = (a) => `<div class="acct"><span>${esc(a.name || "Default")}<i>${a.loggedIn
    ? esc(a.email || "logged in") + (a.plan ? ` · ${esc(a.plan)}` : "") : "not logged in"}</i></span>${a.loggedIn
    ? "" : `<button class="slogin" data-c="${esc(a.cli || "claude")}" data-n="${esc(a.name)}">Log in</button>`}</div>`;
  const PROG = { claude: "Claude", codex: "Codex" };
  const progs = [...new Set(st.accounts.map((a) => a.cli || "claude"))];
  const lgName = lg ? (lg.cli === "codex" ? "Codex " : "") + (lg.account || "Default") : "";
  let login = "";
  if (lg && (lg.state === "starting" || lg.state === "waiting") && lg.cli === "codex") {
    // a device code: typed on the login page, and nothing comes back here
    login = `<div class="box"><b>Log in to ${esc(lgName)}</b>${lg.url && lg.code
      ? `<a class="btnlink" href="${esc(lg.url)}" target="_blank" rel="noopener">1. Open the login page</a>
        <label>2. Type this code there</label><div class="scodeshow"><b>${esc(lg.code)}</b></div>
        <div class="dim">This turns to ✓ by itself when you are done.</div>`
      : `<div class="dim">Starting…</div>`}</div>`;
  } else if (lg && (lg.state === "starting" || lg.state === "waiting")) {
    login = `<div class="box"><b>Log in to ${esc(lgName)}</b>${lg.url
      ? `<a class="btnlink" href="${esc(lg.url)}" target="_blank" rel="noopener">1. Open the login page</a>
        <label for="scode">2. Paste the code it shows</label>
        <input id="scode" autocapitalize="off" autocorrect="off" spellcheck="false">
        <div class="row"><button id="scodego" class="go">Send code</button></div>`
      : `<div class="dim">Starting…</div>`}<div id="slmsg" class="dim">${esc(lg.msg || "")}</div></div>`;
  } else if (lg && lg.state === "done") {
    login = `<div class="dim">✓ ${esc(lgName)} logged in.</div>`;
  } else if (lg && lg.state === "failed") {
    login = `<div class="err">Login stopped: ${esc(lg.msg || "")}</div>`;
  }
  const ch = ["develop", "python"].includes(st.update_channel) ? st.update_channel : "stable";
  let upd = `<div class="pathline"><label for="supchan">Channel</label><select id="supchan">
      <option value="stable"${ch === "stable" ? " selected" : ""}>Stable (official releases)</option>
      <option value="develop"${ch === "develop" ? " selected" : ""}>Develop (includes pre-releases)</option>
      <option value="python"${ch === "python" ? " selected" : ""}>Python (tabit 2, the previous version)</option>
    </select></div><div class="row"><button id="supcheck">Check for updates</button></div><div id="supinfo"></div>`;
  if (up && up.state === "running") {
    upd = `<div class="dim">Updating to ${esc(up.latest)}… tabit restarts by itself when done.</div>
      <pre class="slog">${esc((up.log || []).slice(-8).join("\n"))}</pre>`;
  } else if (up && up.state === "done") {
    upd = `<div class="dim">✓ Installed ${esc(up.latest)}. Restarting…</div>`;
  } else if (up && up.state === "failed") {
    upd = `<div class="err">Update failed: ${esc(up.error)}</div>${upd}`;
  }
  $("sbody").className = "";
  const adding = `<div class="pathline">${progs.length > 1 ? `<select id="snewcli">${progs.map((p) => `<option value="${p}">${PROG[p] || p}</option>`).join("")}</select>` : ""}<input id="snewacct" placeholder="new account name, e.g. work" autocapitalize="off"
      autocorrect="off" spellcheck="false"><button id="saddacct">Add</button></div>`;
  $("sbody").innerHTML = group("AI defaults (new tabs)", Object.keys(SET_LABELS).map((k) => `<label class="check"><input type="checkbox" data-k="${k}"${
      st.settings[k] ? " checked" : ""}> ${esc(SET_LABELS[k])}</label>`).join("")) +
    progs.map((p) => group(`${PROG[p] || p} accounts`, st.accounts.filter((a) => (a.cli || "claude") === p).map(acctRow).join(""))).join("") +
    login + group("Add an account", adding) +
    (st.uploads ? group("Uploads (photos and files sent from the pages, and Nearby)",
      `<div class="dim">${fmtSize(st.uploads.bytes)} in ${st.uploads.files} files, ${st.uploads.days} days · ~/.local/share/tabit/uploads</div>
      <div class="pathline"><label for="supauto">Every hour, delete files older than</label>
        <input id="supdays" type="number" min="1" max="3650" inputmode="numeric" aria-label="days" value="${st.uploads.keep_days}" style="flex:none;width:4.4em"><span>days</span>
        <label class="check"><input type="checkbox" id="supauto"${st.uploads.auto ? " checked" : ""}></label></div>
      <div class="row"><button id="supclean">Delete them now</button></div>`) : "") +
    group(`tabit ${esc(st.version)}`, upd) + `<div class="row"><button id="srestart">Restart tabit</button></div>`;
  const run = async (fn) => {
    try { await fn(); settingsMsg(""); } catch (e) { settingsMsg(e.message || String(e), true); }
    drawSettings();
  };
  for (const c of $("sbody").querySelectorAll("input[data-k]")) c.onchange = async () => {
    try { await admin("set", { [c.dataset.k]: c.checked }); settingsMsg("saved"); }
    catch (e) { c.checked = !c.checked; settingsMsg(e.message || String(e), true); }
  };
  if ($("supauto")) {
    const days = () => { const n = +$("supdays").value; return Number.isInteger(n) && n >= 1 && n <= 3650 ? n : 0; };
    const kept = st.uploads.keep_days;
    $("supauto").onchange = async () => {
      const on = $("supauto").checked, n = days();
      if (on && (!n || !confirm(`Delete files older than ${n} days now, and every hour from now on?`))) {
        $("supauto").checked = false; if (!n) settingsMsg("days: a whole number, 1 to 3650", true); return;
      }
      try { await admin("set", on ? { uploads_auto_clean: true, uploads_keep_days: n } : { uploads_auto_clean: false }); settingsMsg("saved"); }
      catch (e) { $("supauto").checked = !on; settingsMsg(e.message || String(e), true); }
      drawSettings();
    };
    $("supdays").onchange = async () => {
      const n = days();
      if (!n) { $("supdays").value = kept; settingsMsg("days: a whole number, 1 to 3650", true); return; }
      if ($("supauto").checked && n < kept && !confirm(`Files older than ${n} days are deleted now. Go on?`)) { $("supdays").value = kept; return; }
      try { await admin("set", { uploads_keep_days: n }); settingsMsg("saved"); }
      catch (e) { $("supdays").value = kept; settingsMsg(e.message || String(e), true); }
      drawSettings();
    };
    $("supclean").onclick = async () => {
      const n = days();
      if (!n) { settingsMsg("days: a whole number, 1 to 3650", true); return; }
      if (!confirm(`Delete uploads older than ${n} days now?\n\nChats that show them can no longer open them.`)) return;
      try {
        const r = await admin("uploads-clean", { days: n });
        settingsMsg(r.deleted.files ? `Deleted ${r.deleted.files} files (${fmtSize(r.deleted.bytes)}).` : `Nothing older than ${n} days.`);
      } catch (e) { settingsMsg(e.message || String(e), true); }
      drawSettings();
    };
  }
  for (const b of $("sbody").querySelectorAll(".slogin")) b.onclick = () => run(() => admin("login-start", { cli: b.dataset.c, name: b.dataset.n }));
  $("saddacct").onclick = () => run(() => admin("account-add", { cli: $("snewcli") ? $("snewcli").value : "claude", name: $("snewacct").value.trim() }));
  if ($("scodego")) $("scodego").onclick = () => run(() => admin("login-code", { code: $("scode").value.trim() }));
  if ($("supchan")) $("supchan").onchange = async () => {
    const val = $("supchan").value;
    $("supinfo").innerHTML = "";
    try { await admin("set", { update_channel: val }); settingsMsg("saved"); }
    catch (e) { settingsMsg(e.message || String(e), true); drawSettings(); }
  };
  if ($("supcheck")) $("supcheck").onclick = async () => {
    $("supinfo").innerHTML = `<div class="dim">Checking…</div>`;
    try {
      const r = await admin("update-check");
      const ch = r.channel || ($("supchan") ? $("supchan").value : "stable");
      const canSwitch = !!(r.newer || r.downgrade || r.can_switch);
      if (r.newer) {
        $("supinfo").innerHTML = `<div class="dim">New (${esc(ch)}): <b>${esc(r.latest)}</b></div><div class="row"><button id="supgo" class="go">Update now</button></div>`;
      } else if (canSwitch) {
        $("supinfo").innerHTML = `<div class="dim">Switch to ${esc(ch)}: <b>${esc(r.latest)}</b></div><div class="row"><button id="supgo" class="go">Switch now</button></div>`;
      } else {
        $("supinfo").innerHTML = `<div class="dim">✓ ${esc(r.current)} is the newest (${esc(ch)}).</div>`;
      }
      if ($("supgo")) $("supgo").onclick = () => {
        const verb = r.downgrade ? "Switch" : "Update";
        if (confirm(`${verb} to ${r.latest}?\n\ntabit restarts by itself when done: tabs outside tmux close.`)) run(() => admin("update"));
      };
    } catch (e) { $("supinfo").innerHTML = ""; settingsMsg(e.message || String(e), true); }
  };
  $("srestart").onclick = async () => {
    if (!confirm("Restart tabit?\n\nTabs outside tmux close and their programs stop. tmux tabs keep running.")) return;
    try { await admin("restart"); settingsMsg("restarting… this page comes back by itself"); }
    catch (e) { settingsMsg(e.message || String(e), true); }
  };
  again();
}
})();
