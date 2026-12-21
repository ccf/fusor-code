"""Turn the captured tmux panes into a self-contained, looping terminal picture."""

import re
import textwrap
from collections import defaultdict
from itertools import groupby
from xml.sax.saxutils import escape

# Percentages of the original 11.3 s loop. Keep playback independent of how
# fast the machine recording this release is. The banner's 25 steps plus
# resting frame use the original captured intervals stretched by 1.3.
PROMPT = [0, 7.08, 8.23, 9.381, 10.531, 11.681, 15.664, 24.645, 37.919, 38.313]
CLEAR = 46.278
BANNER = [
    47.163,
    47.47,
    47.95,
    48.215,
    48.626,
    48.925,
    49.293,
    49.652,
    49.858,
    50.249,
    50.562,
    50.995,
    51.338,
    51.677,
    52.028,
    52.455,
    52.787,
    52.948,
    53.358,
    53.677,
    54.098,
    54.507,
    54.805,
    55.31,
    55.407,
    55.782,
]
BLINK = [61.092, 66.401, 71.711, 77.021, 82.331, 87.64, 92.95, 98.26]
# 20 rows of banner and launch notes, with room for the full destination.
COLS, TRANSCRIPT = 80, 20
PANE_ROWS = TRANSCRIPT + 16  # The delegating chat's live region.
EDITOR_ROW = TRANSCRIPT + 3  # Two blank rows followed by the editor's rule.
ROWS = EDITOR_ROW + 5
W, H = 8.4, 17
LEFT, TOP = 40.8, 48
WIDTH = round(2 * LEFT + COLS * W)
HEIGHT = TOP + ROWS * H + 14
GLYPHS = "█═║╔╗╚╝"
DISPLAY_PATH = "/Users/you/src/app"
ANSI = {6: "#39c5cf", 15: "#ffffff"}


def cells(pane):
    """Decode tmux capture-pane -e. SGR state carries across rows."""
    color, bold, dim = None, False, False
    for line in pane.splitlines():
        row = []
        for i, part in enumerate(re.split(r"\x1b\[([0-9;]*)m", line)):
            if i % 2 == 0:
                row.extend((ch, (color, bold, dim)) for ch in part)
                continue
            codes = iter(map(int, (part or "0").split(";")))
            for code in codes:
                if code == 0:
                    color, bold, dim = None, False, False
                elif code == 1:
                    bold = True
                elif code == 2:
                    dim = True
                elif code == 22:
                    bold = dim = False
                elif code == 39:
                    color = None
                elif code in (36, 97):
                    color = ANSI[6 if code == 36 else 15]
                elif code == 38:
                    mode = next(codes)
                    if mode == 2:
                        color = "#" + bytes(next(codes) for _ in range(3)).hex()
                    elif mode == 5:
                        color = ANSI[next(codes)]
                    else:
                        raise ValueError(f"Unexpected terminal colour: {part}")
                else:
                    raise ValueError(f"Unexpected terminal style: {part}")
        yield row


def plain(row):
    return "".join(ch for ch, style in row)


def layout(pane, project, chat):
    rows = list(cells(pane))
    if len(rows) != PANE_ROWS:
        raise ValueError(f"Expected a {PANE_ROWS}-row tmux pane")
    if chat:
        # Keep the top of the transcript. Drop only blank space, leaving
        # two empty rows above the editor even before the launch notes appear.
        editor = next(i for i, row in enumerate(rows) if plain(row).startswith("›")) - 1
        if any(rows[TRANSCRIPT:editor]) or any(rows[editor + 5 :]):
            raise ValueError("Unexpected content around the chat input")
        rows = rows[: EDITOR_ROW - 1] + rows[editor : editor + 5]

    for i, row in enumerate(rows):
        if project not in plain(row):
            continue
        # The question shows just the path. The confirmation wraps to the
        # terminal edge, with a two-cell indent only in the chat transcript.
        indent = len(row) - len(plain(row).lstrip())
        end = i + 1
        while end < len(rows) and rows[end]:
            end += 1
        # tmux trims a space falling exactly at the right edge. Restore
        # those spaces before substituting the shorter path and rewrapping.
        width = COLS - indent
        text = "".join(plain(line[indent:]).ljust(width) for line in rows[i:end])
        text = text.replace(project, DISPLAY_PATH)
        rows[i:end] = [
            row[:indent] + [(ch, row[indent][1]) for ch in line]
            for line in textwrap.wrap(text, width)
        ]
    if len(rows) < ROWS:
        rows.extend([[]] * (ROWS - len(rows)))
    if any(rows[ROWS:]) or any(len(row) > COLS for row in rows):
        raise ValueError("Capture does not fit the picture")
    return rows[:ROWS]


def rectangles(ch):
    """Local x, y, width and height. Double strokes are 1.1 wide, 3 apart."""
    if ch == "█":
        # A slight overlap hides seams between adjacent blocks at browser zoom.
        yield 0, 0, W + 0.3, H + 0.3
        return
    for offset in (-1.5, 1.5):
        x = W / 2 + offset - 0.55
        y = H / 2 + offset - 0.55
        if ch == "═":
            yield 0, y, W, 1.1
        elif ch == "║":
            yield x, 0, 1.1, H
        else:
            # Reflect the two elbows of ╔ to draw the other three corners.
            left = ch in "╔╚"
            top = ch in "╔╗"
            yield x if left else 0, y if top else H - y - 1.1, W - x, 1.1
            yield x if left else W - x - 1.1, y if top else 0, 1.1, H - y


def path(rects):
    """Join adjoining horizontal runs and write one compound path per colour."""
    merged = []
    for y, h, x, w in sorted(rects):
        if merged and (y, h) == merged[-1][:2] and x <= merged[-1][3] + 0.001:
            merged[-1] = (y, h, merged[-1][2], x + w)
        else:
            merged.append((y, h, x, x + w))
    return "".join(f"M{x:g} {y:g}h{end - x:g}v{h:g}h-{end - x:g}z" for y, h, x, end in merged)


def text_row(i, row):
    spans = []
    col = 0
    for (color, bold, dim), run in groupby(row, key=lambda cell: cell[1]):
        raw = plain(run)
        text = raw.strip()
        if text:
            before = len(raw) - len(raw.lstrip())
            attrs = f'x="{LEFT + (col + before) * W:g}"'
            if len(text) > 1:
                attrs += f' textLength="{len(text) * W:g}"'
            if color:
                attrs += f' fill="{color}"'
                if dim:
                    attrs += ' fill-opacity="0.55"'
            elif dim:
                attrs += ' fill="#7d8590"'
            if bold:
                attrs += ' font-weight="bold"'
            spans.append(
                " " * before + f"<tspan {attrs}>{escape(text)}</tspan>" + raw[before + len(text) :]
            )
        else:
            spans.append(raw)
        col += len(raw)
    content = "".join(spans).rstrip()
    if content:
        return f'<text class="@" y="{TOP + i * H + 13}">{content}</text>'


def elements(rows):
    shapes = defaultdict(list)
    for i, row in enumerate(rows):
        text = []
        for j, (ch, style) in enumerate(row):
            if ch in GLYPHS:
                for x, y, w, h in rectangles(ch):
                    shapes[style[0]].append((TOP + i * H + y, h, LEFT + j * W + x, w))
                ch = " "
            text.append((ch, style))
        line = text_row(i, text)
        if line:
            yield line
    for color, rects in shapes.items():
        yield f'<path class="@" fill="{color}" d="{path(rects)}"/>'


def cursor(row, col):
    return (
        f'<rect class="@" x="{LEFT + col * W:g}" y="{TOP + row * H}" '
        f'width="{W}" height="{H}" fill="#c9d1d9"/>'
    )


def animation(frames, fade):
    # Keep each unchanged row or path on screen until its next change. The
    # Rust picture reader reconstructs just the elements marked z (at rest).
    runs = []
    latest = {}
    for start, end, frame in frames:
        for item in frame:
            if item in latest and runs[latest[item]][2] == start:
                runs[latest[item]][2] = end
            else:
                latest[item] = len(runs)
                runs.append([item, start, end])

    classes = {}
    styles = {}
    drawing = []
    # Draw cursors over the text. The version fade and cursor blink have
    # dedicated keyframes. All other elements share simple on/off intervals.
    for item, start, end in sorted(runs, key=lambda run: run[0].startswith("<rect")):
        if "Fusor Code" in item:
            name, times = "kn", fade
        elif item == cursor(EDITOR_ROW, 2):
            name = "kc"
            times = {0: 0, start: 1}
            times.update({time: i % 2 for i, time in enumerate(BLINK)})
        else:
            name = classes.setdefault((start, end), f"k{len(classes)}")
            times = {0: 0, start: 1}
            if end < 100:
                times.update({end: 0, 100: 0})
        styles[name] = times
        label = name + (" z" if end == 100 else "")
        drawing.append(item.replace('class="@"', f'class="{label}"'))

    css = [f".{name}{{animation-name:{name}}}" for name in [*classes.values(), "kn", "kc"]]
    for name, times in styles.items():
        steps = "".join(f"{time}%{{opacity:{opacity:g}}}" for time, opacity in times.items())
        css.append(f"@keyframes {name}{{{steps}}}")
    return "\n".join(css), "\n".join(drawing)


def tagline_level(rows):
    # The first letter after the two-cell indent is grey. Use its red channel.
    _, (color, _, _) = rows[7][2]
    return int(color[1:3], 16)


def render(prompt, banner, project):
    frames = []
    for start, end, pane in zip(PROMPT, PROMPT[1:] + [CLEAR], prompt, strict=True):
        rows = layout(pane, project, False)
        frame = list(elements(rows))
        if start < PROMPT[6]:
            frame.append(cursor(0, len(rows[0]) + (1 if start == 0 else 0)))
        frames.append((start, end, frame))

    # Draw the version just once in its final style. Fade it with the tagline,
    # using the brightness recorded at each step of the animation.
    last = layout(banner[-1], project, True)
    brightness = tagline_level(last)
    fade = {0: 0}
    for start, end, pane in zip(BANNER, BANNER[1:] + [100], banner, strict=True):
        rows = layout(pane, project, True)
        if rows[9]:
            fade[start] = round(tagline_level(rows) / brightness, 2)
            rows[9] = last[9]
        frames.append((start, end, [*elements(rows), cursor(EDITOR_ROW, 2)]))

    css, drawing = animation(frames, fade)
    if project in drawing or "fusor-picture-" in drawing:
        raise ValueError("Temporary path in picture")
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {HEIGHT}" width="{WIDTH}" height="{HEIGHT}" role="img" aria-labelledby="title desc">
<title id="title">Fusor starting in a terminal</title>
<desc id="desc">The command fusor is typed. Fusor asks whether to trust the files in the folder, and one Enter answers yes and remembers it. Fusor draws its launch banner and opens a chat ready for a prompt.</desc>
<style>
.t>*{{opacity:0;animation-duration:11.3s;animation-timing-function:step-end;animation-iteration-count:infinite}}
{css}
@media (prefers-reduced-motion:reduce){{.t>*{{animation:none}}.t>.z{{opacity:1}}}}
</style>
<rect x="0.5" y="0.5" width="{WIDTH - 1}" height="{HEIGHT - 1}" rx="10" fill="#0d1117" stroke="#30363d"/>
<path d="M0.5 34.5H{WIDTH - 0.5}" stroke="#21262d"/>
<circle cx="20" cy="17" r="5.5" fill="#30363d"/><circle cx="38" cy="17" r="5.5" fill="#30363d"/><circle cx="56" cy="17" r="5.5" fill="#30363d"/>
<text x="{WIDTH / 2:g}" y="21" text-anchor="middle" font-family="-apple-system,BlinkMacSystemFont,'Segoe UI','Noto Sans',Helvetica,Arial,sans-serif" font-size="12" fill="#7d8590">fusor</text>
<g class="t" font-family="ui-monospace,SFMono-Regular,'SF Mono',Menlo,Consolas,'Liberation Mono','DejaVu Sans Mono',monospace" font-size="14" fill="#c9d1d9" xml:space="preserve" style="white-space:pre">
{drawing}
</g>
</svg>
"""
