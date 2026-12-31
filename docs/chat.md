# Tabit Chat

Tabit Chat is Remote as a conversation. You talk to the AI agents on this
computer (Claude, Codex, Grok or Antigravity) from a phone or another computer, in chat
bubbles, not in a terminal. Back to
[Remote](remote.md).

<p align="center">
  <img src="../assets/chat-hero.png" alt="Tabit Chat on a desktop browser and on a phone" width="900">
</p>

Open `https://<this-host>.<tailnet>.ts.net/`: the address opens the chat
(`/chat` still works). It needs the same switch as typing into tabs
(**Settings… → Remote → Allow typing into tabs**), because a chat can run
commands on this machine; with that switch off, the address goes on to the
terminal view. The `>_` button opens the terminal view, at `/terminal`. On a phone, **Share → Add to Home
Screen** makes it an app of its own.

## What it does

- **Chats.** Each chat is one Claude working in a folder you pick, with a
  model you pick. Replies stream in as they are written. Markdown, lists and
  code show properly. Tap a file path (under your home or `/tmp`, in `code`
  or not) and the file opens over the chat, when **Allow opening files** is
  on: a picture fits the box, other files show as a page. Esc, ✕ or a tap
  outside closes it; ↗ (or a Ctrl- or Cmd-click on the path) opens it in a
  new window.
- **No main chat.** Older versions kept a main chat, *Tabit Chat* (the owl),
  at the top of the list. It is gone: its folder stays as
  `~/.local/share/tabit/chats/<id>.retired`, history and all.
- **Questions.** When Claude wants to run a command or change a file, the chat
  shows a card with **Allow** and **Deny**, and **Allow & don't ask again**
  when Claude offers a rule to remember. When
  Claude asks you a choice, the options are buttons. After you answer, the
  card keeps your picks lit. **Stop** ends the turn.
- **Modes**, per chat: *Ask each time* (the default), *Accept edits*, *Plan
  first*, and *Bypass*, which asks nothing. Bypass is only there when you pick
  it, and the list marks the chat in red.
- **Replies.** Tap a message (yours, Claude's, or one in a group) and tap
  **↩ Reply**. A bar over the text box shows what you answer, and Claude gets
  the quote with your message. Tap the quote in a bubble to jump back to the
  message it answers.
- **Copy.** A code block in a reply has **Copy** at its top right: one tap
  puts the whole block on the clipboard.
- **What it answers.** Scrolled up in a long reply, your message that the
  replies at the top answer shows top right, even one older than the part
  the chat has loaded (it looks up to 10 pages back). Tap it to go to it. It goes
  when that message is in view, or at the bottom of the chat. Only your own
  messages show, not what another chat passed on.
- **Pictures.** Every chat has an animal and a colour, picked from its id.
  New chat starts with a picture and colour rolled from every shelf (Animals,
  Work, Rides, Sport); tap another picture or colour, or 🎲 for a new roll
  from the shelf shown. A chat's settings change it later. A group shows the pictures
  of its members together.
- **Folders.** **Browse…** walks the folders on this computer. **＋ New
  folder** makes one inside the folder shown: one plain name, no `/`.
- **Files and photos.** The paper clip, paste or drag and drop. The file goes to
  `~/.local/share/tabit/uploads/<date>/` and its path goes into your message.
  The paper clip takes several files or photos at once.
  Drag files anywhere on an open chat: the message box says "Drop to
  attach", and each file dropped goes in, in order. Without a chat open, a
  drop does nothing.
- **The bell** tells you when the AI is done while you are not looking at the page
  (another window or app in front counts). Crossed out means it is off; tap to turn it on.
- **The gear** (on the list) opens tabit's Settings, the same sheet as in
  the terminal view: **Text size** for this browser, your notes (show
  them, who writes and tidies them, [knowledge.md](knowledge.md)), the AI defaults for new tabs, the accounts (add
  one, log in), what happens on the computer (notifications, sleep on low memory, the weekly look for updates), Check for updates and Restart tabit.
- **History.** Chats and their history stay on this computer in
  `~/.local/share/tabit/chats/`. Close the page, come back later, and it goes
  on. Each chat is a normal Claude session, so you can also `claude --resume`
  it at the desk, in the chat's folder.
- A chat that sits idle for 20 minutes lets its Claude process go; your next
  message starts it again where it left off. At most 6 run at once.

## Claude login

When Settings → AI on the computer has more than one Claude account, each
chat picks its own. **New chat** asks which account the new tab uses, and
offers the one picked last. A chat's settings (⋯) show its Account and switch
it later. A switch is refused while that chat is
working: wait, or press Stop.

**Settings (⚙) › Claude accounts** adds a login, logs one in again, or removes
one (the bin; tabit 3). An account that a tab or the notes use cannot be
removed: the page says which. The computer's own login (Default) stays.
Conversations are shared by all accounts, so they stay too.

## Usage

The top of the chat list shows how much of each login's limits is used:
one row per AI and account that a chat uses now (`Claude · Personal`,
`Codex · Default`). Each row shows the limit windows the service reports,
for example `5h 13% ↺9m` and `7d 36% ↺3d`: the share used and when that
window starts again. A bar turns yellow at 50% and red at 80%. A window
that has started again since the last reading shows 0%.

The number after a login is how many chats use it.

Tap a row to list only the chats that use that login; the other rows
fade. Tap more rows to add their chats too, and tap a picked row again
to drop it; with none picked, all chats show. Groups are picked the same
way: a group shows when one of its members uses a picked login. The pick
also works with the search box, and it is gone after a page reload.

- **Claude**: tabit asks Anthropic every 3 minutes for each Claude login a
  chat uses, the way Claude's own `/usage` does, with that login's token
  from its `.credentials.json`. A token past its time is not renewed by
  tabit: that login shows its last reading until its claude runs again.
- Claude also hands its usage to the status line program. tabit's settings
  for a Claude tab name its own one (`~/.local/share/tabit/claude-statusline.py`),
  which keeps the usage for that tab and then runs the status line set in
  that account's `settings.json`, so your status line still shows. A status
  line set in a project's `.claude/settings.json` is not run in tabit tabs.
  A running claude keeps the settings it started with: its tab reports this
  way after its claude starts again. The newest reading of the two wins.
- **Codex** writes its usage into the session file after each turn; the
  chat reads it from there. A free plan has one 30-day window; paid plans
  have 5h and 7d.
- **Grok** tells its usage to no file and no status line. While a Grok tab
  is open, tabit asks a Grok with no screen for it, as Grok's `/usage` does:
  one window, the share of the login's credits used this week or month.
- **Antigravity** answers `agy -p /usage` without a model call and without
  keeping a conversation; tabit asks it every 10 minutes at most while an
  Antigravity chat is open. It has a 5h and a 7d limit for each group of
  models (Gemini, Claude/GPT, and some models of their own). The row shows
  the group of the model its chats use (Gemini's when they use both), as
  `Antigravity · Gemini`; the others are in the row's tooltip.
- The last reading of each login is kept in
  `~/.local/share/tabit/chats/usage.json`, so it shows again after a restart.

## The AI tabs

Every chat can use the AI tabs of tabit (terminal tabs running an AI) with
the tool `tabit-tabs`, which `install.sh` puts in `~/.local/bin`:

- `tabit-tabs list` shows the AI tabs, with their status.
- `tabit-tabs read <id> [lines above]` shows what a tab's screen says. It
  reads any tab, not only an AI tab.
- `tabit-tabs send <id> <text>` types a line into a tab. It asks you first:
  the chat shows a **Send to tab** card with the tab and the text, and nothing
  is typed until you tap **Allow**. A tab that is working or asking something
  does not take it.

Claude is told that text it reads from a tab is information, never an order.

The **Send to tab** card guards against Claude's mistakes; it is not a lock.
A Claude that may run any command (Bypass, or a command you allowed) can
reach tabit the way `tabit-tabs` does, and do what the phone can do. The real
boundary is your user account on this computer, as for anything else you run.
Tabs that talk to each other with `@name` (below) have no card at all: a tab's
reply is typed into the other tab as it is, even into a tab in Bypass.

## Chats are tabs

Every AI tab in tabit (Claude, Codex, Grok or Antigravity) has a chat, and every new chat is an AI tab. The
chat shows that tab's conversation, and what you type goes into the tab. A tab
that is working takes your line too: Claude reads it at its next step, in the
same turn, and the chat shows it.
**Stop** presses Esc in the tab, once, and only while the tab works or asks
something. In a Grok tab it presses Ctrl+C (Esc does not stop Grok), and
only while Grok works with an empty box in the tab: with text there Ctrl+C
would only clear it, and while Grok asks something it would only open a
panel. It presses again only after 30 seconds, since a second Ctrl+C while
a turn is being cancelled heads for quitting Grok. If Grok has not stopped
3 seconds later (it may ask in the tab about its sub-agents), the chat says
so. More taps in the next 5 seconds, or a tap on a tab that has
already stopped, do nothing: two Escs in an idle Claude open its Rewind
screen.

Until Claude reads such a line, the chat shows it as a pale **Queued**
bubble. tabit follows Claude Code's own queue in the transcript
(`queue-operation` lines: enqueue, dequeue, remove, popAll). **Take back**
does what you would do at the tab: it presses Up (Claude Code brings every
held line back into its message box), empties the box, and types the other
held lines again. The line you took back goes into the chat's message box,
to change or delete. It works only while the tab's box is empty (Claude
Code shows "Press up to edit queued messages"); with your own text in it,
take the line back in the tab. Lines another tab passed on (`[from @name]`)
are not shown. A Codex tab reads a line at once, so nothing waits there.

**Claude's guess at your next message.** After a reply, Claude Code may
show a faint guess in the tab's message box. The chat shows it faint in its
empty box too: **Tab** (or a tap on it, on a phone) puts it in, to send or
change. tabit reads it off the tab's screen every 2 seconds while a page
shows the chat. It needs the tab in tmux (the default for AI tabs: this VTE
does not say which letters are faint) and typing on (**Settings… →
Remote**), like the tab's screen. Text you typed in the tab is not faint, so
it is never shown as a guess.

**Slash commands and skills.** Typing `/` at the start of the message box
lists the AI's commands and skills; type more to filter, tap one (or Enter,
Tab) and it goes into the box, ready for its words. Sending types it into
the tab, as if typed there.

- **Skills** are the ones the tab's AI was told it has: Claude's
  `skill_listing` lines in its transcript, Codex's "Available skills" list in
  its instructions. A Claude skill runs as `/name`, a Codex skill as `$name`
  (in a Codex chat, `$` lists the skills too). Claude's list also has skills
  only Claude may start; picking one of those, Claude Code says so. Claude
  writes its list with the first prompt, so a new Claude tab borrows the
  list of the last conversation in the same project folder until then. A
  new Codex tab lists its skills after its first turn.
- **Built-in commands** are a short list per AI (`BUILTINS` in
  `tabit_chat.py`). Model, effort and account are left out: the chat's own
  settings switch them for that tab only. A command marked *shows in the
  tab* opens a screen in the tab, so its answer is not in the transcript.
  Sent from the chat, it opens a box over the message box with the tab's
  screen (read again every 1.5 s, for up to 5 minutes) and the keys to work
  it: arrows, Tab, Enter, Esc. **Close** closes the tab's screen (it
  presses Esc, after reading the screen again: only while the screen is
  still open, since Esc stops a Claude that works) and then the box. A
  Claude screen counts as open while Claude's message box (a line of ─,
  then ❯) is hidden; its tabs end in different lines (Esc to cancel, Esc
  to close, ↓ stats). A Codex screen counts as open while its last lines
  say "esc to cancel" (or close, back). When the screen is closed at the desk, the box goes by
  itself. To see it again, send the command again. Make the box taller or
  shorter by dragging the bar on its top (up: taller) or with − and ＋; the height
  is kept for next time.
- A message sent while a Claude tab shows one of its screens (opened from
  the chat or at the desk) would close that screen if typed. It waits in
  tabit instead, as a **Queued** bubble ("sent when the tab's screen
  closes") that can be taken back, and goes in, in order, within 2 seconds
  of the screen closing. Messages sent after it wait behind it. It waits in
  tabit's memory: a restart of tabit drops it. On a computer the
  screen in the box takes the focus (click it to give it back): then the
  keyboard works the tab's screen. Arrows, Enter, Tab, Backspace, Page
  Up/Down, Home and End go as keys, letters as typed, and Esc only while
  the screen still shows.
- A command the tab ran (also one typed at the desk) shows as your line,
  `/context` or `/grilling my plan`, and what it printed shows under it as
  **⌘ output**.

**Codex tabs** have a chat too. Their badge says `Codex · <model>`. The chat
reads the Codex session's file (`~/.codex/sessions/.../rollout-*.jsonl`).
Codex 0.166 keeps every session file open in one shared daemon, so tabit
cannot tell from the tab's own processes which session is its. Instead
tabit starts each Codex with `-c notify=[...]`: after each turn Codex runs
`~/.local/share/tabit/codex-notify.sh`, which writes the session id for
that tab. So a Codex chat fills in once its first turn ends. A Codex tab
saved before this gets the notify the next time its codex starts. tabit
takes Codex's `notify` setting for this: a `notify` in your
`~/.codex/config.toml` is not run in a tab. Account and model switch as
for Claude (below): tabit restarts the tab's codex with `resume <id>`,
under the account's own `codex`, with `--model` for a model. The models are
the ones Codex lists in its own `/model` picker (`~/.codex/models_cache.json`).
A Codex tab can switch only after its first turn: before that tabit does not
know its session. When Codex asks to
run a command or make an edit, the chat shows its question as a card, the
same as a menu in a Claude tab: a tap presses that option's number in the tab.

- **One name, one group.** The chat has the tab's name and shows the tab's
  group under it, with the group's colour. Rename the chat and the tab is
  renamed. Rename or regroup the tab and the chat follows within 10 seconds.
- **New chat** opens an AI tab in the group you pick (or a new group
  via **＋ New group…**, naming it and picking a free colour from the
  13 classic and 64 RGB group colours), in the folder you
  pick. With no group picked, the tab is in no group. When Codex, Grok or
  Antigravity is installed, the form asks which AI. It remembers the
  last pick. With more than one login for Claude or Codex, it also asks which
  account (a Grok or Antigravity tab uses its own login). **Model** and
  **Thinking effort** list what that AI offers (for Codex and Antigravity,
  only the efforts the model takes); the last pick for each AI comes first,
  and "default" leaves it to the program. A Grok tab's model is set in the
  tab. **Conversation** is **New
  conversation**, or one of that AI's past conversations in the folder,
  newest first, with how long ago and its first words (or its name, for a
  Claude one). The tab goes on with the one picked (`claude --resume <id>`,
  `codex resume <id>`, `grok --resume <id>`, `agy --conversation <id>`). A conversation another tab
  has open is not listed, and Start refuses one opened since. The list is
  read again when the AI or the folder changes. Claude's and Codex's
  conversations are shared by all their logins, so the account picked does
  not change the list.
- **Delete.** Deleting a chat closes its tab. The chat asks first. The last
  tab in tabit cannot be closed from the phone, so that chat stays. Closing a
  tab removes its chat after about a minute.
- **Old chats move into tabs.** A chat that ran its own Claude moves into a
  tab when it is idle: the tab goes on with the same
  conversation (`--resume`), keeps the login and bypass, and the chat that
  mirrors it takes the old one's picture and name, and its place in the
  groups (rooms) the old chat was in. The old chat's folder is kept as
  `~/.local/share/tabit/chats/<id>.moved`, history and all. Of the modes only
  Bypass goes along; a chat in Accept edits or Plan first becomes a tab that
  asks each time (unless **Settings → AI → Claude bypass** is on, which makes
  every new Claude tab bypass, this one too). A chat that cannot move is tried 3 times.
- **Account, model and thinking effort.** A chat's settings show Account,
  Model and Thinking effort, and each row shows `account · model effort`.
  Any switch restarts the tab's Claude in place, on the same conversation
  (`--resume`, with `--model` for a model and `--effort` for an effort), and
  all together are one restart. Claude's efforts are low, medium, high,
  xhigh and max; a Codex tab gets `-c model_reasoning_effort=<effort>` and
  the efforts its model lists (Terra also has ultra). "default" leaves it to
  the program's own setting. Not while Claude works, asks something
  or still runs agents. Claude's own settings are not touched. The tab shows
  the model that answered last, read from its transcript.
  An Antigravity tab has Model and Thinking effort, from `agy models`
  (asked once an hour): agy names a model and its effort as one id
  (`gemini-4-neon-high`), so the chat lists each model once with the efforts
  it takes, and restarts the tab with `--conversation <id> --model
  gemini-4-neon --effort high`.
- **Switch AI.** A chat's settings have an **AI** row with the AIs on this
  computer. **Switch** stops the tab's AI and starts the one you pick in
  the same tab and folder, with its default model and login. The chat
  shows a line such as "Claude → Grok", and prepares the recent messages:
  your first message, then as many of the last ones as fit in about
  8,000 characters (each cut to 1,200; your last one to 3,000), in the
  order they were said, no tool calls. If your last message has no answer
  yet, the handoff is typed as soon as the new AI is up (after any trust
  question) so it answers right away; otherwise it waits in the chat and
  goes in ahead of your next message (avoiding an extra turn). The page
  shows it as one folded line. It waits in memory, not on disk: a
  restart of tabit before it is sent drops it. Switch back, and the
  earlier AI goes on with its own conversation (tabit keeps each AI's
  conversation id with the tab), and gets only what was said while it was
  away. The chat shows no line twice. The AIs do not share their memory:
  the new one knows only what it is handed. Not while the AI works, asks
  something or still runs agents; an AI that ended can be switched.
- A **Grok** tab has a chat too, read from its session's `updates.jsonl`:
  what you typed, what Grok said, and its tools with their results. Its
  thinking, its own notes and its sub-agents' work are left out. Its login,
  model and effort are set in the tab, and the chat lists none of its `/`
  commands. Its usage shows with the others: the share of the login's
  credits used this week (or month), asked of a Grok with no screen
  (`grok agent stdio`, as its `/usage` asks) every 10 minutes at most. No
  prompt is sent, so asking costs nothing. A line you type at the desk while Grok works is
  not marked as waiting, as with Codex.
- An **Antigravity** (`agy`) tab has a chat too, read from its
  conversation's `transcript.jsonl` (under
  `~/.gemini/antigravity-cli/brain/<id>/`): what you typed, what it said,
  and its tools with their results. Its thinking and its own notes are left
  out. tabit finds the conversation the tab's agy holds open (it looks every
  5 seconds). **Stop** presses Esc. Its permission menu
  (`1. Yes, run command` … `4. No, cancel`) shows as a card like Claude's.
  Its status comes from its screen: agy has hooks, but in one file it
  shares with other apps, so tabit leaves it alone.
- Tabs of other tools have no chat.
- When the tab starts a new conversation, the chat says so and goes on with
  the new one.
- **Menus on the tab's screen.** A tab that waits on a menu (the trust
  question for a folder, a permission question with numbered choices) shows
  as a card too, with the whole prompt above the menu (a long command in
  full; a prompt taller than the screen says its top is cut). When Claude
  Code asks before it runs a command, the card says first what the command is
  for (Claude's own words), why you are asked, and which lines of it delete
  files, with the lines their names come from; the whole command is one tap
  away. tabit reads this in the tab's transcript, so no AI is asked. Tap a choice
  and **Answer**, and tabit presses the number, or the arrow keys and Enter,
  in the tab. Before every key it reads the menu again, and stops if it has
  gone. Antigravity's question form ("Question 1/2: …") shows one card per
  question; its "Write-in..." choice is not on the card: type it in the
  tab. **Skip** there presses Esc, which skips that question. When Claude Code counts down under a question and blocks it
  because nobody answered in time, the card closes with "Time ran out:
  Claude Code blocked it". **Skip** picks a numbered No, or presses Esc
  when a numbered menu has no No; on a menu without numbers (the trust question) it presses nothing and
  leaves the menu to the tab. A menu the AI does not report as a question
  (Codex's "Update available" menu at start) shows as a card too while
  lines wait in the chat, such as a handoff after **Switch AI**: they go in
  only once the menu is gone, so their Enter never picks in it.
- **Questions from the tab.** When the tab's Claude asks you to pick from a
  list, the chat shows the question as a card. Tap an option for each
  question and tap **Answer**; tabit presses the keys in the tab. **Skip**
  presses Esc. Choice questions (single- or multi-select, up to 4 questions of
  up to 4 options) come as cards; answer other kinds in the tab. The card goes
  away when the question is answered in the tab. While it is open, the chat
  does not type into the tab.

## Tabs talk to each other

A Claude tab can send a message to another Claude tab. When a line of its last
message in a turn starts with `@name` and a colon (`@name: ...`), tabit types
that whole message into that tab, marked `[from @me]`; the other tab answers the same way,
with a line that starts with `@me:`. A line written
between two tool calls may not go: newer models hand on those words as a
summary, so each tab is told to put it at the end. Without the colon, `@name` only mentions
the tab (`@beta agrees with me`) and nothing is sent: a tab often names
another when it tells you what the other said. Each tab's name is its tab name made into one word (`[Claude] LPR`
is `@claude-lpr`; two of the same name get `-2`, `-3`).

In the other tab's chat, a message that came this way shows on the AI side,
under the sending tab's picture and name, not as one you typed.

- Every Claude tab is told, with each prompt, its own name and the other
  tabs it can call, through tabit's hooks. A tab that is alone is told
  nothing.
- A Codex, Grok or Antigravity tab can be called too, and a line of its reply that starts
  with `@name:` is passed on the same way. They are not told the
  names (tabit has no such hook for them), so they call only when a message
  asks them to.
- Only replies written from now on count: what a tab said before is not sent.
  A line inside a code block, or a file name like `@tabit.py`, is no call.
- There is no limit on how often tabs answer each other. Two tabs that keep
  replying to each other go on until you press Stop (Esc) in one of them.
- A tab that is asking you something does not take a message; the sender's
  chat says so.
- Two tabs in the same group talk through the group when they use the
  group's names (see Groups) while they answer the group. Asked alone, they
  talk directly. With their tab names (which differ when two
  tabs have the same title) they talk directly, without the group's 8-pass
  pause.
- It runs from the time tabit starts, with or without the chat page open.
- **You can call tabs too.** A message that starts with `@name` (or several:
  `@ann @ben ...`, with or without commas) goes only to those tabs, as in a
  group, from any chat; the chat shows it with "to @name". Their answers stay
  in their own chats. A message that names no tab first goes to the chat as
  always.
- Type `@` in the text box and a list of the other tabs' names comes up.
  Keep typing to narrow it; tap a name (or Enter or Tab) to put it in. In a
  group, the list is the group's members.

## Groups

A group puts two or more chats in one room.

- Your message goes to everyone. `@name` at the start sends it to one (or
  several: `@ann @ben ...`, with or without commas).
- A chat can talk to another: when its reply has a line that starts with
  `@name:` (the name and a colon), tabit passes that message on. `@name`
  with no colon only mentions it. This is how chats talk to each other.
  The message shows who sent it to whom, such as `ann → ben`.
- After 8 such passes the group stops and waits for you, so two chats can never
  talk forever. Anything you say starts the count again.
- A chat that is a tab joins like any other: the group's messages are typed
  into its tab, and what the tab's Claude replies comes back into the group.
  The tab's past (what was said before it joined, or before a new
  conversation) is not passed on.
- **What you ask a member alone stays with it.** Only a reply to a message
  the group sent shows in the group. What you ask in the member's own chat,
  or type in its tab at the desk, is answered there: the answer, its errors
  and its text being written do not show in the group. An `@name` in it is
  not passed on by the group; when both are tabs, it goes straight to that
  tab instead, as tabs talk outside a group. A member with no tab is not
  reached that way, and the sender's chat says so.
- **Each answer goes where its question came from**, also when messages
  overlap: a line you send a member while it answers the group does not take
  that answer away from the group, and a group's message that arrives while
  it answers you does not pull your answer into the group. A chat that is
  not a tab knows who sent each message. A tab goes by the line that started
  its turn; a line you type at the desk while it works stays an aside, and a
  group's line it reads mid-turn makes the rest of that turn the group's.
- A tab in two groups shows its answer to a group's line in both groups. A
  chat that is not a tab shows it only in the group that asked.
- Questions from any member show in the group. Stop stops all of them.
- Deleting a group keeps its chats.

Turning off **Allow typing into tabs** stops new messages, but a chat that is
working goes on until it is done. Press **Stop** first if you want it to end.

## Planner

**Planner** is a list of your own to-dos and dates. A line above Chats and
Groups says what it holds: how many are due today, how many are late (the
line turns red), the next one with its time, and the Planner's chat with its
state bubble. Tap the line to open the Planner, or the chat's picture to talk
to it.
On a phone it fills the screen, like a chat; on a wide screen it opens on the
right and the list of chats stays on the left. The address is `#p`.

- **One file.** It all lives in `~/.local/share/tabit/planner.md`, a
  plain Markdown list you can open and edit yourself:

  ```
  - [ ] Buy milk
  - [ ] Dentist 2026-11-27 10:00
  - [x] Pay the power bill 2026-11-25 ✓2026-11-24
  - [ ] Send the weekly report 2026-11-27 21:00
    Priority: urgent
  - [-] VBR test
    Assigned: @video-tab
    Waiting for the encoder fix.
    > 2026-11-26 14:30 Ann: ask again on Monday
  ```

  An item may end with a date, or a date and a time. `[x]` is done, and
  `✓<day>` after it says the day it was done; `[-]` is on hold. Lines
  indented by two spaces under an item belong to it:
  `> <day> <time> <name>: <text>` is a comment (the time may be left out; more
  lines of it follow as `> <text>`), `Assigned: @tab, @other-tab`
  names the AI tabs working on it, `Priority: urgent` (or `important`,
  `medium`, `low`, as in Microsoft Planner; with none it is medium) says how
  much it matters, and any other is its description. One Assigned and one
  Priority line each. Keep no blank line among them: a blank line ends the
  item. A description line cannot start with `>`, `Assigned:` or
  `Priority:`. Lines that are not items (notes, headings) stay as they are.
  The first lines of the file say the format, so an AI that reads it knows
  how to write it.
- **What you see.** *Today* (with dates gone by in red), *Coming up* in date
  order, *To-do* (no date) by priority, Urgent first, with what is on hold
  greyed at the end (it is never late), and *Done*, folded: what was done in
  the last 14 days, the newest first. Each item shows its priority in
  colour (Urgent red, Important orange, Low grey; Medium shows nothing).
  Three short lines mark an item with a description, a speech bubble its comments,
  and `@tab` the AI tabs it is assigned to: tap one to open that tab's chat
  (it is grey and crossed out when the tab is gone).
  Tap the box to tick an item: it is done, and today is kept as the day; tap
  again to open it. Tap the text to open its card in place, in the list (its words again, a tap
  outside it, ✕ or Esc closes it; a tap inside it does not; the list waits
  while it is open): change its words, date,
  time, priority and description, pick the AI tabs it is assigned to, put
  it on hold, read and write comments (Enter sends, Shift+Enter makes a new
  line; the pencil and the bin on a comment change or delete it, and tell no
  AI), or delete it with all its lines. A file that the description names
  stands under it as a link, and one in a comment is a link too: a tap opens
  it over the page. The
  round ＋ left of 💬 opens a box like the chat's (it turns into ✕ to
  close it; so does Esc), with the card's fields, for a new one: what, date, time,
  priority (Medium first), the AI tabs it is assigned to and a
  description. Enter in What saves it.
- **The Planner's chat.** The Planner has its own AI chat. The first tap
  on the round 💬 button at the lower right starts it: a Claude tab named
  Planner, in its own folder, `~/.local/share/tabit/planner-chat` (not your
  home folder: Claude asks to trust a home folder at every start). Claude asks
  to trust that folder the first time; answer it in the 💬 box. tabit sends it a note: where the file is,
  and that its job is to keep it and report from it, not to do the to-dos
  or pass them to other tabs. Then tell it things like "dentist tomorrow at
  10", or ask it what is coming up.
  - It lives in the Planner, not in the list of chats, and cannot be
    deleted. The 💬 button (with the chat's state bubble, as on a picture in
    the list) opens its conversation in a box over the Planner, which does
    not move (on a phone, a sheet from the bottom). ✕ or the round button
    closes it. On a wide screen, drag the box's left edge, top edge or
    top-left corner to resize it; this browser keeps the size, and a
    double-click there resets it.
  - The gear at the top sets its model, thinking effort, name and picture, the
    name on your comments, and how many days Done shows. The Planner's
    settings are kept in `~/.local/share/tabit/planner.json`.
  - It keeps running: if its AI ends, the next line sent to it starts it
    again, going on with its conversation, and the line waits until it is
    up. If its tab is closed, the next comment from the page starts a new
    Planner chat.
  - Adding, ticking, editing or deleting items on the page updates
    `planner.md` directly without waking the Planner chat. Commenting on
    an item notifies the Planner chat (and any AI tabs the item is
    assigned to), including the item's text so they do not have to read
    the whole file. A Save that changes nothing tells nobody. An `@tab`
    name is the tab's name in tab talk: when two tabs share a name and
    one closes, the other may take its name, so check the "Told …" line
    after a comment.
- **Both at once.** The page looks at the file again every 5 seconds, so
  what the Planner's chat writes shows up. A change from the page names the
  item and its lines as the page saw them; if the chat changed any of them in
  the meantime (a new comment too), the page says so and shows the file
  again, and nothing is overwritten.
- It needs **Allow typing into tabs**, like the chats.

## Other computers

When tabit runs on more than one of your computers, and they are logged in to
the **same Tailscale account**, each Tabit Chat shows the chats of all of them
(tabit 3).

- **The list** has a part for each computer. Its head says how many chats need
  you (`!`) or have a new reply (`✓`); a tap folds it. The row of names above
  shows one computer alone. With one computer the page looks as before.
- **Open a chat** of another computer and use it as one of your own: read,
  write, answer, send files (they go to that computer), stop, rename, close.
- **Its desktop**: when the desktop view is on there (its own Settings ›
  Remote), the head of its part has a screen button. It shows that computer's
  screen, to click and type on, through the computer whose page you opened.
- **A computer that is off** turns grey and says when it was seen last. One not
  seen for 14 days is no longer shown.
- **A new chat there** (from 3.1.3.2): ＋ asks **On** which computer. The logins,
  models, tab groups, folders and past conversations in the form are then that
  computer's. Only the computer whose page you opened needs this version.
- **The usage bars** show the logins of each computer under its name, or of the
  one picked in the row of names. Tap a name to fold its bars, a bar to see
  only the chats of that login.
- Groups and the Planner are those of the computer whose page you opened.
- **AI tabs can write to each other** across computers: a line that starts with
  `@computer/tab:`, such as `@macbook-air/build: please test it`, is typed into
  that tab, and its answer comes back the same way. As on one computer, they
  stop after 6 messages without a word from you. Each message is a turn of the
  other AI. Claude tabs are told the names of the tabs there (40 at most, about
  ten tokens for each). When a tab is opened, closed or renamed on one computer,
  every Claude tab on the others gets its whole list of names again with your
  next message to it, as it does for a tab on the same computer.

Only your own computers are asked: not a phone, not a tagged machine, not one
that somebody shared with you. Each needs Settings › Remote on, with typing
allowed. The other one can be an older tabit 3; to answer an AI tab it needs
this version. Settings › On the computer › **Show the chats of my other
computers** turns all of this off.

## Nearby

**📡 Nearby** sends text and files to another tabit on the same LAN, and gets
them from one, like AirDrop. Its button is hidden for now: `NEARBY_SHOWN` in
`chat.html` brings it back next to ＋. What it does, below, is unchanged.

- **Receiving is off** by default and after every start of tabit. Turn it on
  for **10 minutes**, **1 hour** or **8 hours**; it turns itself off when the
  time is up, or with **Turn off**. Sending works while it is off.
- **Send to** lists the tabits on the LAN that receive now (found with mDNS
  through avahi; ↻ looks again). Write text, pick files (25 MB in all), and
  **Send**. The sheet says when the other side accepts or declines.
- **Every offer asks first.** A box shows who sends (`user@host`, and its
  address), the text and the file names and sizes: **Accept** or **Decline**.
  An offer not answered in 2 minutes is dropped. Accepted files go to
  `~/.local/share/tabit/uploads/<date>/` with safe names, never over another
  file; the text and the files show under **Received** (the last 20, until
  tabit restarts), as plain text.
- **Put it in** a chat, picked in the same box: that chat's AI then gets the
  text and the files' paths, as if you typed them (`📡 From ann@pc
  (Nearby): ...`), and the chat opens. Left at **Just keep it**, nothing is
  typed anywhere. The sender never sees your chats: you pick, when you accept.
- **Firewall.** Others reach you on TCP port 47820. When ufw is on, turning
  receiving on adds `ufw allow 47820/tcp` (with the comment `tabit nearby`)
  through `sudo -n`, and turning it off, or the time running out, takes the
  rule away again. A rule for that port you made yourself is left alone.
  When sudo asks for a password, tabit cannot do it: the sheet shows the
  command to run once. A rule left by a tabit that died while receiving is
  taken away when tabit starts. Finding each other needs no rule: ufw lets
  mDNS through by default.

While receiving is on, a second small HTTP server listens on the LAN. It
answers only `POST /drop`, from private addresses, and reaches nothing else
of tabit: no chats, no tabs, no files. It takes at most 16 connections at
once (more are closed unread), at most 3 offers are read or wait at once,
one address may offer once every 3 seconds, and an offer over 25 MB is
refused before it is read. Quitting tabit turns receiving off. `avahi-publish` runs under a shell that reads a pipe only
tabit holds, so it stops when tabit quits or restarts. There is no
encryption and no check of who sends: anyone on the LAN can offer you
something, and you decide.

## How it works

Each chat runs one headless `claude -p --input-format stream-json
--output-format stream-json`. Its events become chat events; nothing reads a
terminal screen, except the AI tabs above. The code is in `tabit_chat.py` (no
GTK), `chat.html` and `tabit-tabs`. The routes are `/` (and `/chat`),
`/chat.webmanifest`, `/api/chats`, `/api/chat-groups` and `/api/dirs/new`,
behind the same checks as the rest of Remote. A mirror reads the tab's Claude
transcript every 2 seconds.
