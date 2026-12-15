"""Build the Project Desk design reference. Python 3.9+; no network or packages."""

import argparse
import json
import re
import struct
import unicodedata
import zlib
from html import escape as e
from html.parser import HTMLParser
from itertools import count
from pathlib import Path

SOURCE = Path(__file__).resolve().parent


def read(name):
    return (SOURCE / name).read_text(encoding="utf-8")


def data(name):
    return json.loads(read(name))


gallery = data("gallery.json")
sizes = gallery["viewports"]
styles = gallery["styles"]
meta, frames = {}, {}
for path in gallery["scenes"]:
    scene = data(path)
    key = Path(path).stem
    if key in meta or not re.fullmatch("[a-z0-9]+", key):
        raise ValueError(f"Duplicate or invalid scene ID: {path}")
    meta[key] = scene
    meta[key]["g"] = Path(path).parent.name.title().replace("Mcp", "MCP")
    screens = scene.pop("screens")
    if screens.keys() != sizes.keys():
        raise ValueError(f"{key}: need a grid for every viewport")
    for suffix, grid in screens.items():
        if len(grid) != sizes[suffix][1]:
            raise ValueError(
                f"{key} {suffix}: expected {sizes[suffix][1]} rows, found {len(grid)}"
            )
        frames[key + suffix] = grid


book = data("leader.json")


def menu_rows():
    for key, item in book.items():
        actions = {chord: dest for chord, _, dest in meta[key]["actions"]}
        yield (
            key,
            item["prefix"],
            item["label"],
            [
                (chord, label, actions[chord])
                for chord, label in item["commands"].items()
            ],
        )


def runs(line, columns):
    """Decode one hand-editable row. An omitted right margin is unstyled space."""
    parts = re.split(r"\{([^{}]*)\}", line)
    result = []
    for i in range(0, len(parts), 2):
        text = parts[i]
        if not text:
            continue
        if "{" in text or "}" in text:
            raise ValueError(f"Invalid markup: {line}")
        if any(
            unicodedata.category(c).startswith(("C", "M"))
            or unicodedata.east_asian_width(c) in ("W", "F")
            for c in text
        ):
            raise ValueError(f"Only single-cell fixture text is supported: {line}")
        style, _, dest = (parts[i - 1] if i else "").partition(":")
        result.append([*styles[style or "ink"], text, dest])
    remaining = columns - sum(len(row[3]) for row in result)
    if remaining < 0:
        raise ValueError(f"{columns} columns exceeded: {line}")
    if remaining:
        result.append(["", "", "", " " * remaining, ""])
    return result


pal = [
    "#f2e9e1",
    "#b4637a",
    "#286983",
    "#ea9d34",
    "#56949f",
    "#907aa9",
    "#d7827e",
    "#575279",
    "#9893a5",
]
fg0 = pal[7]
bg0 = "#faf4ed"
classes = {}
echo_widths = set()


def col(s, d):
    if not s:
        return d
    if s.startswith("#"):
        return s
    if s == "248":
        return "#a8a8a8"
    return pal[int(s)]


def blend(a, b):
    return "#" + "".join(
        f"{round(int(a[i : i + 2], 16) * 0.75 + int(b[i : i + 2], 16) * 0.25):02x}"
        for i in (1, 3, 5)
    )


def style(f, b, mod, n):
    f = col(f, fg0)
    b = col(b, bg0)
    if "!" in mod:
        f, b = b, f
    if "~" in mod:
        f = blend(f, b)
    css = f"width:{n}ch;color:{f};"
    if b != bg0:
        css += f"background:{b};"
    if "+" in mod:
        css += "font-weight:700;"
    if "_" in mod:
        css += "text-decoration:underline;"
    if "/" in mod:
        css += "font-style:italic;"
    if css not in classes:
        classes[css] = "s" + str(len(classes))
    return classes[css]


document = {
    "index": "All screens",
    "keymap": "Keyboard reference",
    "design": "Design language",
    "plan": "Build plan",
    "triageguide": "Triage behavior",
}
source_scene_ids = tuple(meta)
issue_scene_ids = tuple(key for key, scene in meta.items() if scene["g"] == "Issues")


def offline_variant(key):
    return "offlinev" + key


offline_sources = {offline_variant(key): key for key in issue_scene_ids}
offline_destinations = {key: variant for variant, key in offline_sources.items()}
if set(offline_sources) & set(source_scene_ids):
    raise ValueError("A source scene collides with a derived offline scene ID")


def validate_destinations():
    valid = set(meta) | set(document)
    for scene_id, scene in meta.items():
        for action in scene.get("actions", []):
            if not isinstance(action, list) or len(action) != 3:
                raise ValueError(
                    f"{scene_id}: actions must be [key, label, destination]"
                )
            destination = action[2]
            if destination not in valid:
                raise ValueError(
                    f"{scene_id}: unknown action destination {destination!r}"
                )


def rewrite_offline_link(match):
    style, destination = match.groups()
    destination = offline_destinations.get(destination, destination)
    return "{" + style + ":" + destination + "}"


link_token = re.compile(r"\{([^{}]*):([a-z0-9]+)\}")
for variant, source in offline_sources.items():
    meta[variant] = {
        **meta[source],
        "offline_source": source,
        "actions": [
            [key, label, offline_destinations.get(destination, destination)]
            for key, label, destination in meta[source]["actions"]
        ],
    }
    for suffix in sizes:
        grid = [
            link_token.sub(rewrite_offline_link, row)
            for row in frames[source + suffix]
        ]
        if len(grid) < 5:
            raise ValueError(f"{source} {suffix}: no room for offline status strip")
        grid[-5] = "{error-bold}Offline · daemon connection lost"
        frames[variant + suffix] = grid

validate_destinations()

order = [
    "Keys",
    "Issues",
    "Activity",
    "Chat",
    "Composer",
    "Drafts",
    "Outbox",
    "Reading",
    "Desk",
    "Projects",
    "Topics",
    "Direct",
    "Inbox",
    "Names",
    "MCP",
    "Sessions",
    "Tree",
    "Boards",
    "Review",
    "Return",
    "Today",
]
groups = {
    g: [i for i, m in meta.items() if m["g"] == g and i not in offline_sources]
    for g in order
}
if sorted(source_scene_ids) != sorted(
    key for section in groups.values() for key in section
):
    raise ValueError("Unregistered chapter in gallery.json")
grouptitles = {
    "Keys": "Leader & keys",
    "Issues": "Issue triage",
    "Desk": "Project desk",
    "Projects": "Lightweight projects",
    "Topics": "Historical director discussion · read-only",
    "Chat": "General & usage",
    "Activity": "Working chat",
    "Outbox": "Message delivery",
    "Reading": "Transcript folding",
    "Return": "Returning to Demi",
    "Names": "Long names",
    "Direct": "Project authority toggle",
    "MCP": "MCP controls",
    "Tree": "Tree controls",
    "Boards": "Directors & boards",
    "Review": "Review & artifacts",
    "Sessions": "Session controls",
    "Today": "Historical PTY captures",
    "Drafts": "Stash a prompt",
}


def gt(g):
    return grouptitles.get(g, g)


def title(id):
    return document[id] if id in document else meta[id]["title"]


chapters = {"index": ["general", "desk", "leader", "issues"]}
for g, ids in groups.items():
    remaining = [k for k in ids if k not in chapters["index"]]
    slug = {"Keys": "leader", "Issues": "issues", "Today": "today"}.get(g, g.lower())
    for pos in range(0, len(remaining), 5):
        chapters[slug + ("" if pos == 0 else str(1 + pos // 5))] = remaining[
            pos : pos + 5
        ]
for k in document:
    chapters["map" if k == "index" else k] = [k]
for pos in range(0, len(offline_sources), 5):
    page = "offline-issues" + ("" if pos == 0 else str(1 + pos // 5))
    chapters[page] = list(offline_sources)[pos : pos + 5]
catalog = {k: f for f, ids in chapters.items() for k in ids}


def a(k, label="", cls="", tip="", z=None):
    if k not in catalog:
        raise ValueError(f"{file}: missing destination {k}")
    href = (
        ("" if catalog[k] == file else catalog[k] + ".html")
        + "#"
        + k
        + str(z or widthKey)
    )
    return (
        '<a href="'
        + href
        + '" class="'
        + cls
        + '"'
        + (f' title="{e(tip)}"' if tip else "")
        + ">"
        + (label or e(title(k)))
        + "</a>"
    )


# Echo BRISK. Match WorkEcho in crates/demi-tui/src/app/composer_chrome.rs.
# Duplicate frames are deliberate holds, not steps to deduplicate.
ECHO_FRAMES = (
    "··●●●··", "·•●●●•·", "·•●●●•·", "•●●•●●•",
    "•●●•●●•", "●●●·●●●", "●●•·•●●", "●●•·•●●",
    "●•···•●", "●•···•●", "●·····●", "•·····•",
    "•··•··•", "···•···", "··•●•··", "··•●•··",
)


def echo_cells(spare):
    if spare < 4:
        return 0
    if spare == 4:
        return 3
    if spare <= 6:
        return 5
    return 7


def echo_png(cells):
    """Encode one 0.80 s loop for the center crop of a seven-cell Echo."""
    assert cells in (3, 5, 7)
    size = 16

    def disk(radius):
        def center(i):
            return i + 0.5 - size / 2

        return tuple(
            bytes(
                int(center(x) ** 2 + center(y) ** 2 < radius ** 2)
                for x in range(size)
            )
            for y in range(size)
        )

    dots = {glyph: disk(radius) for glyph, radius in zip("·•●", (1, 2.5, 5.5))}

    def chunk(kind, payload=b""):
        return (
            struct.pack(">I", len(payload))
            + kind + payload
            + struct.pack(">I", zlib.crc32(kind + payload))
        )

    width = cells * size
    chunks = [
        b"\x89PNG\r\n\x1a\n",
        chunk(b"IHDR", struct.pack(">IIBBBBB", width, size, 8, 3, 0, 0, 0)),
        chunk(b"PLTE", bytes.fromhex("000000" + pal[2][1:])),
        chunk(b"tRNS", b"\0"),  # Tile index 0 is transparent.
        chunk(b"acTL", struct.pack(">II", len(ECHO_FRAMES), 0)),  # Loop forever.
    ]
    sequence = count()
    crop = (7 - cells) // 2
    for phase, frame in enumerate(ECHO_FRAMES):
        tiles = [dots[glyph] for glyph in frame[crop : crop + cells]]
        # Every frame replaces the entire canvas with unfiltered scanlines.
        control = struct.pack(
            ">IIIIIHHBB", next(sequence), width, size, 0, 0, 50, 1000, 0, 0
        )
        chunks.append(chunk(b"fcTL", control))
        pixels = zlib.compress(b"".join(b"\0" + b"".join(row) for row in zip(*tiles)))
        if phase == 0:
            chunks.append(chunk(b"IDAT", pixels))
        else:
            chunks.append(chunk(b"fdAT", struct.pack(">I", next(sequence)) + pixels))
    chunks.append(chunk(b"IEND"))
    return b"".join(chunks)


def screenbuf(k):
    body = []
    grid = frames[k + widthKey]
    assert len(grid) == height
    for line in grid:
        r = runs(line, width)
        cells = []
        assert sum(len(t[3]) for t in r) == width
        for fg, bg, mod, t, dest in r:
            if dest == "moving":
                if set(t) != {"─"}:
                    raise ValueError(f"{k}: Echo requires thin rule cells")
                echo = echo_cells(len(t))
                if echo:
                    echo_widths.add(echo)
                    echo_style = style(fg, bg, mod, echo)
                    cells.append(
                        f'<span class="{echo_style} animate echo">'
                        f'{e(t[:echo])}<img alt="" src="motion-{echo}.png"></span>'
                    )
                    t = t[echo:]
                dest = ""
                if not t:
                    continue
            cl = style(fg, bg, mod, len(t))
            val = e(t)
            cells.append(
                a(dest, val, cl, title(dest))
                if dest and meta[k]["g"] != "Topics"
                else f'<span class="{cl}">' + val + "</span>"
            )
        body.append('<div class="row">' + "".join(cells) + "</div>")
    return (
        f'<div class="deck"><div class="scroll"><div class="paper"><div class="term" role="group" aria-label="{width} columns × {height} rows">'
        + "".join(body)
        + "</div></div></div></div>"
    )


def begin(k):
    guide = k in document
    source = offline_sources.get(k, k)
    size = "".join(
        a(
            k,
            "<b>" + t + "</b><small>" + str(x) + "×" + str(y) + "</small>",
            "on" if n == widthKey else "",
            z=n,
        )
        for n, (x, y, t) in sizes.items()
    )
    sz = {
        "54": "phone measured",
        "p": "phone slim tall",
        "k": "phone slim",
        "80": "compact",
        "120": "wide",
    }[widthKey]
    if k == chapters[file][0]:
        sz += " first" + widthKey
    m = meta.get(k, {})
    g = m.get("g", "")
    pagetitle = title(k)
    if len(pagetitle) > 19:
        pagetitle = {
            "unknown": "Usage unavailable",
            "check": "Transfer pending",
            "roots": "Directors",
            "xothers": "Workers only",
            "leader": "Leader menu",
            "keymap": "Key reference",
            "pmine": "Project menu",
            "xteamidle": "Active workers",
            "omenu": "Agent menu",
            "xtoday": "Today · Activity",
            "nowdraft": "Today · General",
            "nowworker": "Today · Lead",
            "nowanswer": "Today · Answer",
            "nowqueue": "Today · Inbox",
            "nowchooser": "Today · Projects",
            "xmcplost": "MCP result",
            "xdisabled": "MCP disabled",
            "xauth": "MCP · sign-in",
            "xattach": "MCP unavailable",
            "xrestart": "MCP restart",
            "xscroll": "Reading history",
            "deletefiles": "Check files",
            "xqueued": "Follow-up queued",
            "direct": "Mira",
            "xempty": "Restore a draft",
            "pmenu": "Project menu",
            "multiform": "Multiple choice",
            "xready": "Draft ready",
            "newissue": "New arrival",
            "xbusy": "Working chat",
            "xrestored": "Restored",
            "longerr": "Long error",
            "xhidden": "Set aside",
            "xwaiting": "Waiting",
            "xmcp": "MCP",
            "permission": "Permission",
            "xteam": "Activity detail",
            "review": "Review stack",
            "project": "Atlas",
            "newtopic": "New topic",
            "directordesk": "Empty Desk",
            "directorfirst": "First message",
            "thread": "Atlas topic",
            "general": "General",
            "endpi": "Writer returned",
            "treecheck": "Interrupt tree?",
            "issue71": "Beacon issue",
            "issue72": "Atlas issue",
            "starting": "Starting",
            "newroot": "New director",
            "risk": "Plan changed",
            "return": "Re-entry",
            "empty": "Caught up",
        }.get(source, pagetitle)
    top = (
        a("general", "Demi", "logo", "Project desk home")
        + "<h1>"
        + e(pagetitle)
        + "</h1>"
    )
    utilities = "".join(
        a(dest, t, "current" if k == dest else "")
        for dest, t in [("index", "Map"), ("keymap", "Keys"), ("design", "Design")]
    )
    issue_nav = offline_variant("issues") if k in offline_sources else "issues"
    nav = "".join(
        a(
            issue_nav if dest == "issues" else dest,
            t,
            "chosen" if g in cats or k == dest else "",
        )
        for dest, t, cats in [
            ("general", "General", ["Chat"]),
            ("desk", "Desk", ["Desk", "Projects", "Topics", "Direct", "Names"]),
            (
                "xbusy",
                "Activity",
                ["Activity", "Composer", "Reading", "Outbox", "Drafts"],
            ),
            ("forms", "Inbox", ["Inbox"]),
            ("leader", "Space", ["Keys"]),
            ("issues", "Issues", ["Issues"]),
            ("xmcp", "MCP", ["MCP"]),
            ("artifacts", "Review", ["Review", "Boards"]),
            ("omenu", "Agent", ["Sessions", "Tree"]),
        ]
    )
    note = (
        "Today · captured"
        if g == "Today"
        else "Project desk / " + (gt(g) if g else "Reference")
    )
    return f"""<section id="{k}{widthKey}" class="{"guide" if guide else "screen"} {sz}">
    <header class="top"><div class="mast">{top}</div><div class="right">{utilities}</div><div class="sw">{size}</div></header>
    <div class="bar"><nav class="nav">{nav}</nav><span class="label">{e(note)}</span></div>"""


def btn(key, label, dest, cls=""):
    code = (
        "<kbd>" + e(key) + "</kbd>"
        if key
        and key not in ("Demo", "View", "More", "Example", "See", "Compare", "Open")
        else ""
    )
    return a(dest, code + e(label), cls)


def render(k):
    m = meta[k]
    g = m["g"]
    source = offline_sources.get(k, k)
    pair = None if g == "Topics" else m.get("pair")
    items = m["actions"]
    tr = g == "Issues" and (
        any(i[0] == "d" for i in items)
        or source in ("clear", "offempty", "drop10", "drop21", "drop42")
    )
    aside = ""
    if tr:
        binds = {i[0]: i[2] for i in items}

        def tri(ch, l):
            targets = {"e": "export", "u": "triageguide", "⇧Tab": k, "Tab": k}
            v = binds.get(ch, targets.get(ch))
            if ch not in binds:
                return '<span class="unused"><kbd>' + ch + "</kbd>" + l + "</span>"
            return btn(ch, l, v, "primary" if ch == "d" else "")

        buttons = "".join(
            tri(t, l)
            for t, l in [
                ("d", "Dismiss"),
                ("y", "Yank"),
                ("Tab", "Next"),
                ("u", "Undo"),
                ("⇧Tab", "Prev"),
                ("Esc", "Back"),
            ]
        )
        extra = []
        if "e" in binds:
            extra.append(a(binds["e"], "e · Summary"))
        if "PgDn" in binds:
            extra.append(a(binds["PgDn"], "PgDn · More"))
        if "PgUp" in binds:
            extra.append(a(binds["PgUp"], "PgUp · Body"))
        if source in ("offlineissues", "yoffline"):
            extra.append(a(offline_variant("offempty"), "All dismissed"))
        aside = (
            '<div class="moreactions">'
            + a("triageguide", "Triage rules")
            + "".join(extra)
            + a(
                offline_variant("issues") if k in offline_sources else "issues",
                "Reset queue",
            )
            + "</div>"
        )
        actclass = "triage"
    elif g == "Topics":
        buttons = '<span class="retired">Historical capture · captured controls are read-only and not simulated.</span>'
        actclass = "historical"
    elif k in book:
        buttons = "".join(btn(i, j, v, "") for i, j, v in items)
        actclass = "menuactions"
    else:
        buttons = "".join(
            btn(i, j, v, "primary" if not pos else "")
            for pos, (i, j, v) in enumerate(items)
        )
        actclass = "odd" if len(items) % 2 else "even"
    link1 = a("index", "All screens →")
    if g == "Issues":
        link1 = a("triageguide", "More scenarios →")
    elif g == "Keys":
        link1 = a("keymap", "Full keymap →")
    if pair:
        link1 = a(pair, "Proposed view →" if g == "Today" else "Compare with today →")
    note = "Recorded TUI" if g == "Today" else "Historical capture · read only" if g == "Topics" else "Proposal"
    simulation = (
        "Offline fixture · terminal capture."
        if g == "Today"
        else "Historical capture · no retired controls are simulated."
        if g == "Topics"
        else "Tap the links to simulate keys. No live effects."
    )
    return (
        begin(k)
        + screenbuf(k)
        + f"""
    <div class="review"><div class="actions {actclass}">{buttons}</div>{aside}
    <div class="shortnote"><div class="cap">{e(gt(g))} / {note}</div><p>{e(m["caption"])}</p><p>{e(m["note"])}</p></div>
    <div class="links">{link1} {a("plan", "Build plan")} {a("general", "Home")}</div>
    <div class="miniprint">{width}×{height} cells · {simulation}</div></div></section>"""
    )


def group(label, items):
    return (
        '<div class="group"><div class="cap">'
        + e(label)
        + "</div>"
        + "".join(a(k, n) for k, n in items)
        + "</div>"
    )


def call(*items):
    return '<div class="call">' + "".join(a(k, n) for k, n in items) + "</div>"


def rule(name, *paras):
    return (
        '<div class="rule"><h3>'
        + e(name)
        + "</h3><div>"
        + "".join("<p>" + s + "</p>" for s in paras)
        + "</div></div>"
    )


def banner(eyebrow, title, desc, items):
    return (
        '<div class="title"><div class="cap">'
        + eyebrow
        + "</div><h2>"
        + title
        + "</h2><p>"
        + desc
        + "</p>"
        + call(*items)
        + "</div>"
    )


def keysbox(name, entries):
    return (
        '<div class="group bindings"><div class="cap">'
        + e(name)
        + "</div>"
        + "".join(btn(k, n, d) for k, n, d in entries)
        + "</div>"
    )


def listing():
    intro = banner(
        "One design · linked terminal states",
        "Project desk",
        "Use this page as the index. Choose a workflow, then tap the actions under each grid. Change the size without leaving the scene. These are linked examples, not a running app.",
        [
            ("leader", "Space menu"),
            ("issues", "Triage 3 issues"),
            ("keymap", "Key reference"),
            ("design", "Design language"),
            ("plan", "Build plan"),
        ],
    )
    tracks = [
        (
            "01 / Daily use",
            [
                ("newproject", "New project → explicit submission"),
                ("startunconfirmed", "Unconfirmed start → exact status check"),
                ("implementation", "Open an implementation worker chat"),
                ("general", "General → Desk → project handler"),
                ("updates", "Triage project progress"),
                ("xbusy", "Who is working?"),
                ("files", "Files, paste & external editing"),
                ("xrestored", "Stash an unsent prompt"),
                ("xhidden", "Set aside a whole chat"),
                ("xmcp", "MCP & native panels"),
            ],
        ),
        (
            "02 / Navigate & recover",
            [
                ("leader", "The root leader and five groups"),
                ("keyhelp", "Context help"),
                ("issues", "Tab, yank and dismiss"),
                ("triageguide", "Long errors, offline & undo"),
                ("xlost", "Did my message send?"),
                ("phoneback", "Return from a phone alert"),
            ],
        ),
        (
            "03 / Sessions & review",
            [
                ("forms", "Permission, choice & text forms"),
                ("attachpi", "Pi attach → detach → return"),
                ("treecheck", "Interrupt a branch"),
                ("workspace", "Workspace → review → feedback"),
                ("agentboard", "Agent and repository boards"),
                ("artifacts", "Find a published review"),
            ],
        ),
        (
            "04 / Historical captures · read only",
            [
                ("directorzero", "Old director-topic creation, rename & link"),
                ("directorhistory", "Historical director-topic evidence"),
            ],
        ),
    ]
    body = (
        '<div class="list startlist">'
        + "".join(group(n, l) for n, l in tracks)
        + "</div>"
    )
    body += '<div class="title"><h2>Browse by area</h2><p>Each area links to its meaningful entry points. The issue queue also lets you work through combinations of dismissed and remaining reminders.</p></div>'
    showissues = [
        "issues",
        "issue71",
        "issue72",
        "yissues",
        "drop70",
        "clear",
        "copyfail",
        "longerr",
        "offlineissues",
        "offempty",
        "newissue",
        "export",
    ]
    named = {
        "issue71": "Model lookup failed",
        "issue72": "Attach refused",
        "yissues": "Body sent to terminal",
        "drop70": "Automatic advance",
        "clear": "Empty queue",
        "copyfail": "Copy unavailable",
        "longerr": "Long error · pinned controls",
        "offlineissues": "Offline during triage",
        "offempty": "Offline without reminders",
    }
    body += (
        '<div class="list">'
        + "".join(
            group(
                gt(g),
                [
                    (
                        k,
                        e(
                            named.get(
                                k,
                                "Historical · " + title(k)
                                if g == "Topics"
                                else title(k),
                            )
                        ),
                    )
                    for k in (showissues if g == "Issues" else groups[g])
                ],
            )
            for g in order
        )
        + "</div>"
    )
    return intro + body


def keyref():
    out = banner(
        "Input contract / proposed",
        "Quick actions stay close.",
        "Keep typing, editing, movement and interruption immediate. Move navigation and management under Space. Press one key at a time. The links below simulate the destination; they do not bind your browser’s keyboard.",
        [
            ("leader", "Open Space"),
            ("issues", "Space l · Issues"),
            ("keyhelp", "? · Local help"),
            ("badkey", "Try a wrong chord"),
        ],
    )
    out += rule(
        "The big changes",
        "<b>v → Space v</b> toggles Quiet / All from the transcript or a focused Normal composer, not Insert. <b>m → Space c n</b> reads a fresh notice. <b>Space q</b> quits a clean TUI immediately; only a nonempty unsent local draft or the exact TUI-local ID needed to inspect an unsettled handoff/operation opens <b>Quit Demi?</b>. An empty New project composer, other active agents, or an attached Pi alone do not; <b>q quit TUI</b> accepts the warning. <b>Shift+Tab → Space c t</b> moves thinking changes out of focus travel. Tab and Shift+Tab now go forward and back where the current control allows.",
        "Artifacts move from <b>Space a</b> to <b>Space p a</b>. <b>Space a</b> opens Agent: <b>a</b> attaches/rejoins, <b>r</b> resumes, <b>p</b> parks, <b>w</b> wakes and <b>c</b> compacts immediately when eligible. Resume shows <b>r resume</b> only when it may release held input. External review moves from <b>Space e</b> to <b>Space p e</b>. <b>Space g, then n</b> creates a director from the switcher. Tree <b>r/p/w/c</b> likewise acts immediately on eligible members of the addressed registered branch; only a Resume that may release held input needs an explicit review. <b>Space p s</b> immediately sets aside the exact project. No shifted twins.",
        "These are proposed replacements, not hidden aliases. Keep Ctrl and Alt where they save time, including on Termius. Direct means immediate <em>in the owning context</em>, not a key that overrides every modal.",
    )
    out += rule(
        "Stash and restore without a panel",
        "In Normal, <b>Space c s</b> works on the current chat or topic immediately, just like <b>Alt+Shift+S</b> or <b>Alt+Ctrl+S</b>. No Enter is needed. A draft goes into an empty stash; a stashed draft returns to an empty editor. If both hold text, both are kept. Pending or uncertain sends are left alone.",
    )
    out += rule(
        "Routine chords act immediately; keep only real consequence reviews",
        "A complete action chord runs the named command on its exact current target without another menu or acceptance key. A clean <b>Space q</b>, <b>Space p s</b>, and eligible Agent/Tree Resume, Park, Wake and Compact do not open confirmation screens. Attach/rejoin goes straight to the existing host handoff progress. If Quit would lose a local draft or check ID, show the named loss and require <b>q quit TUI</b>. If Resume may release held input, show only the exact selected/eligible target(s) whose input may be released and require <b>r resume</b>; never include skipped members or submit text to them.",
        "Keep each command bound to the exact focused target and registered Tree branch. Demi rechecks exact branch membership and displayed eligibility when the menu action is chosen and again before dispatch; a stale scope cannot apply. The daemon keeps its own command-specific guards. Park, Wake, Compact, and Attach are not reviews. Preserve progress/receipt reporting and any actual wait, but never insert a paint pause between chord letters.",
        "Retain explicit acceptance for Kill, each Delete choice, Tree Interrupt, a Take over that reviews an actual open request, Inbox answers, explicit send/retry, and other extension-owned effects. A clean Space p h handler toggle executes directly. A painted consequence review still requires its displayed fresh accept key, rejects enhanced Repeat events, and is invalidated by target/selection/eligibility drift. Legacy byte-only terminals cannot always distinguish held-key raw bytes from fast taps; document that limit without imposing a timed pause. Enter stays navigation or selection where advertised; do not alias controls.",
    )
    out += '<h3 class="sub">Direct and local</h3><div class="list">'
    for t, items in [
        (
            "At rest",
            [
                ("Space", "Commands", "leader"),
                ("?", "Current context", "keyhelp"),
                ("i", "Write to recipient", "paste"),
                ("Esc", "Leave current layer", "normal"),
                ("Tab / ⇧Tab", "Next / previous focus", "keyhelp"),
                ("Ctrl+c", "Interrupt named agent", "interrupt"),
            ],
        ),
        (
            "Editing",
            [
                ("Ctrl+g", "External editor", "editor"),
                ("Ctrl+j", "Newline", "paste"),
                ("Enter", "Send · auto", "sendmode"),
                ("Alt+Enter", "Follow-up", "xqueued"),
                ("Alt+↑", "Recall your queue", "xtaken"),
                ("Alt+⇧+s", "Stash / restore", "xempty"),
                ("Alt+Ctrl+s", "Stash / restore", "xempty"),
            ],
        ),
        (
            "Reading",
            [
                ("j k · ↑↓", "Scroll", "xscroll"),
                (", .", "Step blocks", "touch"),
                ("Enter", "Fold or expand selected block", "tool"),
                ("Click ▾ / ▸", "Toggle fold on release", "touch"),
                ("Drag", "Select and copy", "touch"),
                ("Space c l", "Jump to latest", "xbusy"),
            ],
        ),
        (
            "Updates · Space u",
            [
                ("a", "Acknowledge selected progress", "cedar"),
                ("a", "Acknowledge project from detail", "source"),
                ("b", "Acknowledge visible progress · list only", "updates"),
            ],
        ),
        (
            "New lightweight project",
            [
                ("Space n", "Open a local draft from General", "newproject"),
                ("n", "Open a local draft at top of Desk", "newproject"),
                ("Enter", "Explicitly submit the first prompt", "startreceipt"),
                ("Enter", "Check the same unconfirmed operation", "startunconfirmed"),
            ],
        ),
        (
            "Regular project discussion",
            [
                ("n", "Start from a regular project Overview", "newtopic"),
                ("Space p n", "Start from its exact project chat", "newtopic"),
                ("r", "Rename a project-origin discussion", "topic2"),
            ],
        ),
        (
            "Issue reader",
            [
                ("Tab / ⇧Tab", "Next / previous", "issue71"),
                ("d", "Dismiss and advance", "drop70"),
                ("y", "Yank full body", "yissues"),
                ("u", "Undo last dismissal", "issues"),
                ("PgUp / PgDn", "Scroll body only", "longerr"),
                ("e", "Export summaries", "export"),
            ],
        ),
        (
            "Forms & lists",
            [
                ("Alt+←/→", "Change request", "forms"),
                ("Ctrl+x", "Decline request", "decline"),
                ("Space", "Toggle checkbox", "multiform"),
                ("Ctrl+g", "Edit text answer", "textform"),
                ("Enter", "Reveal hidden selection", "offscreen"),
                ("Ctrl+r", "Refresh board / artifacts", "repoboards"),
            ],
        ),
        (
            "Context takes priority",
            [
                ("/", "Commands", "slash"),
                ("@", "File paths", "files"),
                ("Tab", "Complete / or @", "inserted"),
                ("v", "Editor Select", "normal"),
                ("Space", "Native panel toggle", "xmcp"),
                ("A / R", "Only if advertised", "xauth"),
                ("r", "Refresh native panel", "xmcp"),
            ],
        ),
    ]:
        out += keysbox(t, items)
    out += '</div><h3 class="sub">Leader chords</h3><div class="list">'
    for k, pref, label, items in menu_rows():
        seq = "Space " + (pref + " " if pref else "")
        out += keysbox(
            seq + "· " + label,
            [(seq + letter, name, dest) for letter, name, dest in items],
        )
    out += "</div>"
    out += rule(
        "What owns a key?",
        "The frontmost dialog or panel goes first. In Insert, Select, an unfinished editor command or a text answer, Space is local. In a picker, Tab completes. In the issue reader, Tab traverses reminders. In a panel, Space applies only the offered toggle on the visible row; Enter in its filter just enters the list. A cancellable job can offer c. No leader competes for these keystrokes.",
        "Space starts at a fresh Normal boundary: on the transcript, in a focused Normal composer for supported commands such as Space v, or from a non-editing list with no local Space action. While open, show the prefix, scope and available next keys. No timeout during reading. Backspace goes up one level, Esc cancels the whole prefix, and an unknown key stays in the menu. Abort on target drift.",
        "Local accelerators stay local: n creates a peer director in Directors and opens New project at the top of Desk; Space n opens the same local draft from General. Only explicit Enter submits the first prompt. A regular project's Overview n or exact project chat Space p n starts its project-origin discussion. A lightweight lead already has its owner-held discussion chat and must not create or send a second director topic. Existing director-origin records are read-only history. In a lightweight Overview, Enter opens the exact implementation worker chat; only then use Space p w/e for that worker. A highlighted row alone does not retarget a command. The only keyboard route to change project handling is Space p h; its action is Take over or Hand back according to current authority. A clean toggle executes directly; only Take over with an actual open request shows a review. Read-only lists keep their refresh and back keys; offer only valid leader actions there.",
        "In Inbox, ↑↓ selects, PgUp/PgDn scroll the question, [ and ] change non-text requests, and Alt+←/→ works across forms. Ordinary booleans may keep y/n; permissions require a visible deliberate choice. Ctrl+x declines. Esc backs out one layer; a provider-defined custom answer that declines on Esc must say so.",
    )
    return out


def issueGuide():
    out = banner(
        "Space l / one focus",
        "Triage without chasing a cursor.",
        "Open the first pending issue with its detail already visible. No Enter to drill in. No separate list focus. One action affects one displayed reminder.",
        [
            ("issues", "Try Space l"),
            ("yissues", "Yank example"),
            ("drop70", "Dismiss example"),
            ("clear", "After the last one"),
        ],
    )
    out += (
        '<div class="list">'
        + group(
            "Move",
            [
                ("issues", "First · unconfirmed send"),
                ("issue71", "Tab · model lookup"),
                ("issue72", "Tab · attach refusal"),
                ("longerr", "Long error · anchored controls"),
                ("longend", "Scrolled to the end"),
            ],
        )
        + group(
            "Act",
            [
                ("yissues", "y · selected body"),
                ("copyfail", "Clipboard unavailable"),
                ("export", "e · summaries only"),
                ("drop70", "d · auto-advance"),
                ("issues", "u · undo dismissal"),
            ],
        )
        + group(
            "Recover",
            [
                ("newissue", "Another issue arrives"),
                ("offlineissues", "Socket disconnected"),
                ("offempty", "Offline · no reminders"),
                ("clear", "Nothing left"),
                ("notice", "A notice, not an issue"),
            ],
        )
        + "</div>"
    )
    out += rule(
        "Why it felt jarring",
        "The current reader changes the selected index on d but requires explicit navigation to dismiss again. It mixes movement, scrolling, issue text and connection failure in one body. There is no whole-body yank shortcut.",
        "Keep the header, three-row list window, body origin, status and controls fixed. Highlight by stable attempt ID, not by title or visual row. When there are more than three entries, scroll the window with the selection. A short body does not shift the action targets.",
    )
    out += rule(
        "Tab through",
        "Tab goes forward and Shift+Tab goes back, wrapping at both ends. Open each new issue at the top. PgUp/PgDn, j/k, arrows and wheel scroll only the body. Tapping a visible list row jumps directly. A newly arrived issue appends without stealing selection.",
        "The live connection problem is separate and cannot be dismissed as a reminder. If there are no entries, Esc still works; the empty reader does not silently return focus to the editor.",
    )
    out += rule(
        "d · dismiss",
        "Remove this local reminder only. Prefer its successor; wrap to the first remaining item if the last one was selected. Immediately show the next body at the top. Do not auto-retry, mark the work resolved, clear unrelated issues or fold the transcript. Offer u to undo the last dismissal in the reader.",
        "Ignore reported repeats. Require the new ID to be painted before accepting another d. Where releases exist, require release. For legacy key streams, suppress rapid repeat bursts and keep undo available; identical byte streams cannot perfectly distinguish a hold from fast taps. Test on Termius before settling timing. No navigation key should be needed to re-arm dismissal.",
    )
    out += rule(
        "y · full error body",
        "One explicit yank of the focused diagnostic, including offscreen lines and logical line breaks. Exclude the list, shortcut text, connection strip, other attempts and display wrapping. Use the display-safe diagnostic, not a raw transport log. Preserve selection and scroll on success or failure.",
        "Report terminal clipboard requests as sent, not verified. On failure, leave the body selectable. The separate e export stays an allowlisted summary of every unresolved issue for $EDITOR. It never edits a prompt or sends anything. The prototype only simulates these actions.",
    )
    out += rule(
        "What counts?",
        "Check means the outcome is unknown: verify first. Issue means a definite failure or refusal. Keep both after a transient banner expires, but make their lifetime explicit: this TUI, not a cross-device incident database. A fresh notice remains reachable separately at Space c n.",
    )
    return out


def design():
    out = banner(
        "Demi / interaction contract",
        "One director. A visible handoff.",
        "This is the consolidated Project Desk proposal. Working chat, key menus, recovery, extension controls and current TUI comparisons all live here. The earlier alternatives are not competing designs.",
        [
            ("general", "Start in General"),
            ("xbusy", "Active chat"),
            ("keymap", "Keyboard"),
            ("index", "Every workflow"),
            ("plan", "Build plan"),
        ],
    )
    legend = "".join(
        f'<span><i style="background:{c}"></i>{c}</span>'
        for c in [
            "#faf4ed",
            "#f2e9e1",
            "#575279",
            "#286983",
            "#56949f",
            "#907aa9",
            "#d7827e",
            "#b4637a",
            "#ea9d34",
        ]
    )
    out += rule(
        "01 · The terminal",
        "<b>Rosé Pine Dawn.</b> Warm paper, ink, pine for active actions, violet for secondary state, rose for the owner, red for problems. Keep monochrome cues: labels, checks, carets and reverse video. A gray gutter identifies the addressed agent’s own output. Verified child messages keep attribution and a distinct gutter.",
        '<span class="legend">' + legend + "</span>",
        "Request IosevkaCustom Nerd Font Mono Extended and fall back to the local mono family. No decorative mobile gutters. Measure terminal cells, not device pixels. These previews use Ratatui buffers; browser font metrics still vary.",
    )
    out += rule(
        "02 · Address first",
        "Show the actual recipient, model, thinking effort, used / maximum context, percent and cumulative session cost. Show input, output and cache totals in details. Unknown values are dashes, not zero. Use the real project handler, not whoever wrote the latest message.",
        "When names overflow, keep the distinguishing middle and a stable unique tag. Do not split grapheme clusters. Keep the same tag by the draft. Show the full identity on request and before transfers. IDs, not names or tags, select actions. "
        + a("names", "Compare two names →"),
    )
    out += rule(
        "03 · Echo",
        "The upper edge of the composer is the activity line. Echo pulses in place beside the label: 16 steps of 50 ms, a 0.80 s loop. It uses at most seven cells; with four, five or six free cells, show the center three, five or five. Below four there are no dots. The rest of the rule stays still. Echo indicates confirmed work, not percent complete. One worker is never counted twice. If the recipient is idle, name the other workers. Reduced motion keeps the thin rule and the same activity text.",
        "Stop on stale evidence, offline, or when only questions remain. Do not animate UI requests as agent work. An unknown outcome takes priority over ordinary status. A one-line draft in the 54×28 working chat leaves 21 rows for conversation. "
        + a("xbusy", "Try activity →")
        + " · "
        + a("xwaiting", "Waiting →")
        + " · "
        + a("xlost", "Offline →"),
    )
    out += rule(
        "04 · Three intentions",
        "<b>Look</b> changes no authority. <b>Answer once</b> closes one canonical request, with Demi still coordinating. <b>Take over</b> moves one named lead branch to you; <b>Hand back</b> returns handling without a note, decision disclosure or director turn. Other projects continue. A topic with Demi is not a separate model context.",
        "Hand back changes coordination only. Inbox Answer Once remains separate from authority transfer. Switching chats, setting a project aside, closing the terminal or borrowing Pi never substitutes for the explicit Space p h toggle. "
        + a("watch", "Inspect →")
        + " · "
        + a("answer", "Answer →")
        + " · "
        + a("take", "Transfer →"),
    )
    out += rule(
        "05 · Three independent signals",
        "<b>Inbox</b> holds decisions. <b>Updates</b> is the only progress count: one entry per project, regardless of message count. <b>Issues</b> holds local diagnostics and checks. None of them indicates who is working or promises a connection.",
        "In <b>Space u</b>, <b>a</b> acknowledges the selected project’s displayed progress or the progress shown in its open detail. <b>b</b> acknowledges visible progress from the list only. Neither touches decisions, diagnostics or folds; newer progress remains. "
        + a("updates", "Try Updates →"),
        "Keep the transcript anchored during incoming work. <b>▾</b> means expanded and <b>▸</b> means collapsed. Folding, unfolding and browsing do not create or clear progress. A fold controls only the chosen block in General or the source chat; topic exchanges have no fold controls. "
        + a("xscroll", "History →")
        + " · "
        + a("issues", "Triage →"),
        "Render an Update detail body at the current terminal width with the same Markdown hierarchy and inline styling as chat, after sanitizing the normalized text. Keep the full detail scrollable and reflow it when the terminal width changes; never acknowledge a missing or empty excerpt. "
        + a("source", "See the styled Update detail →"),
    )
    out += rule(
        "06 · New projects, project discussions & history",
        "From General, <b>Space n</b> opens a local unsent New project composer; <b>n</b> at the top of <b>Space w</b> opens the same draft. Opening saves nothing. Only the first explicit Enter submits the original prompt and creates an owner-held lead under the exact director, without a director turn or repository workspace. A creation receipt proves the lead exists, not that the initial prompt was delivered. An uncertain start can be checked only with the same exact opaque operation ID while its originating TUI still holds it; that read never resubmits. The local First prompt copy is read-only. No automatic rerun or conversion occurs. For held-input recovery, use Alt+Up when the exact project chat offers `Alt+↑ recover`; it returns text to that lead's draft without starting a writer or sending. After a lost response, **Check held recovery** reads only the original receipt: present returns text to the same draft; missing remains unknown. It never re-arms. **Recovered input** is latest committed returned text, read-only after TUI restart and not proof about a specific unresolved operation. No typed-ID flow exists.",
        "Regular existing projects retain project-origin discussions from Overview <b>n</b> or the exact chat's <b>Space p n</b>. A lightweight lead's owner-held chat is its project discussion; it must not create or send a second director topic. Historical director-origin rows remain read-only; the retired create, rename and link captures below are preserved for reference, with their old controls disabled in this guide. For implementation, open the exact worker chat from the lightweight Overview using <b>Enter</b>, then use <b>Space p w</b> or <b>Space p e</b>. Highlighting alone does not retarget a command. "
        + a("newproject", "Open New project →")
        + " · "
        + a("directorzero", "Historical director-topic capture →"),
    )
    out += rule(
        "07 · Five reference grids",
        "Phone 54×28 matches the reported iPhone 15 Pro Termius session with the keyboard open. Tall 40×40 and Tight 40×22 are narrower stress tests; Compact 80×24 and Wide 120×24 cover desktop. These are fixtures, not hardcoded device breakpoints.",
        "Preserve the focused target, caret, draft, form answer, visibility and scroll anchor on resize. Recompute hit regions. Keep Ctrl and Alt shortcuts. The browser navigation, size buttons and action strips are only for this design review. They are not permanent terminal chrome.",
    )
    return out


def plan():
    out = banner(
        "Design only / implementation notes",
        "Build from the same interaction rules.",
        "The approved direction is Project Desk with Answer Once. The following sequence is a plan, not a claim that these changes exist in the repository.",
        [
            ("design", "Design language"),
            ("keymap", "Key reference"),
            ("triageguide", "Issue contract"),
            ("nowdraft", "Current TUI"),
        ],
    )
    out += rule(
        "1 · Renderer & focus",
        "Use one responsive header, one activity rule, one modal stack and one binding vocabulary. Produce leader menus, help text, action hints and hit regions from the same context-aware actions. Keep output restricted to normalized protocol state.",
        "Test focus transitions, nested Esc, no prefix bleed, modifier input, narrow grids, stale paints, wide characters, paste, software-keyboard resize, drag versus tap and reduced motion. Recheck both phones and desktops before locking in key choices.",
    )
    out += rule(
        "2 · Issue reader",
        "Use an ID-anchored reader, visible successor, Tab traversal, explicit whole-body yank and undo. Dismissal is a direct single-key action, not a new dialog. Preserve separate link status, known failures versus uncertain effects and the safe e export; keep destructive and other real-consequence reviews, but do not model extra confirmation for routine Agent/Tree shortcuts.",
        "Test repeated identical summaries, a newly arrived issue, malformed text, disabled clipboard, unknown OSC 52 delivery, a long body, stale dismissals, holding d, reverse wrap and a stable empty state. Confirm no dismissal initiates external work and no held key repeats an action.",
    )
    out += rule(
        "3 · Desk & attention",
        "Keep General a conversation, not a feed. Use stable topic identity for history and drafts; title and project association are labels, not routing keys. Check the exact director and verified project when linking. Preserve independent states for progress, message folds, tool expansion and request answers. Topics do not create harness sessions.",
        "Use separate UI slots for active input, stash, known queue, held messages and unconfirmed operations. The Desk filter cannot pause or hide owner obligations. No replay on client restart.",
        "Test acknowledgment against each displayed project cutoff: advance only after confirmation, keep newer progress, and leave decisions, issues and transcript folds unchanged.",
    )
    out += rule(
        "4 · Coordination authority",
        "A prompt or display filter is not sufficient. Enforce versioned ownership in the daemon across push, wait, new messages, request answers and consequential branch operations. Owner provenance is not a lock. Admission must recheck identity, handler and revision.",
        "Drain or reconcile already-admitted operations by ID. Keep current handler separate from a historical exact transfer receipt and relay status. If a relay blocks a handler change, honor the refusal and do not resend; Space p c is not a live Answer Once delivery monitor. An explicit director replacement terminalizes only its queued Answer Once as unconfirmed, retains the settled decision/record and never reroutes it; an attempting relay blocks replacement. Never replay a missing transfer, provider action or request answer. Continue unrelated branches.",
    )
    out += rule(
        "5 · Operator workflows",
        "Separate project handling from Pi’s exclusive writer and from an external viewer borrowing the terminal. Native panels use only provider-advertised controls. Confirm the original launch, session and operation. Never reinterpret unavailable commands as prompts.",
        "Cover single-agent vs. tree scope, wake without a prompt, held input, lifecycle races, review range drift, occupied feedback drafts, workspace deletion, board access, artifact scope and notification return. Test pending forms, two clients, daemon restarts and active waits with scripted PTY journeys.",
    )
    out += rule(
        "Evidence & limits",
        "Proposed terminal states are terminal-cell fixtures, including edited Ratatui TestBackend renders. Today compares real Demi PTY captures with offline scripted Pi; names, usage and sample projects are illustrative. The proposed Echo uses a locally generated animated PNG in the first few rule cells beside the activity label. Today captures remain static. Links model transitions, not a live dispatcher. No credential, network, clipboard or destructive operation is triggered by a mock.",
        "Source anchors: README.md, docs/DESIGN.md §§3, 5, 8, 10, 12; docs/PANELS.md; docs/OPERATIONS.md; crates/demi-tui/src/app/{keys,help,message,issue_export,tree}.rs; crates/demi-tui/src/editor/DIVERGENCES.md. Implementation still needs contract, snapshot, PTY and real-device testing.",
    )
    return out


class Links(HTMLParser):
    """The review host keeps ordinary relative anchors and local assets only."""

    def __init__(self):
        super().__init__()
        self.targets = set()
        self.links = []

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if "id" in attrs:
            target = self.page + "#" + attrs["id"]
            if target in self.targets:
                raise ValueError(f"Duplicate anchor: {target}")
            self.targets.add(target)
        for attr in ("href", "src"):
            if attr in attrs:
                link = attrs[attr]
                self.links.append((self.page if link.startswith("#") else "") + link)


def build():
    global file, widthKey, width, height
    assets = {}
    echo_widths.clear()
    for file, ids in chapters.items():
        pieces = []
        for widthKey, (width, height, label) in sizes.items():
            for k in ids:
                if k in document:
                    pieces.append(
                        begin(k)
                        + {
                            "index": listing,
                            "keymap": keyref,
                            "design": design,
                            "triageguide": issueGuide,
                            "plan": plan,
                        }[k]()
                        + '<div class="links">'
                        + a("general", "Back to General")
                        + a("index", "All screens")
                        + a("design", "Design")
                        + "</div></section>"
                    )
                else:
                    pieces.append(render(k))
        html = (
            '<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Demi · Project desk</title><link rel="stylesheet" href="desk.css"></head><body><main>'
            + "\n".join(pieces)
            + "</main></body></html>"
        )
        assets[file + ".html"] = html.encode("utf-8")
    css = (
        read("desk.css")
        + read("layout.css")
        + read("system.css")
        + "\n"
        + "".join("." + c + "{" + s + "}" for s, c in classes.items())
    )
    assets["desk.css"] = css.encode("utf-8")
    for cells in sorted(echo_widths):
        assets[f"motion-{cells}.png"] = echo_png(cells)
    # Stay within the static artifact's file count and bundle byte caps.
    if len(assets) > 128 or sum(map(len, assets.values())) > 16 * 1024 * 1024:
        raise ValueError("Design reference exceeds the static artifact bundle limits")
    parser = Links()
    for path, body in assets.items():
        if len(body) >= 262144:
            raise ValueError(f"Split large asset: {path}")
        if path.endswith(".html"):
            parser.page = path
            parser.feed(body.decode("utf-8"))
    parser.close()
    broken = set(parser.links) - parser.targets - assets.keys()
    if broken:
        raise ValueError(f"Missing local targets: {sorted(broken)}")
    return assets


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    choice = parser.add_mutually_exclusive_group(required=True)
    choice.add_argument(
        "--check",
        action="store_true",
        help=(
            "verify grids, action destinations, style tokens and local links "
            "without writing files"
        ),
    )
    choice.add_argument(
        "--out", type=Path, help="empty output folder outside the checkout"
    )
    out = parser.parse_args().out
    assets = build()
    if out:
        if out.exists() and any(out.iterdir()):
            parser.error("use a new or empty output folder")
        out.mkdir(parents=True, exist_ok=True)
        for name, content in assets.items():
            with (out / name).open("xb") as f:
                f.write(content)
        print(out.resolve() / "index.html")
    print(
        f"{len(source_scene_ids)} source scenes, {len(offline_sources)} derived offline views, "
        f"{len(frames)} terminal grids, {len(assets)} files checked."
    )


if __name__ == "__main__":
    main()
