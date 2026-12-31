# Using tabit

The buttons at the foot of the tab list, the keys, and how tabs behave.
Back to the [README](../README.md).

## Buttons and keys

| Action | Result |
|---|---|
| `+ Serial` | Pick device, baud (default 115200), and tool (a device a tab already has open says which tab): `screen` (bundled `screen.sh`) / `kermit` / `picocom`; or `ssh` / `telnet` to a host + port (for network console servers). Only tools that are installed are listed; a line under them names the others and the command that adds them (tabit 3) |
| `+ Terminal` | New tab running your login shell |
| `+ AI` | Pick AI CLI and working directory. Two separate choices: **Resume session** (off by default, which starts a new session; ticked, it continues the Session ID given, or else, for claude, the newest session in the folder that no AI tab holds), and **Resume when tabit reopens** (what the tab does after a restart; the rename popover changes it later). A tab comes back to its own session, not just the newest one in the folder: claude and the xAI grok start with an id tabit picks (`--session-id`, used only when the CLI's `--help` lists it); codex and agy pick their own, and tabit reads it from the session file the running agent holds open, once the first message has been sent. An optional **Session ID**, shown when Resume session is ticked, resumes that exact session and no other: an id the folder does not have is reported in the tab instead of opening another session. It gets its own tmux session, so a folder with many sessions still opens the one asked for. For claude, the button beside it lists the folder's sessions that no AI tab holds, newest first, with their titles. **Run inside tmux** keeps the agent alive across restarts and lists the ones still running, each marked with the tab holding it where there is one. **Account** (claude, once Settings → AI has an extra Claude account) picks the login the tab uses; several accounts stay logged in at once. Each account is `~/.local/share/tabit/claude-accounts/<name>/bin/claude`, which runs claude with its own `CLAUDE_CONFIG_DIR`. Settings, CLAUDE.md, skills, agents and the session list are shared with `~/.claude`, so a session can go on under another account; the login stays per account. A new account asks once per folder whether to trust it. Codex accounts work the same way (Settings → AI → AI accounts, pick Codex): `~/.local/share/tabit/codex-accounts/<name>/bin/codex` runs codex with its own `CODEX_HOME`, which shares `config.toml`, `AGENTS.md`, skills, plugins, the sessions and Codex's installed program (`packages`) with `~/.codex`; the login (`auth.json`) and Codex's own databases stay per account. Removing a Codex account also stops the background server its codex left running; Settings refuses while a tab still uses that account. A model or thinking effort a chat picked rides in the tab's command (`--model`, claude `--effort`, codex `-c model_reasoning_effort=`), so an `--effort` or `-c model_reasoning_effort=` in your own continue/resume tries is taken as tabit's and dropped. The rename popover switches a Claude or Codex tab's account in place. **Edit list…** manages CLI names and per-CLI continue/resume tries (`~/.config/tabit/ai_clis.json`) |
| `+ Open` | Blank buffer to type in, or open a file to read. GtkSourceView editor + **Markdown Preview** (WebKit); an image, PDF or HTML page opens rendered, full width; bottom tools: Base64 / JSON Format; wrap in **Settings…**; huge-line guards. The preview toggle is remembered across restarts |
| `Settings…` | Theme, fonts, terminal line spacing, note wrap, and other prefs (`settings.json`) |
| `Knowledge…` | Your notes in the browser: links, search, map. Shown once **Settings > Knowledge** is set up ([knowledge.md](knowledge.md)) (tabit 3) |
| `+ Command` | Run anything (e.g. `ssh root@192.168.1.1`) in a new tab |
| `+ tmux` | Attach to a running tmux session or create one; rename / kill sessions from the list. A session a tab already holds is marked with that tab's group and name |
| Click a tab | Switch to that session |
| Double-click a tab / right-click → Rename… / `Ctrl+Shift+R` | Rename (popover bubble to the right of the tab) (tabit 2: `F2`, which now goes to the program in the terminal). On a group's header `F2` renames the group |
| `x` on a tab (shown on hover) | Close that tab. tabit asks first when an AI there is still working or waits for your answer, and for the last tab, as tabit quits with it |
| `Ctrl+Shift+S` / `Ctrl+Shift+T` / `Ctrl+Shift+A` / `Ctrl+Shift+N` | New serial / terminal / AI / open |
| `Ctrl+Shift+D` / `Ctrl+Shift+M` / `Ctrl+Shift+E` | New command / tmux / connect |
| `Ctrl+comma` | Settings |
| `Ctrl+S` | Save note (when a note tab is selected) |
| `Ctrl+Alt+B` / `Ctrl+Alt+Shift+B` | Note Base64 encode / decode |
| `Ctrl+Alt+J` | Note JSON format (also validates) |
| `Ctrl+Alt+M` | Note Markdown preview toggle |
| `Ctrl+Alt+Y` | Note YAML browser |
| `Ctrl+F` / `F3` / `Shift+F3` | Find in a note / next / previous |
| `Ctrl+Shift+F` | Find in a terminal |
| `Ctrl+plus` / `Ctrl+minus` / `Ctrl+0` | Text larger / smaller / as in Settings |
| `Ctrl+Shift+W` | Close the tab (asks like the `x`) |
| `Ctrl+Shift+O` | Open the tab closed last again, up to ten back: an AI tab goes on with its conversation, a shell starts fresh (tabit 3) |
| `Ctrl+Shift+J` | Go to the next tab that asks you something; with none, to the next one that is done (tabit 3) |
| `Ctrl+PageUp` / `Ctrl+PageDown` | Previous / next tab |
| `Ctrl+Shift+PageUp` / `Ctrl+Shift+PageDown` | Move the tab up / down |
| `Ctrl+Shift+Alt+PageUp` / `Ctrl+Shift+Alt+PageDown` | Move the group up / down |
| `Ctrl+Shift+Alt+G` / `Ctrl+Shift+G` | Group / ungroup the tab. (tabit 2: `Ctrl+G`, which now goes to the program in the terminal) |
| `Ctrl+Alt+G` | Fold or open the group |
| `Ctrl+Alt+F` | Go to the box that filters the tab list |
| `Ctrl+Alt+R` | Toggle the right content pane (two sessions side by side; tabit 2) |
| `Ctrl+Alt+P` | Pin the selected session to the right pane (tabit 2) |
| `Ctrl+Tab` | Move focus between the left and right pane; with no right pane open, jump back to the last tab you stayed on (press again to come back). Tabs you only passed through do not count: a tab is "stayed on" once it has been selected for 0.8s **and** the modifier is released, so holding Ctrl through a run of `Ctrl+PageUp`/`PageDown` is one move however long it pauses |
| `Ctrl+Alt+W` | Swap what the left and right panes show (tabit 2) |
| `Ctrl+Shift+C` / `Ctrl+Shift+V` | Copy / paste |
| `Ctrl`+click a URL in a terminal | Open it in the browser. Hover underlines the match; right-click a link adds **Open Link** / **Copy Link**. Works on plain `http(s)://` / `ftp://` text and on OSC 8 hyperlinks (tmux hides OSC 8 unless `allow-passthrough` is on; plain URLs still match) |
| `Ctrl`+click a file path in a terminal | Open it. A text file (decided by reading it, not by its suffix — `Makefile` counts) opens as a note tab; a `path:line` lands on that line; an `.html` page, an image (`.png` `.jpg` `.gif` `.webp` `.bmp` `.ico` `.svg`) or a `.pdf` opens rendered and full width, and so does a `.md`, which is written to be read even though it is also text. `Ctrl+Alt+M` swaps to the source where there is any, and right-click → **Open in Browser** hands a page over. A path an app wrapped onto a second line is put back together, as long as the result is a real file. A text file too big or too long-lined for the editor asks what to do — `$EDITOR` in a tab, or Base64 decode — rather than going to the desktop, which freezes on it just the same. Anything else goes to the desktop's handler. Absolute or `~/` paths only — a relative one would resolve against tabit's directory, not the terminal's. Paths with spaces or non-ASCII characters match up to the first such character, deliberately: a wider pattern underlines half of every JSON dump and serial log. Right-click adds **Open Path** / **Copy Path**, which is what a `.bin` usually wants |
| `Shortcuts…` (sidebar) | Edit any of the shortcuts above. Each sidebar button marks its own key the way a menu does — `+ (S)erial`, `+ t(M)ux`, and the letter on the end where the word has none — and follows an edit here. The modifiers are the same on all of them, so only the letter is shown. In the window, `Backspace` turns a shortcut off and `Delete` brings its default back. A key needs Ctrl, Alt or an F key, so a plain letter never leaves the terminal |

The box above the tab list filters it as you type (tabit 3). `Enter` opens the
first match and `Esc` goes back to the terminal; both empty the box. Hold the
pointer over a tab for its whole name, its folder and a short command.

Remote (the page on your phone) has its own page: [remote.md](remote.md).

## Tabs

A blue dot on a tab means that session printed output while you were
looking elsewhere. When a session's process ends (device unplugged,
`exit`, picocom quit) the tab stays, greyed and marked `exited`, so
you keep the scrollback — press its `x` to really close it.

Serial tool defaults to `screen` — a bundled `screen.sh` wrapper
(multi-attach + logfile), written to `~/.config/tabit/screen.sh`. `picocom` quit is
`Ctrl-A Ctrl-X`. Closing the last tab quits tabit.

### tabit in Chinese (tabit 3)

**Settings… → Appearance → Language** shows tabit in English or Traditional Chinese
(繁體中文); at first it follows the computer. Save changes the whole window at once:
buttons, menus, messages and tooltips. On the web pages (Tabit Chat, the Planner, the
terminal view, the notes) each browser has its own choice in its Settings, under the text
size; at first it follows the device. What runs in the terminals and what the AIs say
stays as it is, and so do names such as Claude, tmux and Magic Words, and log files.

For developers: the English text stays in the code and is the key in
`i18n/zh-Hant.json`. A text for the eye goes through `tr()`/`trf()` in Rust and `T()` in
a page; `tests/test_window_language.py` and `tests/test_page_language.py` fail for one
that does not.

### Record a tab's output (tabit 3)

Right-click a terminal or its tab → **Record Log…**. A small dialog asks for the file
name, the folder, and whether each line gets its time; `Enter` begins. A red dot on
the tab says it is being recorded; the same menu then has **Stop Recording**, **Open Log** and
**Open Log Folder**. It works for shells, serial and Connect tabs, also in tmux.
AI tabs are left out: they keep their conversation themselves.

- The name that is offered is `<tab name>_<date>_<time>.log` in `~/tabit-logs`. The
  folder and the tick are remembered for the next time. When the file is there
  already, the new lines go at its end.
- After 50 MB the recording goes on in `<name>_2.log`, and so on. Only you can read a
  file that tabit makes. tabit never deletes one.
- It starts with what the tab showed already, then has each line once it is
  finished, with its time if you want: `[15:30:12.345] Link is up`.
- The text is clean: no colours or escape codes, a long line is one line, and what
  a full-screen program (`vi`, `top`) draws is left out.
- After a restart of tabit the recording goes on in the same file. A tmux tab, and a
  serial tab on `screen`, also get what came in between, without times. When
  something may be missing, the file says so.
- It stops by itself, and says so, after 40 full files in one day or when the disk
  has less than 500 MB left.
- Everything on the screen goes into the file, also a password or token that a
  device prints.

The `screen` serial tool also keeps its own raw log in `/tmp`, as before; a
recording of such a tab is made from it.

Tabs are remembered: the next start restores the same set of sessions
as fresh processes (serial consoles reconnect, shells start clean —
scrollback is not kept). Stored in `~/.config/tabit/sessions.json`.

An AI tab can instead **run inside tmux** (tick it in **+ AI**): the agent
keeps running when tabit closes, and reopening the tab reattaches to the
turn it was in the middle of, rather than replaying the conversation with
`--continue`. **+ AI** lists the AI sessions still running — CLI, folder,
and whether a tab is attached — so a detached agent can be picked back up
or killed. tabit sets `status off`, window-title passthrough and prefix
`C-a` on those sessions, so the AI status icons keep working and `Ctrl+B`
still reaches the agent.

Each of those agents starts in a systemd scope of its own,
`tabit-<session>.scope`, and a tmux server tabit starts goes in
`tabit-tmux.scope`. When memory runs low, systemd-oomd kills a whole scope:
this way it takes one tab, not tabit and every agent with it. Without
`systemd-run` or a user systemd, the agents start as before. A scope of the
same name that is still running (leftovers of the old agent) is left alone,
and the agent then starts without one.

**Sleep when memory is low** (Settings… → AI, on by default). tabit reads
the memory pressure systemd-oomd watches (PSI `full avg10` of your user's
systemd) every 5 seconds. When it stays at 20% or more for two looks in a
row, tabit puts one AI tab to sleep: the one whose agent last worked, or
whose conversation last changed, longest ago. Then it waits 30 seconds
before the next one. systemd-oomd kills at 50% for 20 seconds, so this
comes first.

- Only a tab that waits for you (idle or done), is not on screen, and
  whose command resumes the session it is in. A tab that is working, asks
  something, or has background work is never put to sleep.
- A sleeping tab stays in the list, marked 💤. Its agent has stopped, and
  its conversation is saved. Open the tab and it wakes: it goes on with
  the same conversation.
- It stays asleep across a tabit restart, until you open it.
- Typing into it from the phone says it is asleep; open it in tabit first.

Closing a tab ends the tmux session only when tabit made it for that tab
(an AI tab's `ai-…` session). A session of your own, opened with **+ tmux**,
is only detached: it keeps running, and you can attach to it again.

## Two panes

tabit 2 only: tabit 3 has no split view and no pane shortcuts.

Two sessions can share the window: `Ctrl+Alt+R` opens a **right content
pane**, `Ctrl+Alt+P` pins the selected tab there. Drag the divider to
resize; the split and the pinned session come back on the next start. Each
pane has a small header with an `L` / `R` badge and an `x` that closes only
that pane — closing the right pane keeps the left one full width, closing
the left one promotes the right session. The tab list can sit **left,
right, or between the two panes** (**Settings… → Tab list position**).

With three columns on screen, the middle one can be nudged sideways: drag
its header — the tab list's **SESSIONS** bar when the list is centered, or
the `L` / `R` bar when the list is parked on an edge. The middle column
keeps its width and the two outer ones trade. Every drag stops where a
neighbour hits its minimum, so the left and right window edges stay put.

## Shortcuts

Keyboard shortcuts are editable via **Shortcuts…** in the sidebar
(or hand-edit `~/.config/tabit/keys.json`). Defaults match the table
above; **Reset defaults** in the dialog restores them.

A **quick command** (the buttons under the terminal) can have a shortcut too
(tabit 3): click the pencil at the end of that bar, then **Set key** beside the
command, and press the keys. `Backspace` takes the key away, `Esc` cancels. It
does what the button does: it types the command into the terminal you see, once
for each press, also when you hold the key. A key that is in use is refused, and the window says by what: another shortcut,
another quick command, the text size, or the terminal itself (`Ctrl` with a
letter, and the keys that scroll and paste). **Shortcuts…** refuses a quick
command's key in the same way. A tabit before v3.1.1.5, and tabit 2, forget
these keys when they save the list.
