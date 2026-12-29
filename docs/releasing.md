# Releasing (cuisine codenames)

Each release gets a **Taiwan-origin food** English codename in two parts: a
savoury main dish for the major version, and a snack or drink for the release
inside it. There is
**no public menu of upcoming names** in the repo (that would spoil the
surprise). RD picks the name when cutting the release.

Public label:

```text
v2.0.2 · Danzai Noodles + Mango Shaved Ice
```

Up to v2.0.1 a codename was one dish (`v1.7.12 · Oyster Omelette`).

That same string appears in:

- GitHub Release **title** (and preferably the notes heading)
- In-app **Update** dialog (`New version: …`)
- **Settings** version line (About)

## Version numbers

`vA.B.C.D`: which digit goes up depends on the size of the change.

| Digit | When |
|---|---|
| 1st (A) | A big change to how tabit is built, such as a new architecture or language |
| 2nd (B) | A big new feature |
| 3rd (C) | A small new feature |
| 4th (D) | A hotfix: bugs fixed, no new feature |

A digit going up sets the ones after it to 0, and a 4th digit of 0 is left
out (`v2.3.4` → `v2.4.0`, `v2.3.4` → `v2.3.4.1`).

## Naming rules

| Rule | Detail |
|---|---|
| Origin | Must be **Taiwan-origin** food |
| Form | `Main Dish + Snack`, joined by ` + ` |
| Main dish | A well-known **savoury main dish**. It belongs to the major and minor version (1st and 2nd digit): every `v2.1.x` release keeps the same one, and a new `v2.2.0` or `v3.0.0` picks a new one |
| Snack or drink | A Taiwan **snack, dessert or drink**. Every release picks a new one |
| Choosing | Let the name hint at the release: tie it to what the release adds or changes (a feature that ties tabs together, a fix that clears things up), or to the season it ships in (shaved ice in summer, ginger tea in winter). The same goes for a new main dish |
| Language | **English** display name in the public label; optional Chinese only in private notes if needed — never a browsable public catalog |
| Reuse | Do not reuse a snack or drink, or a main dish of another major version, already in shipped history — except a **hotfix**, which is the same release with bugs taken out and keeps its whole name (`v1.8.3` → `v1.8.3.1`) |

## Files

| File | Role |
|---|---|
| `APP_VERSION` / `APP_CODENAME` in `tabit.py` | What the running build shows |
| `release-codenames.json` | **Shipped history only** (no future candidates) |
| `scripts/release-codename.py` | `list` / `title` / `record` / `check` helpers |

## Checklist when cutting a release

1. Keep the main dish while the 1st and 2nd digit stay; pick a new one when either changes. Pick a fresh snack or drink per the rules above (`python3 scripts/release-codename.py list` shows names already used).
2. Bump `APP_VERSION` and set `APP_CODENAME` in `tabit.py` to that English name.
3. Record history (no candidate pool):  
   `python3 scripts/release-codename.py record vX.Y.Z --name "English Name"`
4. Set the same name as `APP_CODENAME` in `rust/tabit-core/src/version.rs`,
   the full version as `APP_VERSION` there (with a hotfix's 4th digit,
   `3.0.6.1`), and the first three digits in `rust/Cargo.toml` (then
   `Cargo.lock`; Cargo takes no 4th digit), write
   `.release/vX.Y.Z-notes.md`, commit, and push the tag `vX.Y.Z`. Do **not**
   create the GitHub release by hand: the Release workflow
   (`.github/workflows/release-develop.yml`) builds tabit and makes a
   **draft** with the codename title, `tabit-linux-x86_64.tar.gz` and
   `SHA256SUMS`. A release without those files would
   send updating users down a path that fails. Pre-release tags
   (`vX.Y.Z-dev.N`) become pre-releases titled `· Develop Preview`.

   Then, on the Mac that has the key "tabit signing":
   `scripts/release-macos.sh vX.Y.Z`. It builds the tag, packs
   `tabit-macos-arm64.dmg` (to download by hand) and
   `tabit-macos-arm64.tar.gz` with its checksum (what a Mac's own update
   reads: keep those two names), adds them to the draft, looks that all files
   are there, shows the release and marks it latest. Until then the draft
   waits, and the release before it stays the latest. It never touches
   `SHA256SUMS`, which every Linux update reads. Only that key will do: macOS
   ties the rights people gave tabit to it.

   The app holds GTK, VTE, tmux and their libraries, as named in
   `scripts/mac-libs.json`. `scripts/mac-libs.py --update` takes Homebrew's
   newest: do that now and then for security fixes, and try the app after it.

   To give Linux the release without a Mac file, publish the draft by hand;
   the README's Mac link is then dead until the file is there.

5. Confirm four places spell the **same** `vX.Y.Z · Name` string:
   - `APP_CODENAME` in `tabit.py`
   - shipped entry in `release-codenames.json`
   - Settings → Version (About)
   - Check for Updates / Update dialog (and GitHub release title)

## tabit 2 (Python) releases

tabit 2 lives on the `release/v2` branch (worktree `/home/chris/tabit-v2`)
and is what the **Python** release channel installs.

- tabit 2 gets fixes only when they are needed: a bug that loses data,
  a security problem, or one that breaks the Python channel itself (user
  rule, 2026-12-16). Other fixes go to tabit 3 only. When a tabit 2 fix is
  made, release it together with the tabit 3 release that carries it.
- A tabit 2 fix is a hotfix: bump the 4th digit and keep its whole name
  (`v2.5.0.3` → `v2.5.0.4`). Record it with
  `python3 scripts/release-codename.py record vX.Y.Z.W --name "..." --force`
  on `release/v2`, and add the same entry to `release-codenames.json` here.
- `release/v2` has no Release workflow. Push the branch and the tag, then
  create the release by API so it does **not** become the latest (a tabit 3
  release must stay latest):
  `gh api -X POST repos/ChrisLi826/tabit/releases -f tag_name=vX.Y.Z.W -f name="vX.Y.Z.W · Name" -F body=@.release/vX.Y.Z.W-notes.md -f make_latest=false`
- Check: `gh api repos/ChrisLi826/tabit/releases/latest` still names the
  tabit 3 release, and the Python channel picks the new tabit 2 release.
