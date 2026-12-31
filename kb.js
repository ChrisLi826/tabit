// tabit's knowledge base page. Titles, tags, paths and snippets come from
// notes that may hold text from anywhere: they go in as text, never as HTML.
// Only a note's own body and facts are HTML, made and escaped by tabit.
"use strict";
const T = tabitLang.T;       // settings.js: each text goes through it where it is shown
tabitLang.page();
const $ = (id) => document.getElementById(id);
const el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text !== undefined) e.textContent = text; return e; };
const svg = (d) => `<svg class="i" viewBox="0 0 24 24" aria-hidden="true">${d}</svg>`;
const ICON = {
  back: svg('<path d="M15 5l-7 7 7 7"/>'),
  pen: svg('<path d="M4 20l1-4L16 5l3 3L8 19l-4 1z"/>'),
  plus: svg('<path d="M12 5v14M5 12h14"/>'),
  map: svg('<circle cx="6" cy="7" r="2.5"/><circle cx="18" cy="6" r="2.5"/><circle cx="12" cy="18" r="2.5"/><path d="M8.4 7l7-.7M7.2 9.2l3.6 6.6M16.8 8.2l-3.6 7.6"/>'),
  sync: svg('<path d="M20 11a8 8 0 0 0-14.5-3.5L4 9M4 4v5h5M4 13a8 8 0 0 0 14.5 3.5L20 15M20 20v-5h-5"/>'),
  chat: svg('<path d="M4 5h16v11H8l-4 4V5z"/>'),
  find: svg('<circle cx="11" cy="11" r="6"/><path d="M20 20l-4.5-4.5"/>'),
  sun: svg('<circle cx="12" cy="12" r="4"/><path d="M12 3v2M12 19v2M3 12h2M19 12h2M5.6 5.6L7 7M17 17l1.4 1.4M5.6 18.4L7 17M17 7l1.4-1.4"/>'),
  moon: svg('<path d="M20 14.5A8.5 8.5 0 0 1 9.5 4a8.5 8.5 0 1 0 10.5 10.5z"/>'),
};
const store = { get(k) { try { return localStorage.getItem(k); } catch (_e) { return null; } }, set(k, v) { try { localStorage.setItem(k, v); } catch (_e) { /* a private window */ } }, del(k) { try { localStorage.removeItem(k); } catch (_e) { /* the same */ } } };
const wide = () => innerWidth > 760;

let notes = [], byPath = new Map(), listHash = "-";
let cur = null;            // the open note's answer
let st = {};               // git and what this page may do
let kind = store.get("tabit-kb-kind") || "dirs", tag = "", word = "", hits = null;
let openDirs = new Set(JSON.parse(store.get("tabit-kb-open") || "[]"));

async function api(path, opt) {
  const res = await fetch("api/kb/" + path, opt);
  if (res.status === 204) return null;
  const out = await res.json().catch(() => ({}));
  if (!res.ok) throw Object.assign(new Error(out.error || `tabit answered ${res.status}`), { status: res.status, held: out.held });
  if (path === "list") listHash = res.headers.get("X-Hash") || "-";
  return out;
}
const post = (path, body) => api(path, { method: "POST", headers: { "Content-Type": "application/json", "X-Tabit": "1" }, body: JSON.stringify(body || {}) });

let toastTimer = 0;
function toast(text, bad) {
  const t = $("toast");
  t.textContent = T(text); t.classList.toggle("bad", !!bad); t.hidden = false;
  clearTimeout(toastTimer); toastTimer = setTimeout(() => { t.hidden = true; }, bad ? 9000 : 3500);
}

// ---- the list on the left
const dirOf = (p) => p.includes("/") ? p.slice(0, p.lastIndexOf("/")) : "";
const nameOf = (p) => p.slice(p.lastIndexOf("/") + 1);
const link = (p) => "#n/" + encodeURIComponent(p);
function when(sec) {
  const d = new Date(sec * 1000), days = Math.floor((new Date().setHours(0, 0, 0, 0) - new Date(d).setHours(0, 0, 0, 0)) / 864e5);
  if (days <= 0) return T("today");
  if (days === 1) return T("yesterday");
  if (days < 7) return T(days + " days ago");
  return d.toLocaleDateString("sv-SE");       // 2026-12-23
}
function noteRow(i, sub, depth) {
  const n = notes[i], b = el("button", "row" + (sub === undefined ? "" : " two") + (cur && cur.p === n.p ? " on" : ""));
  b.type = "button"; b.dataset.p = n.p; b.title = n.p;
  if (depth) b.style.setProperty("--in", depth);
  b.append(el("span", "t", n.t));
  if (sub !== undefined) { const s = el("span", "s"); marked(s, sub); b.append(s); }
  b.onclick = () => go(n.p);
  return b;
}
const wordsRe = (words) => words?.length ? new RegExp("(" + [...words].sort((a, b) => b.length - a.length).map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|") + ")", "ig") : null;
/** Plain text with the searched words marked. */
function marked(box, text) {
  const re = hits === null ? null : wordsRe(hits.words);
  if (!re) { box.textContent = text; return; }
  for (const [k, part] of text.split(re).entries()) box.append(k % 2 ? el("mark", "", part) : part);
}
let byStem = new Map();
const stemOf = (p) => nameOf(p).replace(/\.(md|markdown)$/i, "").toLowerCase();
/** One line of Markdown as words; a link says its note's title. */
const plain = (s) => s.replace(/!?\[\[([^\]|]+)(?:\|([^\]]+))?\]\]/g, (_m, to, say) => say || notes[byStem.get(stemOf(to.split("#")[0].trim()))]?.t || to).replace(/\[([^\]]+)\]\([^)]*\)/g, "$1").replace(/\*\*|__|`|^[\s>*#|-]+/g, "").trim();
const dated = (n) => /^\d{4}-\d\d/.test(nameOf(n.p));

function drawDirs(box) {
  const tree = { dirs: new Map(), notes: [], n: 0 };
  notes.forEach((n, i) => {
    let at = tree;
    at.n++;
    for (const d of dirOf(n.p).split("/").filter(Boolean)) {
      if (!at.dirs.has(d)) at.dirs.set(d, { dirs: new Map(), notes: [], n: 0 });
      at = at.dirs.get(d); at.n++;
    }
    at.notes.push(i);
  });
  const draw = (at, path, depth) => {
    for (const [name, sub] of [...at.dirs].sort((a, b) => a[0].localeCompare(b[0]))) {
      const full = path ? path + "/" + name : name, open = openDirs.has(full);
      const b = el("button", "row dir" + (open ? " open" : ""));
      b.type = "button"; b.dataset.d = full; b.setAttribute("aria-expanded", open);
      b.style.setProperty("--in", depth);
      b.append(el("span", "t", name), el("span", "n", sub.n));
      b.onclick = () => fold(full, open);
      box.append(b);
      if (open) draw(sub, full, depth + 1);
    }
    // names with a date: the newest first, below the others
    at.notes.sort((a, b) => dated(notes[a]) - dated(notes[b]) || (dated(notes[a]) ? notes[b].p.localeCompare(notes[a].p) : notes[a].t.localeCompare(notes[b].t)));
    for (const i of at.notes) box.append(noteRow(i, undefined, depth + (depth ? 1 : 0)));
  };
  draw(tree, "", 0);
}
// ---- topics: the pages that sort the other notes, as tiles; one topic as
// its pages, their headings and the notes below them
let topics = null, topic = "", partOf = new Map();   // null: not asked yet
const topicKey = (p) => p.startsWith("topics/") ? p.split("/").slice(0, 2).join("/") : p;
const shortTitle = (t) => t.replace(/\s+[\u2014\u2013-]+\s+[^\u2014\u2013]*(\u7e3d\u89bd|overview)[^\u2014\u2013]*$/i, "");
async function loadTopics() {
  let out;
  try { out = await api("topics"); } catch (_e) { out = topics || []; }
  topics = out.filter((t) => byPath.has(t.p));
  partOf = new Map();
  for (const t of topics) for (const part of t.parts) for (const p of part.o) {
    if (!partOf.has(p)) partOf.set(p, []);
    if (!partOf.get(p).some((x) => x.p === t.p)) partOf.get(p).push({ p: t.p, h: part.h });
  }
  const b = $("kinds").querySelector('[data-k="topics"]');
  b.hidden = !topics.length;
  if (topics.length && !store.get("tabit-kb-kind") && kind === "dirs") kind = "topics";
  if (!topics.length && kind === "topics") kind = "dirs";
  drawList(); if (cur) drawPartOf();
  if (location.hash.startsWith("#map")) openMap();
}
/** The groups of pages: their first page, how many notes, how many are new. */
function topicGroups() {
  const of = new Map();
  for (const t of topics || []) { const k = topicKey(t.p); if (!of.has(k)) of.set(k, []); of.get(k).push(t); }
  const week = Date.now() / 1000 - 7 * 86400;
  return [...of].map(([k, pages]) => {
    const size = (t) => t.parts.reduce((n, p) => n + p.o.length, 0);
    pages.sort((a, b) => /overview|readme|index/i.test(nameOf(b.p)) - /overview|readme|index/i.test(nameOf(a.p)) || dirOf(a.p).length - dirOf(b.p).length || a.p.localeCompare(b.p));
    const all = new Set(pages.flatMap((t) => t.parts.flatMap((p) => p.o)).filter((p) => byPath.has(p) && !topics.some((t) => t.p === p)));
    return { k, pages, size, n: all.size, fresh: [...all].filter((p) => notes[byPath.get(p)].m > week).length, t: shortTitle(notes[byPath.get(pages[0].p)].t) };
  }).sort((a, b) => b.n - a.n);
}
/** One colour per topic, the same everywhere. White text is readable on all of them. */
const COLORS = ["#0b63b0", "#1b7a3d", "#7a3fb5", "#00747a", "#b3243f", "#9a5200", "#a3237f", "#4a5a6a"];
function colorOf(k) {
  const all = [...new Set(topics.map((t) => topicKey(t.p)))].sort();
  return COLORS[Math.max(0, all.indexOf(k)) % COLORS.length];
}
function drawTopics(box) {
  const groups = topicGroups(), g = groups.find((x) => x.k === topic);
  if (!g) {
    topic = "";
    const tiles = el("div", "tiles");
    for (const x of groups) {
      const b = el("button", "tile"); b.type = "button"; b.style.setProperty("--blk", colorOf(x.k));
      b.append(el("span", "t", x.t), el("span", "n", T(`${x.n} note${x.n === 1 ? "" : "s"}${x.fresh ? `, ${x.fresh} changed this week` : ""}`)));
      b.onclick = () => { topic = x.k; drawList(); $("list").scrollTop = 0; };
      tiles.append(b);
    }
    box.append(tiles);
    const read = JSON.parse(store.get("tabit-kb-read") || "[]").filter((p) => byPath.has(p)).slice(0, 6);
    if (read.length) box.append(el("div", "part", T("Opened last")));
    for (const p of read) box.append(noteRow(byPath.get(p), topicsOf(p) || dirOf(p)));
    return;
  }
  const back = el("button", "row dir open"); back.type = "button"; back.title = T("all topics");
  back.append(el("span", "t", g.t), el("span", "n", g.n)); back.onclick = () => { topic = ""; drawList(); $("list").scrollTop = 0; };
  box.append(back);
  for (const t of g.pages) {
    const i = byPath.get(t.p), key = "t:" + t.p, open = openDirs.has(key), n = g.size(t);
    const b = el("button", "row dir" + (open ? " open" : "")); b.type = "button"; b.dataset.d = key; b.setAttribute("aria-expanded", open);
    b.style.setProperty("--in", 1); b.append(el("span", "t", shortTitle(notes[i].t)), el("span", "n", n)); b.title = notes[i].t;
    b.onclick = () => fold(key, open);
    box.append(b);
    if (!open) continue;
    const page = noteRow(i, undefined, 3); page.querySelector(".t").textContent = T("Read this page"); box.append(page);
    for (const part of t.parts) {
      if (part.h) { const h = el("button", "part"); h.type = "button"; h.style.paddingLeft = "50px"; h.textContent = part.h; h.onclick = () => go(t.p, anchorOf(part.h)); box.append(h); }
      for (const p of part.o) if (byPath.has(p)) { const r = noteRow(byPath.get(p), undefined, 3); r.classList.add("wrap"); box.append(r); }
    }
  }
}
/** As `anchor` in kb.rs. */
const anchorOf = (h) => [...h.trim().toLowerCase()].map((c) => /[\p{L}\p{N}_-]/u.test(c) ? c : c === " " ? "-" : "").join("");
const topicsOf = (p) => (partOf.get(p) || []).slice(0, 2).map((x) => shortTitle(notes[byPath.get(x.p)]?.t || "")).filter(Boolean).join(", ");
function drawPartOf() {
  const box = $("partof"), at = topics?.some((t) => t.p === cur.p) ? [] : (partOf.get(cur.p) || []).filter((x) => byPath.has(x.p)).slice(0, 3);
  box.hidden = !at.length;
  box.replaceChildren(T("Part of") + " ", ...at.flatMap((x, k) => {
    const a = el("a", "n", shortTitle(notes[byPath.get(x.p)].t) + (x.h ? " \u203a " + x.h : ""));
    a.dataset.p = x.p; a.dataset.h = x.h ? anchorOf(x.h) : ""; a.href = link(x.p);
    return k ? [", ", a] : [a];
  }));
}
function fold(key, open) {
  if (open) openDirs.delete(key); else openDirs.add(key);
  store.set("tabit-kb-open", JSON.stringify([...openDirs]));
  drawList();
  [...$("list").querySelectorAll(".row.dir")].find((r) => r.dataset.d === key)?.focus({ preventScroll: true });
}
function drawTags(box) {
  if (tag) {
    const b = el("button", "row dir open"); b.type = "button";
    const of = notes.flatMap((n, i) => n.g.includes(tag) ? [i] : []);
    b.append(el("span", "t", "#" + tag), el("span", "n", of.length));
    b.title = T("all tags"); b.onclick = () => { tag = ""; drawList(); };
    box.append(b);
    of.sort((a, b) => notes[b].m - notes[a].m);
    for (const i of of) box.append(noteRow(i, dirOf(notes[i].p) || when(notes[i].m)));
    return;
  }
  const count = new Map();
  for (const n of notes) for (const g of n.g) count.set(g, (count.get(g) || 0) + 1);
  if (!count.size) box.append(el("div", "say", T("No tags yet. A note has them in its first lines: tags: [one, two]")));
  for (const [g, n] of [...count].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))) {
    const b = el("button", "row"); b.type = "button";
    b.append(el("span", "t", "#" + g), el("span", "n", n));
    b.onclick = () => { tag = g; drawList(); $("list").scrollTop = 0; };
    box.append(b);
  }
}
function drawList() {
  const box = $("list"), top = box.scrollTop, part = document.createDocumentFragment();
  if (hits === null) for (const p of notes.length ? lostDrafts() : []) {
    const b = el("button", "row"); b.type = "button"; b.append(el("span", "t", T("Unsaved text of yours: " + nameOf(p)))); b.onclick = () => homeless(p);
    part.append(b);
  }
  if (hits !== null) {
    if (!hits.hits.length) part.append(el("div", "say", T("Nothing found. Try other words.")));
    const slips = Object.entries(hits.fixed || {});
    if (slips.length) part.append(el("div", "say", T("No note says " + slips.map(([a, b]) => `\u201c${a}\u201d: looked for \u201c${b}\u201d`).join(", "))));
    for (const h of hits.hits) {
      const i = byPath.get(h.p); if (i === undefined) continue;
      const place = h.h && plain(h.h) !== notes[i].t ? plain(h.h) + ": " : "", row = noteRow(i, place + plain(h.s) || dirOf(h.p));
      row.onclick = () => { wantWords = hits.words; go(h.p, h.h ? anchorOf(plain(h.h)) : ""); };
      part.append(row);
    }
    if (hits.all > hits.hits.length) part.append(el("div", "say", T(`${hits.all - hits.hits.length} more. Add a word to narrow it down.`)));
  } else if (!notes.length) part.append(el("div", "say", T("No notes here yet.")));
  else if (kind === "topics") drawTopics(part);
  else if (kind === "dirs") drawDirs(part);
  else if (kind === "tags") drawTags(part);
  else {
    // what the note keeper (kb_curator.rs) did last
    if (st.held?.length) part.append(el("div", "say bad", T(`Not sent: ${st.held.join(", ")} may hold a password or a key. Look at it, then press Sync.`)));
    if (st.tidy?.on && (st.tidy.runs || st.tidy.last)) part.append(el("div", "say ai" + (st.tidy.runs || st.tidy.last.ok ? "" : " bad"), T(st.tidy.runs ? "Being tidied now\u2026" : `Tidied by ${st.tidy.last.by}, ${when(st.tidy.last.at)}: ${st.tidy.last.said}`)));
    if (st.ai) part.append(el("div", "say ai", tabitLang.chinese() ? `${st.ai.by || "Claude"}，${when(st.ai.at)}：${T(st.ai.said)}` : `${st.ai.by || "Claude"}, ${when(st.ai.at)}: ${st.ai.said}`));
    for (const i of notes.map((_n, i) => i).sort((a, b) => notes[b].m - notes[a].m).slice(0, 100)) part.append(noteRow(i, when(notes[i].m) + (dirOf(notes[i].p) ? " \u00b7 " + dirOf(notes[i].p) : "")));
  }
  box.replaceChildren(part);
  box.scrollTop = top;
  for (const b of $("kinds").children) b.classList.toggle("on", hits === null && b.dataset.k === kind);
}
for (const b of $("kinds").children) b.onclick = () => { kind = b.dataset.k; store.set("tabit-kb-kind", kind); tag = topic = ""; clearFind(); $("list").scrollTop = 0; };

let findTimer = 0, findTurn = 0;
function clearFind() { clearTimeout(findTimer); findTurn++; $("find").value = word = ""; hits = null; drawList(); }
async function find() {
  word = $("find").value.trim();
  const turn = ++findTurn;
  if (!word) { hits = null; drawList(); return; }
  try {
    const out = await api("search?q=" + encodeURIComponent(word));
    if (turn !== findTurn) return;           // a later letter asked again
    hits = out; $("list").scrollTop = 0; drawList();
  } catch (e) { if (turn === findTurn) toast(e.message, true); }
}
$("find").oninput = () => { clearTimeout(findTimer); findTimer = setTimeout(find, 140); };
$("find").onkeydown = (e) => {
  if (e.isComposing) return;
  if (e.key === "Escape") { clearFind(); e.preventDefault(); }
  if (e.key === "Enter") { const r = $("list").querySelector(".row[data-p]"); if (r && hits) { r.click(); e.preventDefault(); } }
};
$("side").onkeydown = (e) => {
  if (e.isComposing || (e.key !== "ArrowDown" && e.key !== "ArrowUp")) return;
  const rows = [...$("list").querySelectorAll(".row")], at = rows.indexOf(document.activeElement);
  const to = e.key === "ArrowDown" ? at + 1 : at - 1;
  if (at < 0 && e.key === "ArrowUp") return;
  e.preventDefault();
  (to < 0 ? $("find") : rows[Math.min(to, rows.length - 1)])?.focus();
};
document.addEventListener("keydown", (e) => {
  const typing = /^(INPUT|TEXTAREA)$/.test(document.activeElement?.tagName || "");
  if ((e.key === "k" && (e.ctrlKey || e.metaKey)) || (e.key === "/" && !typing && !e.ctrlKey && !e.altKey)) {
    e.preventDefault();
    if (!wide()) location.hash = "";
    $("find").focus(); $("find").select();
  }
});

// ---- one note
function go(path, head) {
  wantHead = head || "";
  if (location.hash === link(path)) { if (cur && cur.p === path) { jump(wantHead); markWords(wantWords, wantHead); wantHead = ""; wantWords = null; } else openNote(path); }
  else location.hash = link(path);
}
let wantHead = "", wantWords = null, noteTurn = 0;
/** Mark the searched words in the note, and go to the first one below `head`. */
function markWords(words, head) {
  const body = $("body"), re = wordsRe(words);
  if (!re) return;
  for (const m of body.querySelectorAll("mark")) m.replaceWith(...m.childNodes);
  body.normalize();
  const walk = document.createTreeWalker(body, NodeFilter.SHOW_TEXT), texts = [];
  while (walk.nextNode()) texts.push(walk.currentNode);
  for (const t of texts) {
    const parts = t.data.split(re);
    if (parts.length > 1) t.replaceWith(...parts.map((x, k) => k % 2 ? el("mark", "", x) : x));
  }
  const h = head && [...body.querySelectorAll("[data-a]")].find((x) => x.dataset.a === head);
  const all = [...body.querySelectorAll("mark")], after = h ? all.filter((m) => h.compareDocumentPosition(m) & Node.DOCUMENT_POSITION_FOLLOWING && !h.contains(m)) : all;
  // the block with the most of the words, within the next few
  const score = (m) => new Set([...(m.closest("p, li, tr, pre, blockquote") || m).querySelectorAll("mark")].map((x) => x.textContent.toLowerCase())).size;
  const best = after.slice(0, 40).reduce((a, m) => (!a || score(m) > score(a) ? m : a), null);
  if (best) best.scrollIntoView({ block: "center" });
}
function jump(head) {
  const box = wide() && innerWidth > 1100 ? $("mid") : $("stage");
  const h = head && [...$("body").querySelectorAll("[data-a]")].find((x) => x.dataset.a === head);
  if (!h) { box.scrollTop = 0; return; }
  h.scrollIntoView({ block: "start" });
  h.classList.remove("flash"); void h.offsetWidth; h.classList.add("flash");
}
/** The links in a piece tabit made: real addresses, and the title to see. */
function wire(box) {
  for (const a of box.querySelectorAll("a.n")) {
    const i = byPath.get(a.dataset.p);
    a.href = link(a.dataset.p);
    if (i !== undefined) a.title = notes[i].t;
  }
}
document.addEventListener("click", (e) => {
  const a = e.target.closest?.("a.n, a.h");
  if (!a || e.ctrlKey || e.metaKey || e.shiftKey || e.button) return;
  e.preventDefault();
  if (a.classList.contains("h")) jump(a.dataset.h); else go(a.dataset.p, a.dataset.h);
});
async function openNote(path, quiet) {
  const turn = ++noteTurn;
  let n;
  try { n = await api("note?p=" + encodeURIComponent(path)); }
  catch (e) { if (turn === noteTurn) { if (!quiet) say(e.message); cur = null; drawHead(); } return; }
  if (turn !== noteTurn) return;
  // a note that came after our list was made has no place in it yet
  if ([path, ...n.back.map((b) => b.p)].some((p) => !byPath.has(p))) { await load(false); if (turn !== noteTurn) return; }
  n.i = byPath.get(path); n.back = n.back.filter((b) => byPath.has(b.p)).map((b) => ({ i: byPath.get(b.p), s: b.s }));
  const me = notes[n.i];
  if (!me) { say("that note is not here any more"); cur = null; drawHead(); return; }
  n.m = me.m;
  const same = quiet && cur && cur.p === path && cur.m === n.m && cur.html === n.html && JSON.stringify(cur.props) === JSON.stringify(n.props);
  cur = n;
  if (same) { drawRel(); return; }             // only who links here changed: the reader's place stays
  $("crumb").textContent = path;
  $("title").textContent = me.t;
  document.title = me.t + " \u00b7 " + $("name").dataset.kb;
  const facts = $("facts");
  facts.replaceChildren(el("span", "", when(me.m)));
  for (const g of me.g) {
    const b = el("button", "tag", "#" + g); b.type = "button";
    b.onclick = () => { kind = "tags"; tag = g; clearFind(); $("list").scrollTop = 0; if (!wide()) location.hash = ""; };
    facts.append(b);
  }
  if (draft.get(path)) {
    const b = el("button", "tag", T("unsaved text of yours")); b.type = "button"; b.onclick = () => { location.hash = "#e/" + encodeURIComponent(path); };
    facts.append(b);
  }
  const dl = $("props").querySelector("dl");
  dl.replaceChildren();
  for (const [k, v] of n.props) { const dd = el("dd"); dd.innerHTML = v; dl.append(el("dt", "", k), dd); }
  $("props").hidden = !n.props.length;
  const body = $("body");
  body.innerHTML = n.html;
  const first = body.firstElementChild;         // the title again
  if (first && first.tagName === "H1" && first.textContent.trim() === me.t.trim()) first.remove();
  for (const t of body.querySelectorAll("table")) { const w = el("div", "tw"); t.replaceWith(w); w.append(t); }
  wire(body); wire(dl); drawPartOf(); drawToc();
  drawRel();
  show("note"); drawHead();
  for (const r of $("list").querySelectorAll(".row[data-p]")) r.classList.toggle("on", r.dataset.p === path);
  if (!quiet) {
    jump(wantHead); markWords(wantWords, wantHead); wantHead = ""; wantWords = null;
    const read = JSON.parse(store.get("tabit-kb-read") || "[]").filter((p) => p !== path);
    store.set("tabit-kb-read", JSON.stringify([path, ...read].slice(0, 20)));
  }
}
/** The headings, on a screen too small to have them at the side. */
function drawToc() {
  const heads = [...$("body").querySelectorAll("h1, h2, h3")], box = $("toc");
  box.hidden = heads.length < 4 || innerWidth > 1100; box.open = false;
  if (box.hidden) return;
  const base = Math.min(...heads.map((h) => +h.tagName[1]));
  box.querySelector("div").replaceChildren(...heads.map((h) => {
    const b = el("button", "row"); b.type = "button"; b.style.setProperty("--in", +h.tagName[1] - base);
    b.append(el("span", "t", h.textContent)); b.onclick = () => jump(h.dataset.a);
    return b;
  }));
}
let near = null;
function drawRel() {
  const rel = $("rel"), me = notes[cur.i], box = document.createDocumentFragment();
  const around = [...new Set([...cur.back.map((b) => b.i), ...me.o])].filter((i) => !isHub(notes[i]));
  if (around.length) box.append(Object.assign(el("canvas"), { id: "near", title: T("the notes around this one; click one to open it") }));
  box.append(el("h2", "", T(`Linked from ${cur.back.length + cur.more || "no note"}`)));
  // a list of everything says the least: last
  for (const b of [...cur.back].sort((a, b) => isHub(notes[a.i]) - isHub(notes[b.i]))) box.append(noteRow(b.i, plain(b.s)));
  if (cur.more) box.append(el("div", "say", T(`and ${cur.more} more`)));
  if (me.o.length) box.append(el("h2", "", T(`Links to ${me.o.length}`)));
  for (const i of me.o) box.append(noteRow(i));
  const heads = [...$("body").querySelectorAll("h1, h2, h3")];
  if (heads.length > 2 && innerWidth > 1100) {
    box.append(el("h2", "", T("On this page")));
    const base = Math.min(...heads.map((h) => +h.tagName[1]));
    for (const h of heads) {
      const b = el("button", "row"); b.type = "button"; b.style.setProperty("--in", +h.tagName[1] - base);
      b.append(el("span", "t", h.textContent)); b.onclick = () => jump(h.dataset.a);
      box.append(b);
    }
  }
  near?.stop(); near = null;
  rel.replaceChildren(box);
  rel.hidden = false;
  if (around.length) near = new Graph($("near"), [cur.i, ...around.slice(0, 40)], { small: true, me: cur.i });
}

// ---- what the middle shows
function show(what) {
  $("note").hidden = what !== "note"; $("map").hidden = what !== "map"; $("empty").hidden = what !== "say"; $("write").hidden = what !== "write";
  document.body.classList.toggle("writing", what === "write"); fitKeys();
  $("rel").hidden = what !== "note";
  document.body.classList.toggle("mapon", what === "map");
  $("mapbtn").classList.toggle("on", what === "map");
}
function say(text) { $("empty").textContent = T(text); show("say"); }
function drawHead() {
  const onNote = location.hash.startsWith("#n/");
  $("back").hidden = !document.body.classList.contains("open");
  $("edit").hidden = !((st.here || st.send) && cur && onNote);
  $("newbtn").hidden = !(st.here || st.send) || !started;
}
const START = ["INDEX.md", "README.md", "index.md", "readme.md"];
function route() {
  const h = location.hash, note = h.startsWith("#n/") ? decodeURIComponent(h.slice(3)) : "";
  const pen = h === "#new" || h.startsWith("#e/"), map = h.startsWith("#map") || h === "#dots";
  document.body.classList.toggle("open", !!note || map || pen);
  big?.stop(); big = null;
  noteTurn++;                                  // an answer for the place we left comes too late
  if (!pen) { pad = null; show("say"); $("empty").textContent = ""; }
  if (note) openNote(note);
  else if (pen) openPad(h === "#new" ? "" : decodeURIComponent(h.slice(3)));
  else if (map) openMap();
  else if (!wide()) { cur = null; document.title = $("name").dataset.kb || T("Notes"); drawList(); }
  else {
    const first = START.find((p) => byPath.has(p)) || notes.reduce((a, b) => (b.m > (a?.m || 0) ? b : a), null)?.p;
    if (first) openNote(first); else say("No notes here yet. Turn on \u201cLet an AI add notes by itself\u201d in tabit's Settings > Knowledge, or put Markdown files in the folder.");
  }
  drawHead();
}
// how many steps inside this page led here: "back" must not leave it
let steps = history.state?.steps || 0;
history.replaceState({ steps }, "");
function moved() {
  if (history.state?.steps === undefined) history.replaceState({ steps: steps + 1 }, "");
  steps = history.state.steps;
  route();
}
function leave() { if (steps > 0) history.back(); else location.hash = ""; }
$("back").onclick = leave;
$("mapbtn").onclick = () => { location.hash = document.body.classList.contains("mapon") ? (cur ? link(cur.p) : "") : "#map"; };
$("edit").onclick = () => { location.hash = "#e/" + encodeURIComponent(cur.p); };
$("newbtn").onclick = () => { location.hash = "#new"; };

// ---- writing: a new note, or in one that is there. What is typed is kept in
// this browser until it is saved: a phone may close the page at any moment.
let pad = null;                                // the note being written: { p, have }, p "" = a new one
const draft = {
  key: (p) => "tabit-kb-draft:" + p,
  get(p) { try { return JSON.parse(store.get(draft.key(p))); } catch (_e) { return null; } },
};
/** Text for a note that was moved or deleted meanwhile (the daily tidying puts old ones away): on as a new note. */
function homeless(path) {
  const lost = draft.get(path), old = draft.get("");
  store.set(draft.key(""), JSON.stringify({ ...old, title: old?.title || nameOf(path).replace(/\.(md|markdown)$/i, ""), text: (old?.text ? old.text + "\n\n" : "") + lost.text, chat: true }));
  if (!draft.get("")?.text.endsWith(lost.text)) { toast("This browser keeps nothing more: free some room first", true); return; }
  store.del(draft.key(path));
  if (pad?.p === path) pad = null;
  history.replaceState({ steps }, "", "#new"); route();
  toast(`${nameOf(path)} is not there any more. Your text is here, as a new note.`, true);
}
/** Notes with unsaved text that are gone. */
function lostDrafts() {
  try { return Object.keys(localStorage).filter((k) => k.startsWith(draft.key("")) && k !== draft.key("")).map((k) => k.slice(draft.key("").length)).filter((p) => !byPath.has(p) && draft.get(p)?.text); }
  catch (_e) { return []; }
}
const FRONT = /^---\n([\s\S]*?)\n---(?:\n|$)/;
const front = $("wfront").querySelector("textarea");
async function openPad(path) {
  const turn = ++noteTurn;
  let raw = { text: "", have: "" };
  if (path) {
    try { raw = await api("raw?p=" + encodeURIComponent(path)); }
    catch (e) {
      if (turn !== noteTurn) return;
      if (e.status === 404 && draft.get(path)) { homeless(path); return; }
      say(e.message); return;
    }
    if (turn !== noteTurn) return;
  }
  const kept = draft.get(path), head = FRONT.exec(raw.text);
  const now = { have: raw.have, front: head ? head[1] : "", text: head ? raw.text.slice(head[0].length) : raw.text, title: "", tags: "", dir: usualDir() };
  pad = { p: path, was: now, ...now, ...kept };
  $("wnew").hidden = !!path; $("wfront").hidden = !path || !(pad.front || now.front); $("wfront").open = false;
  if (!path) {
    const dirs = [...new Set(notes.map((n) => dirOf(n.p)))].sort((a, b) => a.localeCompare(b));
    $("wdir").replaceChildren(...dirs.map((d) => Object.assign(el("option", "", d || T("top folder")), { value: d })));
    $("wdir").value = dirs.includes(pad.dir) ? pad.dir : dirs[0] ?? ""; pad.dir = $("wdir").value;
  }
  $("wtitle").value = pad.title; $("wtags").value = pad.tags; front.value = pad.front; $("wtext").value = pad.text;
  $("wtab").hidden = !(path && st.here);
  const i = byPath.get(path);
  document.title = T(path ? "Write: " + (i === undefined ? path : notes[i].t) : "New note") + " \u00b7 " + $("name").dataset.kb;
  $("wlinks").hidden = true; $("wsave").disabled = false;
  show("write"); drawHead();
  $("wtext").setSelectionRange(0, 0); $("wtext").scrollTop = 0;
  if (kept && !kept.chat) toast("Your unsaved text is back.");
  else if (wide()) (path ? $("wtext") : $("wtitle")).focus();
}
/** Where the last new note went, else where the reader is. */
function usualDir() {
  const last = store.get("tabit-kb-dir");
  return last !== null && notes.some((n) => dirOf(n.p) === last) ? last : cur ? dirOf(cur.p) : "";
}
function padNow() { Object.assign(pad, { title: $("wtitle").value, tags: $("wtags").value, dir: $("wdir").value, front: front.value, text: $("wtext").value }); }
const padChanged = () => pad && ["title", "tags", "front", "text"].some((k) => pad[k] !== pad.was[k]);
let padTimer = 0;
function keepPad() {
  clearTimeout(padTimer);
  if (!pad) return;
  padNow();
  const { p, have, title, tags, dir, front: f, text } = pad;
  if (padChanged()) store.set(draft.key(p), JSON.stringify({ have, title, tags, dir, front: f, text })); else store.del(draft.key(p));
}
$("write").oninput = () => { clearTimeout(padTimer); padTimer = setTimeout(keepPad, 250); offer(); };
addEventListener("pagehide", keepPad);
$("write").onsubmit = async (e) => {
  e.preventDefault();
  keepPad();
  const me = pad, b = $("wsave");
  if (!me || b.disabled) return;
  if (me.p && !padChanged()) { leave(); return; }
  if (!me.p && !me.title.trim()) { toast("Give it a title.", true); $("wtitle").focus(); return; }
  b.disabled = true; still(true);
  try {
    let out;
    if (!me.p) out = await post("new", { dir: me.dir, title: me.title, tags: me.tags, text: me.text });
    else {
      const text = (me.front.trim() ? `---\n${me.front.trimEnd()}\n---\n` : "") + me.text;
      try { out = await post("save", { p: me.p, text, have: me.have }); }
      catch (x) {
        if (x.status !== 409 || !confirm(T("This note was changed meanwhile, maybe by an AI.\n\nOK: put your text in its place.\nCancel: go on writing; your text stays here."))) throw x;
        out = await post("save", { p: me.p, text, have: (await api("raw?p=" + encodeURIComponent(me.p))).have });
      }
    }
    store.del(draft.key(me.p));
    if (!me.p) store.set("tabit-kb-dir", me.dir);
    if (pad === me) pad = null;
    listHash = "-"; await load(false); loadState();
    toast(st.repo && st.remote ? "Saved. Sync sends it." : "Saved.");
    if (me.p && steps > 0) history.back(); else { history.replaceState({ steps }, "", link(out.p)); route(); }
  } catch (x) {
    if (x.status === 404 && me.p && pad === me) homeless(me.p);
    else if (pad === me || !pad) toast(x.message, true);
  }
  b.disabled = false; still(false);
};
/** While it is being saved nothing can be typed: that would be lost. */
function still(on) { for (const f of $("write").querySelectorAll("input, textarea")) f.readOnly = on; $("wdir").disabled = on; }
$("wdrop").onclick = () => {
  keepPad();
  if (padChanged() && !confirm(T("Throw away what you wrote?"))) return;
  if (pad) store.del(draft.key(pad.p));
  pad = null; leave();
};
$("wtab").onclick = async () => { try { await post("open", { p: pad.p }); toast("Open in tabit"); } catch (e) { toast(e.message, true); } };
/** Put text in at the cursor, so that Undo still works. */
function put(text, from, to) {
  const t = $("wtext");
  t.focus(); if (from !== undefined) t.setSelectionRange(from, to);
  if (!document.execCommand("insertText", false, text)) t.setRangeText(text, t.selectionStart, t.selectionEnd, "end");
}
for (const b of $("wbar").querySelectorAll("[data-w]")) {
  b.onpointerdown = (e) => e.preventDefault();  // the keyboard stays up
  b.onclick = () => {
    const t = $("wtext");
    if (b.dataset.w === "link") { put("[["); offer(); return; }
    const at = t.value.lastIndexOf("\n", t.selectionStart - 1) + 1, end = t.selectionEnd;
    put(b.dataset.w, at, at); t.setSelectionRange(end + b.dataset.w.length, end + b.dataset.w.length);
  };
}
/** After "[[": the notes it may mean, the best first. */
function offer() {
  const t = $("wtext"), box = $("wlinks"), at = t.selectionStart;
  const m = document.activeElement === t && /\[\[([^\[\]\n|]{0,60})$/.exec(t.value.slice(Math.max(0, at - 64), at));
  if (!m) { box.hidden = true; return; }
  const want = m[1].toLowerCase().split(/\s+/).filter(Boolean);
  const good = notes.map((n, i) => ({ i, low: (n.t + " " + n.p).toLowerCase(), n })).filter((x) => want.every((w) => x.low.includes(w)))
    .sort((a, b) => want.length && b.n.t.toLowerCase().startsWith(want[0]) - a.n.t.toLowerCase().startsWith(want[0]) || b.n.m - a.n.m).slice(0, 8);
  box.replaceChildren(...good.map(({ n }, k) => {
    const b = el("button", "row two" + (k ? "" : " on")); b.type = "button";
    b.append(el("span", "t", n.t), el("span", "s", n.p));
    b.onpointerdown = (e) => e.preventDefault();
    b.onclick = () => {
      const stem = nameOf(n.p).replace(/\.(md|markdown)$/i, ""), alone = notes.filter((x) => nameOf(x.p).replace(/\.(md|markdown)$/i, "").toLowerCase() === stem.toLowerCase()).length === 1;
      put((alone ? stem : n.p.replace(/\.(md|markdown)$/i, "")) + "]]", at - m[1].length, at);
      box.hidden = true;
    };
    return b;
  }));
  box.hidden = !good.length;
}
$("wtext").onclick = offer;
$("wtext").onkeydown = (e) => {
  if (e.isComposing) return;
  const rows = $("wlinks").hidden ? [] : [...$("wlinks").children], k = rows.findIndex((r) => r.classList.contains("on"));
  if (rows.length && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
    const to = (k + (e.key === "ArrowDown" ? 1 : rows.length - 1)) % rows.length;
    rows[k].classList.remove("on"); rows[to].classList.add("on"); rows[to].scrollIntoView({ block: "nearest" }); e.preventDefault();
  } else if (rows.length && (e.key === "Enter" || e.key === "Tab")) { rows[k].click(); e.preventDefault(); }
  else if (rows.length && e.key === "Escape") { $("wlinks").hidden = true; e.preventDefault(); }
  else if (e.key === "Enter" && !e.shiftKey) {  // a list goes on by itself; an empty point ends it
    const t = e.target, at = t.selectionStart, from = t.value.lastIndexOf("\n", at - 1) + 1;
    const m = /^(\s*)([-*+]|\d+[.)])( \[[ xX]\])? +(.*)$/.exec(t.value.slice(from, at));
    if (!m || at !== t.selectionEnd) return;
    e.preventDefault();
    if (!m[4]) put("", from, at); else put(`\n${m[1]}${/\d/.test(m[2]) ? parseInt(m[2], 10) + 1 + m[2].slice(-1) : m[2]}${m[3] ? " [ ]" : ""} `);
  }
};
document.addEventListener("keydown", (e) => { if (pad && e.key === "s" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); $("write").requestSubmit(); } });
/** With a phone's keyboard up, the page is what is left above it. */
function fitKeys() {
  const v = window.visualViewport, s = document.body.style;
  const up = v && document.body.classList.contains("writing") && !wide() && innerHeight - v.height > 80;
  s.position = up ? "fixed" : ""; s.width = up ? "100%" : ""; s.top = up ? v.offsetTop + "px" : ""; s.height = up ? v.height + "px" : "";
}
window.visualViewport?.addEventListener("resize", fitKeys);
window.visualViewport?.addEventListener("scroll", fitKeys);

// ---- the map: every note a dot, every link a line. The dot's size is how
// many links it has; colour only shows what was picked or is pointed at.
class Graph {
  constructor(canvas, idx, opt) {
    this.notes = notes;                         // as of now: a newer list numbers them anew
    this.c = canvas; this.g = canvas.getContext("2d"); this.idx = idx; this.opt = opt;
    const at = new Map(idx.map((n, k) => [n, k])), N = idx.length;
    this.e = [];
    for (const [k, n] of idx.entries()) for (const m of this.notes[n].o) if (at.has(m)) this.e.push(k, at.get(m));
    this.deg = new Uint16Array(N); for (const k of this.e) this.deg[k]++;
    this.near = Array.from({ length: N }, () => []);
    for (let q = 0; q < this.e.length; q += 2) { this.near[this.e[q]].push(this.e[q + 1]); this.near[this.e[q + 1]].push(this.e[q]); }
    this.x = new Float32Array(N); this.y = new Float32Array(N); this.vx = new Float32Array(N); this.vy = new Float32Array(N);
    // a sunflower, folder by folder, so that a folder starts as one patch
    const order = idx.map((_n, k) => k).sort((a, b) => this.notes[idx[a]].p < this.notes[idx[b]].p ? -1 : 1);
    order.forEach((k, r) => { const a = r * 2.39996, d = 11 * Math.sqrt(r + .5); this.x[k] = d * Math.cos(a); this.y[k] = d * Math.sin(a); });
    this.big = idx.map((_n, k) => k).sort((a, b) => this.deg[b] - this.deg[a]);
    this.alpha = 1; this.z = 1; this.ox = 0; this.oy = 0; this.hot = -1; this.folder = null; this.auto = true;
    this.me = opt.me === undefined ? -1 : at.get(opt.me) ?? -1;
    this.colors();
    const until = performance.now() + (opt.small ? 25 : 180);      // most of the way before the first look
    while (this.alpha > .02 && performance.now() < until) this.tick();
    this.watch = new ResizeObserver(() => this.size()); this.watch.observe(canvas);
    this.hands();
  }
  stop() { this.watch.disconnect(); cancelAnimationFrame(this.raf); this.dead = true; }
  colors() {
    const s = getComputedStyle(document.body), v = (n) => s.getPropertyValue(n).trim();
    this.col = { dot: v("--dot"), edge: v("--edge"), hot: v("--hot"), fg: v("--fg"), bg: this.opt.small ? v("--panel") : v("--bg") };
  }
  size() {
    const r = this.c.getBoundingClientRect(), d = Math.min(devicePixelRatio || 1, 2);
    if (!r.width) return;
    this.w = r.width; this.h = r.height; this.d = d;
    this.c.width = Math.round(r.width * d); this.c.height = Math.round(r.height * d);
    if (this.auto) this.fit();
    this.wake();
  }
  fit() {
    let far = 30;
    const cx = this.me >= 0 && this.opt.small ? this.x[this.me] : 0, cy = this.me >= 0 && this.opt.small ? this.y[this.me] : 0;
    const d = Array.from(this.x, (x, k) => Math.hypot(x - cx, this.y[k] - cy)).sort((a, b) => a - b);
    far = Math.max(far, d[Math.floor((d.length - 1) * (this.opt.small ? 1 : .97))] || 0);
    this.z = Math.min(this.opt.small ? 2.2 : 3, Math.min(this.w, this.h) / 2 / (far + 24)); this.ox = -cx * this.z; this.oy = -cy * this.z;
  }
  tick() {
    const { x, y, vx, vy, e, alpha } = this, N = x.length, R = 110, cell = new Map();
    const push = this.opt.small ? 900 : 420;
    for (let k = 0; k < N; k++) { const key = Math.floor(x[k] / R) * 4099 + Math.floor(y[k] / R); const c = cell.get(key); if (c) c.push(k); else cell.set(key, [k]); }
    for (let k = 0; k < N; k++) {
      const cx = Math.floor(x[k] / R), cy = Math.floor(y[k] / R);
      for (let a = -1; a <= 1; a++) for (let b = -1; b <= 1; b++) for (const m of cell.get((cx + a) * 4099 + cy + b) || []) {
        if (m <= k) continue;
        let dx = x[k] - x[m], dy = y[k] - y[m], d2 = dx * dx + dy * dy;
        if (d2 > R * R) continue;
        if (d2 < 1) { dx = (k % 7) - 3 || 1; dy = (m % 5) - 2 || 1; d2 = 4; }
        const f = push * alpha / d2;
        vx[k] += dx * f * .5; vy[k] += dy * f * .5; vx[m] -= dx * f * .5; vy[m] -= dy * f * .5;
      }
    }
    for (let q = 0; q < e.length; q += 2) {
      const a = e[q], b = e[q + 1], dx = x[b] - x[a], dy = y[b] - y[a], d = Math.hypot(dx, dy) || 1;
      const f = (d - 46) / d * alpha * .5 / Math.sqrt(Math.min(this.deg[a], this.deg[b]) + 1);
      vx[a] += dx * f; vy[a] += dy * f; vx[b] -= dx * f; vy[b] -= dy * f;
    }
    const pull = .022 * alpha;
    for (let k = 0; k < N; k++) {
      vx[k] = (vx[k] - x[k] * pull) * .6; vy[k] = (vy[k] - y[k] * pull) * .6;
      const v = Math.hypot(vx[k], vy[k]); if (v > 30) { vx[k] *= 30 / v; vy[k] *= 30 / v; }
      x[k] += vx[k]; y[k] += vy[k];
    }
    this.alpha *= .982;
  }
  // draws only while something moves
  wake() { if (!this.raf && !this.dead) this.raf = requestAnimationFrame(() => this.frame()); }
  frame() {
    this.raf = 0;
    if (this.dead || !this.w) return;
    if (this.alpha > .02) { this.tick(); if (this.auto) this.fit(); this.wake(); }
    this.draw();
  }
  r(k) { return (this.opt.small ? (k === this.me ? 6 : 4) : Math.min(13, 2.6 + Math.sqrt(this.deg[k]) * 1.15)) * (this.opt.small ? 1 : Math.min(1.8, Math.max(.75, Math.sqrt(this.z)))); }
  at(k) { return [this.w / 2 + this.ox + this.x[k] * this.z, this.h / 2 + this.oy + this.y[k] * this.z]; }
  draw() {
    const { g, w, h, d, e, col } = this, N = this.x.length;
    const lit = this.hot >= 0 ? new Set([this.hot, ...this.near[this.hot]]) : null;
    const inDir = (k) => this.folder !== null && (this.notes[this.idx[k]].p.split("/").length > 1 ? this.notes[this.idx[k]].p.split("/")[0] : "") === this.folder;
    g.setTransform(d, 0, 0, d, 0, 0); g.clearRect(0, 0, w, h);
    const lines = (hot) => {
      g.beginPath();
      for (let q = 0; q < e.length; q += 2) {
        if ((this.hot >= 0 && (e[q] === this.hot || e[q + 1] === this.hot)) !== hot) continue;
        const [ax, ay] = this.at(e[q]), [bx, by] = this.at(e[q + 1]);
        g.moveTo(ax, ay); g.lineTo(bx, by);
      }
      g.strokeStyle = hot ? col.hot : col.edge; g.lineWidth = hot ? 1.5 : 1; g.globalAlpha = hot ? .9 : lit ? .25 : .6; g.stroke();
    };
    lines(false); if (lit) lines(true);
    for (let k = 0; k < N; k++) {
      const [px, py] = this.at(k), r = this.r(k);
      if (px < -20 || py < -20 || px > w + 20 || py > h + 20) continue;
      const on = k === this.hot || k === this.me || inDir(k);
      g.globalAlpha = lit && !lit.has(k) ? .25 : this.folder !== null && !on && !lit ? .35 : 1;
      g.beginPath(); g.arc(px, py, r, 0, 7); g.fillStyle = on ? col.hot : col.dot; g.fill();
      g.lineWidth = 1.5; g.strokeStyle = col.bg; g.stroke();
    }
    // names: the best linked first, as many as fit without touching
    g.font = "12px system-ui, sans-serif"; g.textAlign = "center"; g.textBaseline = "top"; g.lineJoin = "round";
    const taken = [], first = lit ? [this.hot, ...this.near[this.hot]] : this.me >= 0 ? [this.me] : [];
    const room = this.opt.small ? 14 : Math.min(260, 16 + (this.z > 1 ? 60 * (this.z - 1) : 0) + (this.folder !== null ? 20 : 0));
    let shown = 0;
    const pool = this.folder !== null && !lit ? this.big.filter(inDir) : this.big;
    for (const k of [...first, ...(lit ? [] : pool)]) {
      if (shown >= room + first.length) break;
      const [px, py] = this.at(k);
      if (px < 0 || py < 0 || px > w || py > h) continue;
      let t = this.notes[this.idx[k]].t; if (t.length > (this.opt.small ? 22 : 34)) t = t.slice(0, this.opt.small ? 21 : 33) + "\u2026";
      const half = g.measureText(t).width / 2 + 4, y0 = py + this.r(k) + 3;
      const cx = Math.max(half, Math.min(w - half, px));
      if (taken.some((b) => cx - half < b[1] && cx + half > b[0] && y0 < b[3] && y0 + 15 > b[2])) continue;
      taken.push([cx - half, cx + half, y0, y0 + 15]); shown++;
      g.globalAlpha = 1; g.lineWidth = 3; g.strokeStyle = col.bg; g.strokeText(t, cx, y0);
      g.fillStyle = col.fg; g.fillText(t, cx, y0);
    }
    g.globalAlpha = 1;
  }
  pick(px, py) {
    let best = -1, far = this.opt.small ? 22 : 16;
    for (let k = 0; k < this.x.length; k++) { const [x, y] = this.at(k), d = Math.hypot(px - x, py - y) - this.r(k); if (d < far) { far = d; best = k; } }
    return best;
  }
  point(k, px, py) {
    if (k !== this.hot) { this.hot = k; this.wake(); }
    this.c.style.cursor = k >= 0 ? "pointer" : this.opt.small ? "default" : "grab";
    const tip = $("tip");
    if (this.opt.small) return;
    tip.hidden = k < 0;
    if (k < 0) return;
    const n = this.notes[this.idx[k]], links = this.near[k].length;
    tip.replaceChildren(n.t, el("small", "", `${links} link${links === 1 ? "" : "s"} \u00b7 ${dirOf(n.p) || "top folder"}`));
    const tw = tip.offsetWidth, th = tip.offsetHeight;
    tip.style.left = Math.max(8, Math.min(this.w - tw - 8, px + 14)) + "px";
    tip.style.top = (py + 20 + th > this.h ? Math.max(8, py - th - 12) : py + 20) + "px";
  }
  zoom(f, px, py) {
    const z = Math.max(.08, Math.min(8, this.z * f)), k = z / this.z, mx = px - this.w / 2, my = py - this.h / 2;
    this.ox = mx - (mx - this.ox) * k; this.oy = my - (my - this.oy) * k; this.z = z; this.auto = false; this.wake();
  }
  hands() {
    const c = this.c, on = new Map(), pos = (e) => { const r = c.getBoundingClientRect(); return [e.clientX - r.left, e.clientY - r.top]; };
    let moved = 0, gap = 0;
    c.onpointerdown = (e) => { if (!this.opt.small) c.setPointerCapture(e.pointerId); on.set(e.pointerId, pos(e)); if (on.size === 1) moved = 0; if (on.size === 2) { const [a, b] = [...on.values()]; gap = Math.hypot(a[0] - b[0], a[1] - b[1]); } };
    c.onpointermove = (e) => {
      const p = pos(e), was = on.get(e.pointerId);
      if (!was) { if (e.pointerType === "mouse") this.point(this.pick(...p), ...p); return; }
      if (this.opt.small) return;
      on.set(e.pointerId, p);
      if (on.size === 2) {
        const [a, b] = [...on.values()], now = Math.hypot(a[0] - b[0], a[1] - b[1]);
        if (gap > 0) this.zoom(now / gap, (a[0] + b[0]) / 2, (a[1] + b[1]) / 2);
        gap = now; moved = 99; return;
      }
      moved += Math.hypot(p[0] - was[0], p[1] - was[1]);
      if (moved > 5) { this.ox += p[0] - was[0]; this.oy += p[1] - was[1]; this.auto = false; $("tip").hidden = true; this.wake(); }
    };
    const up = (e) => {
      const p = on.get(e.pointerId); on.delete(e.pointerId);
      if (!p || moved > 5 || e.type === "pointercancel") return;
      const k = this.pick(...p);
      // a finger has no hover: the first tap tells the name, the second opens
      if (k >= 0 && (e.pointerType === "mouse" || this.opt.small || k === this.hot)) go(this.notes[this.idx[k]].p); else this.point(k, ...p);
    };
    c.onpointerup = up; c.onpointercancel = up;
    c.onpointerleave = (e) => { if (e.pointerType === "mouse" && !on.size) this.point(-1); };
    if (!this.opt.small) c.addEventListener("wheel", (e) => { e.preventDefault(); this.zoom(Math.exp(-e.deltaY * (e.deltaMode ? .05 : .0016)), ...pos(e)); }, { passive: false });
  }
}
let big = null;
/** A list of everything (an index page) ties all dots into one ball. */
const isHub = (n) => n.o.length > Math.max(40, notes.length * .2);
/** The map: "#map" the topics, "#map/<topic>" its pages, "#map/<page>" the notes on it; "#dots" every note at once. */
function openMap() {
  show("map"); $("tip").hidden = true;
  document.title = T("Map") + " \u00b7 " + $("name").dataset.kb;
  big?.stop(); big = null;
  const dots = location.hash === "#dots" || topics?.length === 0;
  $("map").querySelector("canvas").hidden = $("pick").hidden = $("left").hidden = !dots;
  $("blocks").hidden = dots;
  if (!topics) { $("crumbs").replaceChildren(); $("blocks").replaceChildren(); return; }   // loadTopics comes back here
  if (dots) openDots(); else openBlocks(decodeURIComponent(location.hash.slice(5)));
}
function crumbs(...at) {
  const box = $("crumbs"); box.replaceChildren();
  if (!topics.length) return;
  at.forEach(([text, hash], k) => {
    const b = el("button", k < at.length - 1 ? "up" : "", text); b.type = "button"; b.onclick = () => { if (location.hash !== hash) location.hash = hash; };
    if (k) box.append(el("span", "up", "\u203a"));
    box.append(b);
  });
  const dots = location.hash === "#dots", b = el("button", "other", T(dots ? "In blocks" : "All as dots")); b.type = "button";
  b.onclick = () => { location.hash = dots ? "#map" : "#dots"; };
  box.append(b);
}
/** Blocks that fill w x h, each as big as its `v`, as square as it goes (the "squarified" treemap). */
function pack(items, x, y, w, h) {
  const out = [], total = items.reduce((n, i) => n + i.v, 0), k = w * h / total;
  const rest = [...items].sort((a, b) => b.v - a.v);
  while (rest.length) {
    const side = Math.min(w, h), row = [];
    const worst = (r) => { const s = r.reduce((n, i) => n + i.v * k, 0); return Math.max(...r.map((i) => Math.max(side * side * i.v * k / (s * s), s * s / (side * side * i.v * k)))); };
    do row.push(rest.shift()); while (rest.length && worst([...row, rest[0]]) <= worst(row));
    const deep = row.reduce((n, i) => n + i.v * k, 0) / side;
    let at = 0;
    for (const i of row) {
      const long = i.v * k / deep;
      out.push(w >= h ? { ...i, x, y: y + at, w: deep, h: long } : { ...i, x: x + at, y, w: long, h: deep });
      at += long;
    }
    if (w >= h) { x += deep; w -= deep; } else { y += deep; h -= deep; }
  }
  return out;
}
const mapLink = (k) => "#map/" + encodeURIComponent(k);
let mapWas = "";
function openBlocks(want) {
  const box = $("blocks"), isTopic = new Set(topics.map((t) => t.p)), groups = topicGroups(), now = Date.now() / 1000 - 7 * 86400;
  const own = (t) => [...new Set(t.parts.flatMap((p) => p.o))].filter((p) => byPath.has(p) && !isTopic.has(p));
  const at = (p) => notes[byPath.get(p)], said = (l) => { const f = l.filter((p) => at(p).m > now).length; return T(`${l.length} note${l.length === 1 ? "" : "s"}${f ? `, ${f} changed this week` : ""}`); };
  const page = topics.find((t) => t.p === want), g = groups.find((x) => x.k === (page ? topicKey(page.p) : want));
  const loose = notes.filter((n) => !partOf.has(n.p) && !isTopic.has(n.p) && !isHub(n)).map((n) => n.p);
  const keep = mapWas === want ? box.scrollTop : 0; mapWas = want;
  const all = [T("All topics"), "#map"];
  // the last step: the notes themselves, below their headings
  const cards = (color, parts) => {
    const c = el("div", "cards"); c.style.setProperty("--blk", color);
    for (const [head, l, open] of parts) {
      const card = el("div", "card"), h = el("h2", "", head); card.append(h);
      if (open) { h.style.cursor = "pointer"; h.title = T("read it on its page"); h.onclick = open; }
      for (const p of l) card.append(noteRow(byPath.get(p)));
      c.append(card);
    }
    box.replaceChildren(c); box.scrollTop = keep;
  };
  if (want === "-") {
    crumbs(all, [T("In no topic yet"), "#map/-"]);
    const by = new Map(); for (const p of loose) { const d = dirOf(p) || T("top folder"); if (!by.has(d)) by.set(d, []); by.get(d).push(p); }
    cards("#6b6b6b", [...by].sort((a, b) => b[1].length - a[1].length)); return;
  }
  const only = page || (g?.pages.length === 1 ? g.pages[0] : null);
  if (only) {
    const t = shortTitle(at(only.p).t);
    crumbs(...(g.pages.length === 1 ? [all, [g.t, mapLink(g.k)]] : [all, [g.t, mapLink(g.k)], [t, mapLink(only.p)]]));
    cards(colorOf(g.k), [["", [only.p]], ...only.parts.map((p) => [p.h, p.o.filter((o) => byPath.has(o)), () => go(only.p, anchorOf(p.h))]).filter((p) => p[1].length)]);
    const read = box.querySelector(".card"); read.querySelector("h2").remove(); read.querySelector(".t").textContent = T("Read the page: " + at(only.p).t);
    return;
  }
  let items;
  if (g) {
    crumbs(all, [g.t, mapLink(g.k)]);
    items = g.pages.map((t) => { const l = own(t).sort((a, b) => at(b).m - at(a).m); return { t: shortTitle(at(t.p).t), n: said(l), size: l.length, to: mapLink(t.p), color: colorOf(g.k), lines: l.map((p) => [at(p).t, link(p)]) }; });
  } else {
    crumbs(all);
    items = groups.map((x) => ({ t: x.t, n: said([...new Set(x.pages.flatMap(own))]), size: x.n, to: mapLink(x.k), color: colorOf(x.k), top: true,
      lines: (x.pages.length > 1 ? x.pages.map((t) => [shortTitle(at(t.p).t), mapLink(t.p), own(t).length]).sort((a, b) => b[2] - a[2]) : own(x.pages[0]).sort((a, b) => at(b).m - at(a).m).map((p) => [at(p).t, link(p)])) }));
    if (loose.length) items.push({ t: T("In no topic yet"), n: said(loose), size: loose.length, to: "#map/-", color: "#5c5c5c", top: true, lines: [...loose].sort((a, b) => at(b).m - at(a).m).map((p) => [at(p).t, link(p)]) });
  }
  const draw = () => {
    const w = box.clientWidth - 24, room = box.clientHeight - 14;
    if (w < 50 || room < 50) return;
    // a small one gets some room on top, or a phone could not show its name
    for (const i of items) i.v = i.size + (w < 600 ? 30 : 6);
    // as high as the smallest one needs for its name; then the page scrolls
    const sum = items.reduce((n, i) => n + i.v, 0), least = Math.min(...items.map((i) => i.v));
    const h = Math.max(room, Math.min(room * 3, 11500 * sum / least / w));
    const inner = el("div", "all"); inner.style.height = h + "px";
    for (const b of pack(items, 0, 0, w, h)) {
      const d = el("div", "blk" + (b.top ? " top" : "")), t = el("button", "t", b.t); t.type = "button"; t.title = b.t; t.onclick = () => { location.hash = b.to; };
      d.style.cssText = `left:${b.x}px;top:${b.y}px;width:${b.w - 5}px;height:${b.h - 5}px;--blk:${b.color}`;
      d.append(t, el("div", "n", b.n));
      const fits = Math.floor((b.h - 5 - 20 - (b.top ? 50 : 40) - 24) / 24);
      if (b.w <= 130 || fits < 1) t.style.webkitLineClamp = Math.max(1, Math.min(6, Math.floor((b.h - 49) / (b.top ? 25 : 20))));   // no notes below it: room for the whole name
      if (b.w > 130) for (const [name, to] of b.lines.slice(0, Math.max(0, fits))) { const l = el("button", "l", name); l.type = "button"; l.title = name; l.onclick = () => { location.hash = to; }; d.append(l); }
      inner.append(d);
    }
    box.replaceChildren(inner); box.scrollTop = keep;
  };
  draw();
  const eye = new ResizeObserver(draw); eye.observe(box);
  big = { stop: () => eye.disconnect() };
}
function openDots() {
  crumbs([T("Every note, a dot; every link, a line"), "#dots"]);
  big = new Graph($("map").querySelector("canvas"), notes.flatMap((n, i) => isHub(n) ? [] : [i]), { me: cur ? cur.i : undefined });
  const hubs = notes.filter(isHub).map((n) => n.t);
  $("left").textContent = hubs.length ? T(`Not on the map: ${hubs.join(", ")} (links to almost every note)`) : "";
  const count = new Map();
  for (const n of notes) { const d = n.p.includes("/") ? n.p.split("/")[0] : ""; count.set(d, (count.get(d) || 0) + 1); }
  const box = $("pick"); box.replaceChildren();
  if (count.size < 2) return;
  for (const [d, n] of [...count].sort((a, b) => b[1] - a[1])) {
    const b = el("button", "", (d || T("top folder")) + " "); b.type = "button"; b.append(el("span", "", n));
    b.title = T("show where this folder's notes are");
    b.onclick = () => { big.folder = big.folder === d ? null : d; for (const o of box.children) o.classList.toggle("on", o === b && big.folder !== null); big.wake(); };
    box.append(b);
  }
}

// ---- sync with git
function drawState() {
  const b = $("sync"), n = (st.changed || 0) + (st.ahead || 0);
  b.hidden = !st.repo || !(st.here || st.send);
  b.innerHTML = ICON.sync;
  if (n) b.append(el("span", "n", n > 99 ? "99+" : n));
  b.title = T(st.remote ? (n ? `Sync: ${n} to send` : "Sync: get new notes, send yours") : (n ? `Keep ${n} changed in the history (this computer only)` : "Nothing to keep; the notes stay on this computer only"));
  drawHead();
}
async function loadState() {
  const news = () => JSON.stringify([st.ai, st.held, st.tidy]), was = news();
  try { st = await api("state") || {}; } catch (_e) { st = {}; }
  $("chatlink").hidden = st.chat === false;      // Remote is off: there is no chat page
  drawState();
  if (kind === "new" && hits === null && was !== news()) drawList();
}
$("sync").onclick = async () => {
  const b = $("sync"); b.disabled = true; b.classList.add("spin");
  try {
    let out;
    try { out = await post("sync"); }
    catch (e) { if (!e.held || !confirm(T(e.message + (st.remote ? " Send it to GitHub all the same?" : " Keep it in the history all the same?")))) throw e; out = await post("sync", { anyway: true }); }
    toast(out.said.split(", ").map(T).join(tabitLang.chinese() ? "，" : ", ") + (tabitLang.chinese() ? "。" : "."));
  } catch (e) { toast(e.message, true); }
  b.disabled = false; b.classList.remove("spin");
  loadState(); load();
};

// ---- light, start, and staying fresh
function paint() {
  const light = store.get("tabit-chat-light") === "1", metro = (store.get("tabit-chat-style") || "metro") !== "classic";
  document.body.classList.toggle("light", light); document.body.classList.toggle("metro", metro);
  $("lightbtn").innerHTML = light ? ICON.moon : ICON.sun;
  document.querySelector('meta[name="theme-color"]').content = getComputedStyle(document.body).getPropertyValue("--bg").trim();
  for (const g of [big, near]) if (g && !g.dead) { g.colors(); g.wake(); }
}
$("lightbtn").onclick = () => { store.set("tabit-chat-light", store.get("tabit-chat-light") === "1" ? "0" : "1"); paint(); };
addEventListener("storage", paint);              // the chat page switched it

let started = false;
async function load(open = true) {
  let out;
  try { out = await api("list", { headers: { "X-Have": listHash } }); }
  catch (e) {
    if (started && !e.status) return;            // the network blinked: keep what is shown
    started = false; listHash = "-";             // the next good answer brings all of it
    document.body.classList.add("open"); say(e.message); $("side").hidden = true; $("mapbtn").hidden = true;
    return;
  }
  if (!out) return;
  notes = out.notes; byPath = new Map(notes.map((n, i) => [n.p, i]));
  byStem = new Map(notes.map((n, i) => [stemOf(n.p), i]));
  const h = $("name"); h.dataset.kb = out.name; h.replaceChildren(out.name, el("small", "", T(`${notes.length} note${notes.length === 1 ? "" : "s"}`)));
  $("side").hidden = $("mapbtn").hidden = false;
  if (!started) { started = true; if (!openDirs.size && notes.length < 60) for (const n of notes) { const d = dirOf(n.p); if (d) openDirs.add(d.split("/")[0]); } drawList(); route(); loadTopics(); return; }
  loadTopics();
  if (word) find(); else drawList();
  if (cur && open && !$("note").hidden) { if (byPath.has(cur.p)) openNote(cur.p, true); else route(); }
}
for (const [id, i] of [["back", "back"], ["edit", "pen"], ["newbtn", "plus"], ["mapbtn", "map"], ["chatlink", "chat"]]) $(id).innerHTML = ICON[i];
$("findbox").insertAdjacentHTML("beforeend", ICON.find);
addEventListener("hashchange", moved);
document.addEventListener("visibilitychange", () => { if (!document.hidden) { load(); loadState(); } });
setInterval(() => { if (document.hidden) return; load(); if (st.tidy?.runs) loadState(); }, 20000);
paint();
load().then(loadState);
