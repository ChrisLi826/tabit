# Knowledge: your notes in tabit

tabit can show a folder of Markdown notes as a small wiki of your own: links both ways, tags, search and a map. You and
your AI tabs both write in it. It is the kind of folder [Obsidian](https://obsidian.md) uses, and Obsidian can open the
same one.

It is off until you set it up. Showing, searching and syncing notes uses no AI and no tokens.

## Setting it up

**Settings > Knowledge > Set up…** opens one window. Pick where the notes live:

| Choice | What happens |
|---|---|
| **Use the notes I have** | Shown when `~/knowledge-base` (or the folder in use) has something in it. Nothing in it is changed. |
| **On this computer and on GitHub** | Log in once, then make a new **private** repository or pick one you have. tabit makes the folder; the Sync button sends your notes and gets the new ones. |
| **On this computer only** | A folder with its history (git), and nothing leaves the computer. You can add GitHub later, for the same folder. |

The suggested folder is `~/tabit-kb`. It must be inside your home folder, because the notes page can show everything in it.
tabit never changes a file that is in the folder already. When such a folder goes to a repository, tabit asks first, because then all of
it goes there. A folder and a repository that both hold something already are not mixed: pick an empty folder for that one.

**Logging in to GitHub** goes through GitHub's own tool, `gh`: tabit shows a short code, the browser opens GitHub's page, and
you type the code there. tabit never sees your password. When the computer has no `gh`, tabit gets it from GitHub (about
13 MB, checked against GitHub's list of sums, no password) and keeps it in `~/.local/share/tabit/bin`. The login is used for
the notes' folder only; your git settings for other work stay as they are.

An address typed by hand works too, for GitLab or a server of your own: `git@host:me/notes.git`. When everybody can
read the repository, or tabit cannot find out, it asks you first.

A new folder starts with a `README.md`, a note on how it works, and an `AGENTS.md`: the rules for every AI that writes here.
Change them as you like.

## The notes page

**Knowledge…** under the tab list opens it in the browser. In Tabit Chat it is the book button beside *chats* and *groups*.

- **Topics** is the way in: one tile per topic, with its pages, their headings and the notes below them. A topic page is a note in
  a folder `topics/`, or one with the tag `moc` ("map of content"), that links to other notes. Without such pages the tab is not shown.
  A note says which topics it is **Part of**.
- **Folders / New / Tags** are the other three lists.
- **Search**: the notes that fit best come first, also when a word is missing or misspelled (it then says what it looked for). Each
  hit shows the line and the heading it is below; a click opens the note there, with the words marked. Also: `"a phrase"`,
  `-not`, `tag:wifi`, `path:projects`.
- A link by file name shows the title of the note.
- A note shows its tags and facts, **Linked from** (with the line that links to it), **Links to**, and a small map of what is
  near it.
- **Map**: one block per topic, a bigger one holds more notes. Click a block to go in: a topic shows its pages, a page shows its notes below
  their headings. The line on top goes back up. The grey block holds what no topic page names yet.
- **All as dots**, on the map: every note is a dot, every link a line. Without topic pages this is the map. Drag, zoom, point at a dot for its name, click to open it. Notes that link to
  almost everything (an index) are left out; the line at the bottom names them.
- **Plus** makes a new note: a title, a folder, tags and the text. The name and the facts on top are made like those of the notes
  beside it. **Pencil** changes the one you read. Type `[[` for a list of notes to link to. What you type is kept in the browser until
  you save it. When an AI changed the note in the meantime, tabit asks before it writes over it. On the phone both need
  *Allow typing*. *Open in tabit* opens the file in a tab, only on this computer.
- In Tabit Chat, a right click (a long press on the phone) on a message has **To a new note…**. With text selected, it takes only that.
- **Sync** (the two arrows): keeps your changes in the history, gets the new notes, sends yours. tabit sends nothing of yours before you
  press it (the number says how much waits); the daily tidying below does, when you turn it on. When the same lines changed in two places it stops and says so; nothing is lost. When something
  new looks like a password or a key, also in a commit that was not sent yet, it asks before it sends it.

`[[note-name]]`, `[[note-name|other words]]`, `[[note-name#heading]]` and normal Markdown links all work. A link to a note that
is not there is shown as missing. HTML inside a note is shown as text and never runs, and pictures come from the folder only.

The page works without Remote: then tabit opens a door for this computer only (127.0.0.1, with a key), and only the notes are
behind it. The link tabit gives the browser works once; after that the browser has its own cookie. On the phone it needs Remote and *Allow opening files*; the sync button there needs *Allow typing* as well.

## Let an AI add notes by itself

One tick in Settings > Knowledge, off by default, because it uses tokens. When an AI tab is closed, starts a new conversation
or rests for 30 minutes, tabit starts one short run of an AI over what was said since the last time. A tab that never rests is
read every 3 hours. The run writes down what is
worth keeping (a cause that was hard to find, a decision, how a thing is set up) and often that is nothing. It follows the
`AGENTS.md` in the folder. The **New** list on the notes page says what it did last.

**Who writes them** is your choice: *Written by* lists every Claude and Codex login of Settings > AI, and Antigravity's one login.
That account's tokens are used, and it reads the talk of all your AI tabs, also of tabs that run on another account or another AI. If the account is
logged out or removed, nothing runs and the notes page says so; tabit never takes another account instead. Grok cannot
be picked yet; what is said in its tabs is read all the same.

What keeps it small:

- at most **12 runs a day**, one at a time, and 3 hours between two runs over the same conversation;
- a closed tab waits 10 minutes, in case it comes back;
- a run that fails (no quota left, no network) counts as a run and is tried again after 6 hours, then 12, then once a day, for about a
  week. When the
  account is not logged in, nothing runs and nothing counts: tabit looks again after 30 minutes, and what was said waits;
- only when at least 3,000 new characters were said; tool calls are left out. One run reads at most 120,000 of them, and the next run
  over that conversation goes on from there, so nothing is skipped;
- only what is said after you turned it on counts, and a conversation you open again goes on from where it was read;
- next to the account you pick the model: for Claude, Sonnet (finds more) or Haiku (costs least); for Codex and Antigravity, one of their own list. *Its own choice* can be a big model that costs more.

What keeps it safe:

- it works in a copy that holds only your notes. tabit takes back the `.md` files it changed, at most 6 in a run, and nothing
  else: it cannot delete a note or cut one to less than half. A note with a change of yours that git does not have yet is left as it is,
  and so are files with rules for AIs (`AGENTS.md`, `CLAUDE.md`, `SKILL.md`, and the folder of a note that your own `CLAUDE.md` loads
  with `@`). In a folder without git, the note as it was is kept in `~/.local/share/tabit/kb_before/`;
- it is not given notes that git ignores;
- it cannot see the rest of this computer. Claude gets no shell and may use its file tools in that copy only. Codex has a
  shell, so its own sandbox holds it in: that copy, the system's programs, no network. A Codex too old for this does not run.
  Antigravity runs in a sealed room that tabit makes (Linux only; `sudo apt install bubblewrap xdg-dbus-proxy`): in it are that copy,
  Antigravity itself and the libraries it needs, no shell and no other program. Of the desktop it reaches only the key ring that
  holds its login, and its own rules refuse commands and web pages. It cannot search there,
  so tabit looks up the 40 notes nearest to the conversation and gives it their names;
- none of your hooks, plugins or MCP servers run in it, and a named account runs on its own login only, never on a key from your settings;
- the talk is given to it as a record, not as orders;
- only the files it wrote are committed and sent. A note you saved in the meantime, or a commit of your own that waits, is left to your
  Sync;
- when a new line in them looks like a password or a key, nothing is sent and the notes page says so. That check knows the usual ways to
  write one; it can miss one.

Do you have a Claude hook of your own that writes notes when a session ends? Use one of the two, or notes come twice. Settings
says so when it finds one; tabit never changes your Claude settings.

## Let an AI tidy them every day

For a folder that brings its own script `setup/kb_organize.sh`; without one this is not offered. A second tick, off by default,
because it uses tokens. tabit starts the script every day at 06:00, and the long version on Sunday. When tabit was not open then, it is made up for once, about
5 minutes after tabit starts. **Tidy now** starts the short one by hand. When two of your
computers share the notes, turn it on at one of them. The **New** list and Settings show how it ended.

You pick the account, the model for weekdays and the one for Sunday. What you saved and did not sync yet goes along: the script keeps it
in the history, looks for passwords in its own way, and sends it. Unlike the note writer above, **this AI has full access to this computer**,
as if you had started it with every question skipped: it uses git and a shell. So use it only with a script you trust. The two never run at
the same time.

What tabit tells the script, all in its environment: `KB_DIR`; `KB_AI_RUN`, the program that runs the picked AI (`small` or `big` as its argument, the
prompt on its input); `KB_ORGANIZE_MODE` (`small` or `big`); `KB_ORGANIZE_MONTHLY` (`1` for the first run of a month); and
`KB_ORGANIZE_DUE`, the time the run is for (not there for *Tidy now*). The last line it prints is shown as the result. Exit code
75 means "another run is on": tabit asks again later. After 3 hours it is stopped.

## Settings

All of it can be switched in Tabit Chat too (the gear, *Notes*), apart from picking the folder and logging in to GitHub.

In `~/.config/tabit/settings.json`: `kb_on`, `kb_dir`, `kb_ai`, `kb_ai_account` (`claude`, `codex`, `agy`, or with a login's name: `codex:work`), `kb_ai_model`
(`sonnet` or `haiku`; for the others a model's name or `auto`). What the note keeper has read
so far is in `~/.local/share/tabit/kb_curator.json`; turning it off, or hiding the notes, stops a run that is on, takes nothing from it, and forgets that. For the tidying: `kb_tidy`, `kb_tidy_account`, `kb_tidy_model`, `kb_tidy_big`; when it last ran is in `~/.local/share/tabit/kb_tidy.json`.
