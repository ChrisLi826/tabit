# Remote

Remote shows your tabit on your phone or another computer. Its address opens
[Tabit Chat](chat.md), where you talk to Claude, Codex, Grok or Antigravity in chat bubbles. This page is
about the **terminal view** (`>_` in the chat, or `/terminal`): every group and
tab, with live AI status. With the extra switches on, you can also type into
tabs, manage them and read files. Back to the [README](../README.md).

<p align="center">
  <img src="../assets/remote-phone.png" alt="Remote on a phone: groups, tabs and AI status" width="300">
</p>

<p align="center">
  <img src="../assets/remote-laptop.png" alt="Remote in a laptop browser: tabs on the left, the open tab on the right" width="900">
</p>

## How it reaches you

tabit serves the page through **Tailscale Serve**, so it travels only inside
your own tailnet. Only your own Tailscale login gets in; other people on a
shared tailnet get 403.

Tailscale Serve hands the page over through a socket that only your user can
open. The Tailscale app on a Mac runs in a sandbox and cannot open it, so there
Serve comes in at `127.0.0.1`, the port of the link below, with a secret in the
address that only Serve is told (`~/.config/tabit/remote-serve-key`). Another
user of the same Mac who may read Tailscale's Serve settings can see that
secret, so on a Mac that you share with people you do not trust, leave Remote
off. After
each start tabit opens its own address once: when Tailscale answers but does
not reach tabit, Settings says so instead of "on".

Open `https://<this-host>.<tailnet>.ts.net/terminal` on the other device (the
address alone opens [Tabit Chat](chat.md) when typing is allowed). On a phone,
**Share → Add to Home Screen** makes it an app. In Chrome or Edge, **Install**
in the address bar opens it in its own window. The other device needs the
Tailscale app, signed in to the same account.

**On this computer, without Tailscale.** While Remote is on, tabit also serves
the same pages at `http://127.0.0.1:47810/` (another free port when that one
is taken), whatever Tailscale is doing. Settings… → Remote shows the link,
with a copy button. The link carries a key (`?key=...`): the first open turns
it into a browser cookie and drops it from the address, so a bookmark of the
plain address works after that. Without the key, other programs and web pages
on this computer get 403. Only this computer can reach the port. The key is
kept in `~/.config/tabit/remote-local-key`; delete that file and restart to
get a new one.

## Turning it on

**Settings… → Remote → Connect a phone…** opens a window with the whole way,
five steps that tick themselves off:

1. **Tailscale on this computer**: tabit installs and starts it.
2. **Log in to Tailscale**: the login page opens in your browser. A free
   account is enough.
3. **tabit's own address**: `https://<this-host>.<tailnet>.ts.net/`.
4. **Tailscale app on the phone**: scan the code to get the app (iPhone and
   Android), and log in there with the same account.
5. **Open tabit on the phone**: the code changes to tabit's address by itself
   once the phone is in your tailnet. Scan it.

The code holds only that address, which is no secret: it opens for your own
Tailscale login alone. A step that stops says why, next to a **Try again**
button. The window can be closed and opened again; a click on the Remote line
under the tab list opens it too. Closing it while it asks its question counts as
**Not now**: Remote goes off again, and **Connect a phone…** starts it anew. **Let the phone type into tabs**
in the same window is the second switch below: Tabit Chat needs it.

The first tick in Settings… → Remote, then Save, does the same. Either way
tabit asks once before it changes anything on this computer, then:

1. installs Tailscale (the official script),
2. starts the service,
3. lets your user run Tailscale without sudo (`--operator=$USER`),
4. opens the Tailscale login page in your browser,
5. opens the page that turns on Serve for your tailnet.

Steps that need root ask for your password (a window that waits 5 minutes),
and each runs at most once a try. **Not now** turns Remote off again. Tailscale 1.106 and later pass the page
on to tabit only when root sets it up, so the first time tabit asks for
your password once (sudo). Tailscale keeps that setup: a restart or a
reboot does not ask again. Turning Remote off and on may ask once more.

The same page shows how Tailscale is doing on this computer: on (with its
name and address), off, not connected, not logged in, or the service not
running, with any warnings Tailscale gives. **Turn off** and **Turn on**
stop and start it, and keep this computer's settings (an exit node, for
one). While it is off, Remote does not turn it on again by itself.
**Restart** restarts the Tailscale service and asks for your password.
These are on this page only, not on the phone: turning Tailscale off from
the phone would cut the phone off.

Once a minute tabit looks whether Tailscale still runs here. When it was
turned off or logged out, the line under the tab list says so, and Remote
comes back by itself when Tailscale does.

**After a restart of this computer** the phone finds tabit once tabit runs.
**Start tabit when I log in to this computer** (Settings… → Remote, off by
default) starts it with your desktop. A computer that waits at its login
screen has no tabit yet.

## The four switches

**Remote** (the first switch) — a page you can only look at: groups, tabs,
AI status, live updates. Tabit Chat is not there without the second switch;
the page says so.

**Allow typing into tabs** (off by default) — the page can open any terminal
tab (shell, serial, tmux, AI) and type into it. For a shell or a serial
console, that is a remote shell from your phone.

- See the screen in the colours tabit shows; on a tmux tab, scrolling up to the top
  loads more history, **Latest** jumps back down. A− / A+ set the text size.
- Type: a text box; a ⌨ keyboard mode that sends each key straight in (and
  input-method words when you pick them); and keys: 1–3, Enter, Esc, Tab,
  arrows, ⌫, Ctrl+C/D/L. Every tab but an AI tab opens in ⌨ mode, and each
  tab keeps the mode you pick. In ⌨ mode the text box is hidden, and on a
  computer the key buttons too. Copy and paste as in a terminal:
  Ctrl+Shift+C / Ctrl+Shift+V (Cmd+C / Cmd+V on a Mac); Ctrl+C is ^C.
  A computer's Page Up / Page Down, Home and End go in too, so `git log`
  and `less` page with them, with the arrows, even in a tab you never
  opened at the desk. While a pager runs, the screen shows only the
  pager's page, not the lines it scrolled away above it.
- Attach files: 📎 on a phone, or drag and drop / paste a screenshot on a
  computer. They are saved to `~/.local/share/tabit/uploads/<date>/` (never
  overwritten, at most 25 MB), and the path goes into the text box.
  They stay until deleted. **Uploads** in ⚙ Settings, and in tabit's
  **Settings… → Remote**, shows how much the folder holds (Nearby's files
  too) and deletes the day folders older than a number of days: now, with
  **Delete them now**, or every hour, with its check box (off by default; it
  runs at once when turned on). Only folders named like a day go; a chat
  that shows a deleted file can no longer open it.
- Manage tabs: ＋ opens a Terminal, an AI (from tabit's AI list, in tmux, a
  fresh session), or a Serial session. Connect is there too when this
  machine has the connect tool. You name it and pick a group. Terminal and
  AI also pick a folder by browsing this machine (or typing a path). A
  blank connect password keeps the one saved on this machine; the page
  never receives it. Each tab's ⋯ renames it,
  sets its group, moves it or closes it. Closing an AI tab stops its agent
  and its tmux session, after you confirm. Closing a note with unsaved
  changes asks once more; tabit then keeps its text in
  `~/.local/share/tabit/closed-notes/` and closes it. The last tab cannot be
  closed from the page, because that would quit tabit.
- Manage groups: a group's ⋯ asks whether to open a new tab in that group
  (you can still change the group) or to change the group: rename, colour,
  collapse or expand in tabit, move, or remove. The ⋯ on **No group** opens
  a tab with no group, or turns those tabs into a new group.
- The desktop keeps showing the tab it was showing.
- Each tab keeps the message you had typed but not sent, until you send it
  or close the tab.
- An AI tab in tmux that the desktop is not showing fits its pane to the
  phone while you look at it, and gets its own size back about 45 seconds
  after you leave it.
- ⚙ Settings: **Text size** (S to XXL) for this browser, on both pages; the
  screen keeps its own A− / A+. The ⚙ shows even with typing off, and then
  holds only the text size. Then the three AI defaults (tmux, Claude bypass, fresh after
  reopening); Claude accounts, and Codex accounts when Codex is installed,
  with their login state, **Add**, and **Log in** (**Log in again** for one
  that is logged in). A Claude login that Anthropic refuses shows **login
  expired**; **not checked** means that tabit could not find out (no network,
  or a token that Claude renews when it runs next). For Claude tabit runs
  `claude auth login` itself, the page shows the login link, and you paste
  the code back; for Codex it runs `codex login --device-auth`, and the page
  shows the link and a one-time code to type on that page; **Check for updates** and **Update now**,
  which restarts tabit when it is done; and **Restart tabit**. Tabs outside
  tmux close on a restart; tmux tabs keep running. On Linux an update
  needs sudo without a password, and a restart or an update waits until no note has
  unsaved changes: their questions would open on a desk nobody is at.
  *Remote access* and *Allow typing* can only be switched in tabit's own
  Settings: off by mistake, the phone could not turn them on again. *Allow
  opening files* and *Allow the desktop view* can be switched in the page
  too, but only in a browser on this computer. New tab's AI
  also picks a Claude account once there is more than one.

**Allow opening files** — tap a path or a note tab to read the file. Only
files under your home and `/tmp`: text, and png, jpg, gif, webp and svg images,
up to 8 MB. Key and password files are never shown.

**Allow the desktop view** (off by default; Rust tabit, X11 sessions only) —
a 🖥 button in Tabit Chat opens **Desktop**: this computer's whole screen as
a picture that refreshes about once a second, for when you are away and must
sign in again somewhere. It also needs **Allow typing into tabs**.

- Tap = click, double tap = double click, long press = right click. − / ＋
  zoom to 2x and 3x; drag to move around when zoomed.
- Keys: Esc, Tab, Enter, ⌫, Ctrl+A / C / V / Z, Ctrl+Shift+C / V (copy and
  paste in a terminal), the arrows, wheel up / down, and **IME**, which
  presses Super+Space to switch the desktop's input method.
- The text box types on the desktop. It shows what you type; tap the eye
  button to hide it (for a password). ↵ presses Enter after the text.
- Chinese, emoji and other characters the keyboard has no key for work too:
  the whole text is then pasted (Shift+Insert) in place of typed. English
  is pasted too while a Chinese input method is on, or it would come out as
  Chinese. With the eye closed it is not: the page asks you to tap IME
  first, so a password stays off the clipboard. A pasted text is on
  this computer's clipboard for about a second, then the text you had copied
  is put back (a copied picture is lost). If nothing on the screen takes the
  text, the page says so, Enter is not pressed and the text is back in the
  box.
- Inputs do not pile up and land later. When the connection stalls, a tap
  or a text that waited too long is dropped and the page says so, with
  everything asked behind it; so is what was still waiting when you left
  the page. One that had already left the phone may still arrive: the page
  then tells you to look at the screen first.
- **On a Mac** (a test for now) a small program of its own, **tabit Desktop**
  (inside tabit.app),
  sees the screen and presses the keys. macOS must allow it once, in System
  Settings > Privacy & Security: **Screen Recording** for the picture, and for
  the input **Accessibility**, which macOS 27.3 calls **System & App Protection
  Override**. There, add tabit Desktop (Finder shows it: drag it into the
  list) and choose **Override System
  Protections**: macOS warns that it could then read and change all your data.
  tabit itself, and the programs in its tabs,
  do not get these. An update of tabit leaves it as it is, unless the update
  brings a new tabit Desktop: then allow it again. The buttons send ⌘ in
  place of Ctrl. Text goes in without the clipboard, also while a Chinese
  input method is on. A tap on the Dock opens the icon you tapped and leaves
  the pointer where it is, or the Dock would grow and move its icons. Only the
  main screen shows.
- The picture shows everything on the screen, also other programs' windows
  and a browser's own sign-in windows. The mouse pointer is not in it; a dot
  marks your last tap.
- Whoever can open your Tabit Chat can then use this computer as if sitting
  at it. The page has no way to turn this switch on. That is no hard wall:
  **Allow typing into tabs** already gives the page a shell on this
  computer, and a shell can change tabit's settings file. Typed text is
  never logged or stored by tabit.

## On a laptop or desktop browser

The page looks like tabit itself: tabs on the left (the open one marked), and
the tab or file on the right. Drag the gap between them to set the list
width; double-click it to reset. 🔔 shows a browser notice when an AI tab goes
from working (or ↻, background work still running) to ready or blocked.
