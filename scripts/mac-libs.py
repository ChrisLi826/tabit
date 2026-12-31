#!/usr/bin/env python3
"""Put GTK, VTE, tmux and all they need inside tabit.app, so that a Mac needs
no Homebrew to run tabit.

    scripts/mac-libs.py dist/tabit.app    fill the app (before it is signed)
    scripts/mac-libs.py --update          take Homebrew's versions of today

They are Homebrew's own builds for macOS 15: the ones for the Mac that packs
would run on its macOS only. mac-libs.json names each file and its checksum,
so a pack made again has the same parts.
"""
import concurrent.futures
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
LIST = os.path.join(HERE, "mac-libs.json")
CACHE = os.path.expanduser("~/Library/Caches/tabit-build")
WANT = ["gtk+3", "vte3", "tmux", "librsvg", "adwaita-icon-theme"]
TAG = "arm64_sequoia"
OLDEST = 15


def get(url, bottle=False):
    # Homebrew's public files: this word is the same for everybody
    head = {"Authorization": "Bearer QQ=="} if bottle else {}
    with urllib.request.urlopen(urllib.request.Request(url, headers=head), timeout=120) as r:
        return r.read()


def update():
    found, todo = {}, list(WANT)
    while todo:
        new = sorted(set(todo) - set(found))
        with concurrent.futures.ThreadPoolExecutor(8) as pool:
            infos = list(pool.map(lambda n: json.loads(get(f"https://formulae.brew.sh/api/formula/{n}.json")), new))
        todo = []
        for name, f in zip(new, infos):
            files = f["bottle"]["stable"]["files"]
            b = files.get(TAG) or files.get("all")
            if not b:
                sys.exit(f"{name}: no build for macOS {OLDEST}")
            found[name] = {"version": f["versions"]["stable"], "license": f["license"],
                           "home": f["homepage"], "url": b["url"], "sha256": b["sha256"]}
            todo += f["dependencies"]
    with open(LIST, "w") as out:
        json.dump(dict(sorted(found.items())), out, indent=1)
        out.write("\n")
    print(len(found), "parts")


def fetch(item):
    """The unpacked folder of one part: <cache>/<sha256>/<name>/<version>."""
    name, p = item
    to = os.path.join(CACHE, p["sha256"])
    if not os.path.isdir(to):
        data = get(p["url"], bottle=True)
        if hashlib.sha256(data).hexdigest() != p["sha256"]:
            sys.exit(f"{name}: the checksum does not fit")
        os.makedirs(CACHE, exist_ok=True)
        tmp = f"{to}.{os.getpid()}"
        with open(tmp + ".tgz", "wb") as f:
            f.write(data)
        os.mkdir(tmp)
        run("tar", "-xzf", tmp + ".tgz", "-C", tmp)
        os.remove(tmp + ".tgz")
        os.rename(tmp, to)
    top = os.path.join(to, name)
    return name, os.path.join(top, os.listdir(top)[0])


def run(*a):
    r = subprocess.run(a, capture_output=True, text=True)
    if r.returncode:
        sys.exit(f"{a[0]}: {r.stderr.strip()}")
    return r.stdout


def needs(path):
    """The libraries `path` loads, without its own name."""
    out = run("otool", "-l", path)
    return re.findall(r"cmd LC_(?:LOAD|LOAD_WEAK|REEXPORT)_DYLIB\n.*\n\s+name (\S+)", out)


def fill(app):
    with open(LIST) as f:
        parts = json.load(f)
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        kegs = dict(pool.map(fetch, parts.items()))
    libs, res = f"{app}/Contents/Frameworks", f"{app}/Contents/Resources"
    main = f"{app}/Contents/MacOS/tabit"
    os.makedirs(libs, exist_ok=True)

    def source(name, by):
        """The file in the kegs that the load command `name` in `by` means."""
        m = re.match(r"(?:@@HOMEBREW_PREFIX@@|/opt/homebrew)/opt/([^/]+)/(.+)", name)
        if m:
            return os.path.realpath(os.path.join(kegs[m[1]], m[2]))
        m = re.match(r"(?:@@HOMEBREW_CELLAR@@|/opt/homebrew/Cellar)/([^/]+)/[^/]+/(.+)", name)
        if m:
            return os.path.realpath(os.path.join(kegs[m[1]], m[2]))
        if name.startswith(("@loader_path/", "@rpath/")):
            rest = name.split("/", 1)[1]
            keg = os.path.join(*by[len(CACHE) + 1:].split("/")[:3])
            for d in (os.path.dirname(by), os.path.join(CACHE, keg, "lib")):
                if os.path.exists(os.path.join(d, rest)):
                    return os.path.realpath(os.path.join(d, rest))
            sys.exit(f"{by}: where is {name}?")
        return None  # the system's own

    done = {}  # file in the kegs -> file in the app

    def add(src, to, here):
        """Copy the program or library `src`, and all it loads."""
        if src in done:
            return
        done[src] = to
        os.makedirs(os.path.dirname(to), exist_ok=True)
        if src != to:
            shutil.copyfile(src, to)
        os.chmod(to, 0o755)
        change = []
        for name in needs(src):
            lib = source(name, src)
            if lib is None:
                continue
            base = os.path.basename(name)
            inside = f"{libs}/{base}"
            if lib in done:
                base = os.path.basename(done[lib])
            else:
                add(lib, inside, "@loader_path")
            change += ["-change", name, f"{here}/{base}"]
        if to.endswith((".dylib", ".so")):
            change += ["-id", os.path.basename(to)]
        if change:
            run("install_name_tool", *change, to)

    add(main, main, "@executable_path/../Frameworks")
    add(os.path.realpath(f"{kegs['tmux']}/bin/tmux"), f"{app}/Contents/Helpers/tmux", "@executable_path/../Frameworks")
    # the password window: it stays in the app, with a link to it
    ask = f"{app}/Contents/Helpers/sudo_askpass"
    add(ask, ask, "@executable_path/../Frameworks")
    # svg pictures come through a loader; the other kinds are inside gdk-pixbuf
    loaders = "lib/gdk-pixbuf-2.0/2.10.0/loaders"
    svg = [f for f in os.listdir(f"{kegs['librsvg']}/{loaders}") if "svg" in f][0]
    add(os.path.realpath(f"{kegs['librsvg']}/{loaders}/{svg}"), f"{libs}/{svg}", "@loader_path")
    with open(f"{res}/loaders.cache", "w") as f:
        f.write(f'''"@executable_path/../Frameworks/{svg}"
"svg" 6 "gdk-pixbuf" "Scalable Vector Graphics" "LGPL"
"image/svg+xml" "image/svg" "image/svg-xml" "image/vnd.adobe.svg+xml" "text/xml-svg" "image/svg+xml-compressed" ""
"svg" "svgz" "svg.gz" ""
" <svg" "*    " 100
" <!DOCTYPE svg" "*             " 100

''')

    # the Mac's own input methods (Chinese and others) come through this one
    add(os.path.realpath(f"{kegs['gtk+3']}/lib/gtk-3.0/3.0.0/immodules/im-quartz.so"), f"{libs}/im-quartz.so", "@loader_path")
    with open(f"{res}/immodules.cache", "w") as f:
        f.write('''"@executable_path/../Frameworks/im-quartz.so"
"quartz" "Mac OS X Quartz" "gtk30" "" "ja:ko:zh:*"

''')

    share = f"{res}/gtk"
    shutil.rmtree(share, ignore_errors=True)
    os.makedirs(f"{share}/glib-2.0/schemas")
    for k in ("gtk+3", "gsettings-desktop-schemas"):
        d = f"{kegs[k]}/share/glib-2.0/schemas"
        for f in os.listdir(d) if os.path.isdir(d) else []:
            if f.endswith(".xml"):
                shutil.copy(f"{d}/{f}", f"{share}/glib-2.0/schemas")
    run("glib-compile-schemas", f"{share}/glib-2.0/schemas")
    for k, theme in (("hicolor-icon-theme", "hicolor"), ("adwaita-icon-theme", "Adwaita")):
        shutil.copytree(f"{kegs[k]}/share/icons/{theme}", f"{share}/icons/{theme}", symlinks=True)

    # GTK's own windows (open a file, pick a folder) in Chinese: it looks here in an app
    words = "share/locale/zh_TW/LC_MESSAGES"
    os.makedirs(f"{res}/{words}", exist_ok=True)
    shutil.copy(f"{kegs['gtk+3']}/{words}/gtk30.mo", f"{res}/{words}/gtk30.mo")

    # what each part allows, and where its source is
    words = f"{res}/licenses"
    shutil.rmtree(words, ignore_errors=True)
    os.makedirs(words)
    used = {os.path.relpath(s, CACHE).split("/")[1] for s in done if s.startswith(CACHE)}
    used |= {"gsettings-desktop-schemas", "hicolor-icon-theme", "adwaita-icon-theme"}
    lines = ["tabit.app holds these free programs and libraries, unchanged but for the",
             "paths they load each other from. You may put your own builds in their place.", ""]
    for k in sorted(used):
        p = parts[k]
        lines.append(f"{k} {p['version']}  {p['license']}\n    {p['home']}")
        texts = [f for f in os.listdir(kegs[k]) if re.match(r"(?i)(l?gpl|copying|licen[cs]e|copyright)", f)]
        if not texts:
            sys.exit(f"{k}: no licence text")
        for t in texts:
            src = f"{kegs[k]}/{t}"
            (shutil.copytree if os.path.isdir(src) else shutil.copy)(src, f"{words}/{k}-{t}")
    with open(f"{words}/README.txt", "w") as f:
        f.write("\n".join(lines) + "\n")

    # nothing may still look for Homebrew, or need a newer macOS
    every = [os.path.join(d, f) for d, _, fs in os.walk(f"{app}/Contents") for f in fs]
    every = [p for p in every if not os.path.islink(p) and open(p, "rb").read(4) == b"\xcf\xfa\xed\xfe"]
    for p in every:
        for n in needs(p):
            if "homebrew" in n.lower() or n.startswith("/usr/local"):
                sys.exit(f"{p} still loads {n}")
        v = re.search(r"minos (\d+)", run("otool", "-l", p))
        if not v or int(v[1]) > OLDEST:
            sys.exit(f"{p} needs macOS {v and v[1]}")
    print(len(every), "programs and libraries from", len(used), "parts")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    update() if sys.argv[1] == "--update" else fill(os.path.abspath(sys.argv[1]).rstrip("/"))
