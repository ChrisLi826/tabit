<p align="center">
  <img src="tabit.svg" alt="tabit logo" width="96">
</p>

<h1 align="center">tabit</h1>

<p align="center"><b>Every piece of work becomes a tab you manage.</b></p>

<p align="center">
  <a href="https://github.com/ChrisLi826/tabit/releases/latest"><img src="https://img.shields.io/github/v/release/ChrisLi826/tabit?display_name=tag&sort=semver" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue.svg" alt="License: MIT"></a>
</p>

tabit is a GTK terminal for Linux, with a trial version for macOS. Shells,
serial consoles, SSH, AI agents, tmux sessions, notes and files all live in
one tab list down the left of one window. Tabs sit in colour groups, and every
AI tab shows its status.

**Tabit Chat** lets you talk to your AI tabs from your phone or laptop, as a
chat, over Tailscale. With tabit on more than one computer, all their chats are
in one list. The tab list itself is there too, live, and you can type into any
tab.

Native GTK + VTE. No Electron, no pip. One install script.

<p align="center">
  <img src="assets/hero.png" alt="tabit 3: colour groups of serial, SSH, AI, tmux, shell and note tabs with the status of each AI, and the serial console of a router" width="900">
</p>

### New lately

- **In Traditional Chinese too (繁體中文).** The window, its menus and messages,
  Tabit Chat, the Planner and the notes. It follows your computer's language.
- **All your computers in one Tabit Chat.** Read and answer the chats of your
  other computers, start a new one there, and see how much of their AI limits
  is used. AI tabs can write to each other across computers.
- **Desktop view.** See the whole screen of a computer from your phone, and
  click and type on it. For Linux (X11) and Mac.
- **tabit for the Mac** (trial) is one app that you drag to Applications.
- **A faster, calmer Tabit Chat.** Measured from v3.1.0 to v3.1.1, the list does
  about 40 times less work while an AI runs, and a chat opens in half the time.
  It has a light mode, one family of line icons, and question cards that are
  easy to tap.
- **Passwords from your phone.** When a command in an AI tab asks for a
  password, a card in its chat asks you.

### New in tabit 3

- **Rewritten in Rust.** tabit is now one native program: GTK + VTE through
  Rust, with no Python at run time. It uses much less memory than v2, and
  the in-app update checks each download with `SHA256SUMS`.
- **Live tiles.** Tabit Chat has a new look, built from tiles in the style of
  Windows Phone's Metro: every chat is a coloured tile that shows its state
  and its latest line, and a chat's bubbles take its tile's colour. The
  classic look is one tap away (⊞).
- **Knowledge.** Your Markdown notes as a small wiki: links both ways, search,
  a map, and sync with a private GitHub repository. A guided window sets it
  up. An AI can add notes by itself, if you turn that on: you pick which Claude,
  Codex or Antigravity account does it.
- **Planner sub-items**: tick off the steps of a card one by one.
- Left out on purpose: the two-pane split view, and Telegram (Tabit Chat over
  Tailscale does that job better).

tabit 3 is the **Stable** release. tabit 2 (Python) is still there as the
**Python** release channel, for anyone who wants to go back.

## Every kind of work is a tab

| Your work | Its tab |
|---|---|
| A board on a USB serial port | **+ Serial**: `screen`, `kermit` or `picocom`; or `ssh` / `telnet` to a console server |
| A shell, here or over SSH | **+ Terminal**, or **+ Command** for any command line (`ssh root@192.168.1.1`) |
| An AI agent: Claude, Codex, Grok and more | **+ AI**: in a folder you pick, under the account you pick; it can run inside tmux, so it keeps working while tabit is closed |
| A long-running tmux session | **+ tmux**: attach to one or make one |
| A note, a Markdown file, an image or a PDF | **+ Open**: an editor with a Markdown preview; images and PDFs open rendered |

Then every tab works the same way:

- **Colour groups**: one colour per project; collapse what you are not using.
- **Status at a glance**: an AI tab shows ▶ working, ❚❚ idle, ? needs you, ✔ ready,
  ↻ replied with work still running (sub-agents, shells or monitors; hover to
  see which). A popup says when an agent finishes or wants you.
- **Account, model and effort per AI tab**: each Claude or Codex tab has its
  own login, model and thinking effort, and several logins stay signed in at
  once. Switch any of them and the tab goes on with the same conversation.
- **Safe when memory runs low**: each agent runs in a systemd scope of its own,
  so the system's out-of-memory killer takes one tab, not tabit with all of
  them. Before it gets there, tabit puts the idle AI tab used longest ago to
  sleep; open it, or send it a message from Tabit Chat, and it goes on with
  the same conversation.
- **Record Log**: keep what a serial, Connect or shell tab prints in a clean text
  file of your choice, with the time of each line if you want.
- **Quick commands**: the bar under a terminal keeps the commands you use
  often. One click runs one, or one press when you give it a shortcut.
- **Two side by side** (tabit 2 only): pin any tab to a right pane.
- **Remembered**: the next start brings back the same tabs. tmux-backed agents
  are reattached in the middle of what they were doing.

## Remote: your AI tabs on your phone

**Settings… → Remote → Connect a phone…** shows every step and a code to scan.
tabit sets up [Tailscale](https://tailscale.com) (free) on this computer, then
serves a page to your own devices only. The phone needs the Tailscale app too,
logged in to the same account. Then add the page to its home screen.

**Tabit Chat** is what the address opens, once **Let the phone type into tabs**
is ticked in that window: talk to the AI agents on your computers (Claude,
Codex, Grok or Antigravity) in chat bubbles, not in a terminal.

<p align="center">
  <img src="assets/chat-hero.png" alt="Tabit Chat in the live tiles look, on a desktop browser and on a phone: coloured chat tiles with their status, and an open chat whose bubbles take its tile's colour" width="900">
</p>

- **Live tiles**: the chat list is a wall of tiles, one colour per chat. A
  tile shows the chat's state (working, needs you, done, asleep) and its
  latest line; the Planner tile on top shows what is next today. Open a chat
  and its bubbles and Send button wear the same colour, so you always know
  where you are. ⊞ switches between the tiles and the classic look, ☀ between
  dark and light.

<p align="center">
  <img src="assets/chat-tiles.png" alt="The live tiles chat list on a phone" width="300">
</p>

- **Chats**: each chat is an AI tab (Claude, Codex, Grok or Antigravity) in a folder you
  pick. Replies stream in, and Markdown and code show properly.
- **Account, model and effort**: pick them in **New chat**, or switch them
  later from a chat's ⋯ settings: login, model and thinking effort for
  Claude and Codex, model and effort for Antigravity. The chat goes on with
  the same conversation.
- **Questions**: Allow / Deny cards for commands and edits, choices as
  buttons, a card when a command asks for a password, and **Stop** to end a
  turn.
- **Planner**: your own to-dos and dates in one Markdown file, with its
  own AI chat that keeps it and tells you what is coming up. A card can
  have sub-items to tick off one by one.
- **Desktop**: see the computer's whole screen and click, type and press keys on
  it, for when you are away and must sign in again somewhere. It can be the
  screen of another of your computers too. Off until you turn it on at that
  computer, in **Settings… → Remote** (X11 sessions on Linux, and Mac).
- **Files and photos**: attach with the paper clip, paste or drag and drop; tap a path
  in a reply to open the file.
- **Status**: see which chats work, need you, or still have background work
  running; the bell tells you when one is done. Each AI login's usage shows on
  top, for each computer: how much of its limits is used, and when they start
  again.

### All your computers in one list

<p align="center">
  <img src="assets/chat-computers.png" alt="Tabit Chat on a phone with two computers: the chats of a desk PC and a MacBook Air in one list, and the New chat window that starts one on the MacBook Air" width="620">
</p>

With tabit on more than one computer, each Tabit Chat shows the chats of all of
them. They find each other by themselves when they are logged in to the **same
Tailscale account** and have Remote on, with typing allowed. Nobody else's
computer is asked or shown.

- **Use any chat from here**: read, write, answer, send files, stop.
- **Start one there**: ＋ asks **On** which computer. The folders, logins,
  models and past conversations to pick from are those of that computer.
- **AI tabs write to each other**: a line like `@macbook-air/build: please test
  it` in an AI's reply is typed into that tab, and its answer comes back. Each
  message is a turn of the other AI; they stop after 6 without a word from you.
- A computer that is off turns grey and says when it was seen last.

More: [docs/chat.md](docs/chat.md).

**The terminal view** (`>_` in the chat, or `/terminal`) is your tab list
itself, live:

<p align="center">
  <img src="assets/remote-phone.png" alt="The terminal view on a phone: Needs you, groups, tabs and AI status" width="300">
</p>

<p align="center">
  <img src="assets/remote-laptop.png" alt="The terminal view in a laptop browser: the tab list on the left, a blocked AI agent on the right" width="900">
</p>

- **See**: every group and tab, and which agents need you, updated live.
- **Type** (a switch, off by default): read a tab's screen and type into it:
  answer an agent, run a command on a shell, or use a serial console.
  Attach a file or a screenshot.
- **Manage**: open, rename, move and close tabs and groups from the page.
- **Read files** (a second switch): tap a path to read the file.

On a laptop browser it looks like tabit itself. More: [docs/remote.md](docs/remote.md).

## Install

```sh
git clone https://github.com/ChrisLi826/tabit.git
cd tabit
./install.sh      # apt deps + ~/.local/bin/tabit + app menu entry
~/.local/bin/tabit &
```

`install.sh` downloads the tabit 3 build that matches the checkout from the
[releases page](https://github.com/ChrisLi826/tabit/releases) and checks it
against `SHA256SUMS`. With no download for it (or no network), it builds the
code with `cargo` instead (needs a Rust toolchain and
`libgtk-3-dev libvte-2.91-dev`). A release tarball
(`tabit-linux-x86_64.tar.gz`) installs the same way, with no download.

To remove: `./install.sh --uninstall`

In-app **Check for updates** installs the newest release of your **Release
channel**, set in tabit's settings:

| Channel | What you get |
|---|---|
| **Stable** (default) | tabit 3 releases |
| **Develop** | tabit 3 pre-releases too: new things first |
| **Python** | tabit 2, the previous version |

Coming from tabit 2: on Stable, **Check for updates** offers tabit 3. Your
tabs, settings and chats carry over, and the Python tabit is kept as
`~/.local/bin/tabit.python-bak`. To go back, pick the **Python** channel in
tabit 3 and **Check for updates** (it runs apt with sudo, so do it at the
desk, not from your phone). tabit 2.5 itself has no Python channel, so it
will offer tabit 3 again; say no to stay. `./install.sh --python` installs
the Python tabit from a checkout.

May ask for your sudo password for apt.

### macOS (trial)

tabit runs on a Mac with Apple Silicon (M1 or newer) and macOS 15 or newer.
It is new, so expect rough edges, and please
[open an issue](https://github.com/ChrisLi826/tabit/issues) when you meet one.

1. Download [tabit-macos-arm64.dmg](https://github.com/ChrisLi826/tabit/releases/latest/download/tabit-macos-arm64.dmg),
   open it, and drag **tabit** to **Applications**.
2. Open tabit. The app has no paid Apple signature, so macOS stops it the first
   time: go to **System Settings > Privacy & Security**, scroll down, and choose
   **Open Anyway**. This is needed once.

All it needs is inside the app. The Command key does what Ctrl does in tabit's
shortcuts.

- To update: **Check for Updates** in Settings.
- When you had tabit from Terminal before: quit it first, and after the new one
  has opened, move the old one (in the Applications folder of your home folder)
  to the Trash.
- To remove it: drag the app to the Trash. Your chats and settings stay in
  `~/.local/share/tabit` and `~/.config/tabit`.
- Without a browser, in Terminal. This one asks nothing the first time:
  ```sh
  curl -fL https://github.com/ChrisLi826/tabit/releases/latest/download/tabit-macos-arm64.tar.gz | tar xz
  ./tabit-macos-arm64/install.sh      # ~/Applications/tabit.app + ~/.local/bin/tabit
  ```
- The Desktop view needs **Screen Recording** and **Accessibility** in System
  Settings > Privacy & Security; then restart tabit. The AI tabs run inside
  tabit, so they get the same rights.

## Requirements

These are for Linux; for a Mac see above.

- Linux with GTK3 + VTE + GtkSourceView 4 (X11 or Wayland). Ready-made
  builds are x86_64 for Ubuntu 22.04 or newer; other machines build with
  `cargo`
- WebKit2 for the note Markdown preview (tabit 2 also needs `python3-markdown`)
- libnotify for AI status notifications
- `screen` and `picocom` for serial sessions (`kermit` and `telnet` too, when
  you add them)
- Tailscale for Remote (tabit can install it for you)
- Tested on Ubuntu / Xubuntu

`install.sh` installs these from apt. Tailscale is not part of it: tabit offers
to install it when you turn Remote on.

## More

- [Using tabit](docs/usage.md): every button, key and shortcut; restore, tmux, two panes (tabit 2)
- [AI agent status](docs/ai-status.md): the popup and the count row
- [Remote](docs/remote.md): setup, the four switches, what the page can do
- [Tabit Chat](docs/chat.md): talk to Claude, Codex, Grok or Antigravity on your computers in chat bubbles, from any device
- [Knowledge](docs/knowledge.md) (tabit 3): your notes as a small wiki, on GitHub or on this computer only
- [Telegram](docs/telegram.md) (tabit 2 only): pushes to your phone, and tasks sent back to an agent
- [Releasing](docs/releasing.md): versions and codenames (for maintainers)

## Where tabit fits

If you already use **tmux** or **Tilix**, keep them for session persistence
inside a host and for many-way tiling. tabit is a **session dock**: many
independent VTE terminals (and notes) as one tab list, especially when you
juggle **serial boards**, **SSH consoles**, and **several AI CLIs** and want
at-a-glance status without tiling windows by hand. With Remote, that same tab list goes
with you.

## Roadmap

- Saved session profiles (named serial/ssh setups)

## License

MIT
