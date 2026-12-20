#!/usr/bin/env python3
"""A canvas of panes on a motion stage (hotty SPEC §5.6). The host owns the
clock, the gestures and what is shown until it commits."""

import html
import json
import math
import os
import shutil
import subprocess
import sys
import time
from collections import defaultdict
from dataclasses import dataclass, replace
from pathlib import Path

import native

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[3]
sys.path.insert(0, str(Path(os.getenv("HOTTY_DIR", ROOT / "hotty/hotty-0.13")) / "clients/python"))
from hotty import Hotty, cells, delete, encode, motion, set_text, source

prototype = Path(os.getenv("POD_CANVAS") or sys.exit("set POD_CANVAS to the prototype's directory"))
data = json.loads(subprocess.check_output(["/usr/bin/node", HERE / "fixture.cjs", prototype]))
pods, parents, roots = data["pods"], data["parentOf"], data["roots"]
css = "<style>" + (HERE / "style.css").read_text() + "</style>"
prefs = Path(os.getenv("POD_PREFS", HERE.parent.parent / "target/pod-preferences.json"))
trace = os.getenv("POD_TRACE")


def record(*args):
    if trace:
        with open(trace, "a") as f:
            print(round(time.monotonic(), 3), *args, file=f)


def icon(name, color="#ccd1db", size=17):
    path = data["paths"][name]
    return (
        f'<svg width="{size}" height="{size}" viewBox="0 0 24 24">'
        f'<path fill="none" stroke="{color}" stroke-width="1.7" stroke-linejoin="round" '
        f'stroke-linecap="round" d="{path}"/></svg>'
    )


def shade(tint, base="202124", amount=0.12):
    a, b = bytes.fromhex(tint[1:]), bytes.fromhex(base)
    return "#" + bytes(round(i * amount + j * (1 - amount)) for i, j in zip(a, b)).hex()


def tile(key):
    pod = pods[key]
    tint, kind = pod["tint"], pod["kind"]
    status = {"Running": "#89d1a5", "Waiting": "#e9c27f", "Idle": "#888e9a"}[pod["activity"]]
    marker = "!" if pod["activity"] == "Waiting" else ""
    inner = icon(kind, "#f09473" if kind == "claude" else "#d1d9e8", 13)
    return (
        f'<div class="tile" style="color:{tint};background:{shade(tint, amount=0.23)}">'
        f'{pod["letters"]}<div class="ico">{inner}</div>'
        f'<div class="dot" style="background:{status}">{marker}</div></div>'
    )


def title(key):
    p = pods[key]
    return (
        tile(key) + f'<div class="grow" style="overflow:hidden"><div class="name" '
        f'style="color:{p["tint"]}">{p["name"]}</div><div class="sub">{p["summary"]}</div></div>'
    )


def bar(key, right=""):
    return f'<div class="line bar" style="background:{shade(pods[key]["tint"])}">{title(key)}{right}</div>'


def kids(key):
    return pods[key]["children"]


def adjacent(key, direction):
    ids = kids(parents[key]) if key in parents else roots
    return ids[(ids.index(key) + direction) % len(ids)] if len(ids) > 1 else ""


def action(key):
    return "enter." + key if key else ""


@dataclass(frozen=True)
class Visit:
    key: str
    preview: str = ""
    camera: tuple = ()
    peer: int = 0


class Canvas:
    def __init__(self, tty, caps):
        self.tty = tty
        self.cell = caps.cell_css
        self.native = hasattr(caps, "has") and caps.has("cells")
        self.placed = None
        self.box = None
        self.shells = {}
        self.markup = ""
        self.rev = 0
        self.history = [Visit("api")]
        self.step = 0
        self.selected = {k: kids(k)[0] for k in pods if kids(k)}
        self.drafts = defaultdict(str)
        self.caret = {}
        self.last_focus = {}
        self.focus = ""
        self.tabs = defaultdict(list)
        self.active = defaultdict(str)
        self.split = defaultdict(str)
        self.sent = {}
        self.routes = {}
        self.retired = set()
        self.last_camera = {}
        self.resize()
        if (self.tall or self.w >= 1080) and self.h >= 580:
            self.split["api"] = "Build log"
        try:
            self.pref = json.loads(prefs.read_text())
        except (ValueError, OSError):
            self.pref = {}

    def resize(self):
        self.size = shutil.get_terminal_size()
        self.w, self.h = [max(minimum, int(n * c)) for n, c, minimum in zip(self.size, self.cell, (280, 320))]
        record("size", self.w, self.h)

    @property
    def visit(self):
        return self.history[self.step]

    @property
    def tall(self):
        return self.h >= 900 and self.h > self.w >= 600

    @property
    def can_pin(self):
        return self.tall or self.w >= 820

    @property
    def pinned(self):
        return self.pref.get("pin", False) and self.can_pin

    @property
    def ratio_key(self):
        return "rows" if self.tall else "columns"

    def save(self):
        prefs.write_text(json.dumps(self.pref))

    def source(self, name, w, h, markup):
        if name not in self.sources:
            c, r = [min(1000, max(1, round(n / unit))) for n, unit in zip((w, h), self.cell)]
            # Keep exact CSS layout metrics even when the backing ends between cells.
            scale_x = c * self.cell[0] / w
            scale_y = r * self.cell[1] / h
            style = f"width:{w}px;height:{h}px;transform-origin:0 0;transform:scale({scale_x},{scale_y})"
            self.sources[name] = (c, r, f'{css}<body style="{style}">{markup}</body>')
        return name

    def add(self, name, src, r, hit=None, **kw):
        if min(r[2:]) <= 0 or (kw.get("clip") and min(kw["clip"][2:]) <= 0):
            return
        v = dict(id=name, src=src, r=list(r), **kw)
        if hit is not None:
            v["hit"] = hit
        self.layers.append(v)

    def zone(self, name, r, **hit):
        self.add(name, "", r, hit)

    def top(self, canvas=False):
        w = self.w
        left = icon("back", "#dedfe3" if self.step or canvas else "#656970")
        if canvas:
            ui = (
                f'{icon("branch")} Canvas <div class="button">{len(roots)} roots</div>'
                '<div class="grow"></div><div class="sub">Drag or use two fingers to pan  ·  Pinch or use the wheel to zoom</div>'
            )
        else:
            ui = f'<div class="grow"></div><div class="button">{icon("branch")} Zoom out</div>'
        src = self.source(
            "mapbar" if canvas else "top", w, 58, f'<div class="full line top">{left}{ui}</div>'
        )
        self.add("toolbar", src, [0, 0, w, 58], {})
        self.zone("back", [0, 0, 58, 58], tap="back")
        if canvas:
            self.zone("roots", [130, 5, 95, 48], tap="roots")
        else:
            self.zone("zoom", [w - 140, 0, 140, 58], tap="map")

    def main_zones(self, key, selected, shown, child=False, floating=False):
        if child or floating:
            return {
                "left": action(selected),
                "right": "close" if floating else action(parents.get(key)),
                "up": "cycleUp",
                "down": "cycleDown",
            }
        return {
            "left": action(selected) if shown else ("reveal" if selected else ""),
            "right": action(parents.get(key)),
            "up": "peerUp",
            "down": "peerDown",
        }

    def pane(self, key, x, y, w, h, nav, child=False, pinned=False):
        w, h = max(120, int(w)), max(120, int(h))
        p = pods[key]
        active = "" if child else self.active[key]
        split = "" if child else self.split[key]
        tabs = [] if child else self.tabs[key]
        shelf = [] if child else [s for s in data["sides"].get(key, []) if s not in tabs and s != split]
        tint = p["tint"]
        head = f'<span class="sub">{p["activity"]}</span>'
        if child:
            head = f'<div class="line sub">{icon("branch")} {len(kids(key))}</div>' if kids(key) else ""
            if self.can_pin:
                head += f'<div class="button" style="background:#ffffff0b;border-color:{tint}77;color:{tint}">{icon("pin", tint)} {"Unpin" if pinned else "Pin"}</div>'
        border = tint if child else "#7393bb"
        if self.native and active == "Shell":
            head = '<span class="green sub">Live PTY  ·  Ctrl+] Main</span>'
        body = f'<div class="full panel" style="border-color:{border}">{bar(key, head)}'
        top = 66
        bottom = h
        if tabs:
            body += '<div class="line" style="height:40px;padding-left:14px;background:#282b31">'
            for i, tab in enumerate([""] + tabs):
                body += f'<div class="{"tab" if tab == active else "sub"}" style="width:100px">{tab or "Main"}</div>'
            body += "</div>"
            top += 40
        if shelf:
            bottom -= 44
            buttons = "".join(
                f'<div class="tab" style="width:110px">{icon("shell" if s == "Shell" else "logs")} {s}</div>'
                for s in shelf
            )
            body += (
                f'<div class="line sub" style="position:absolute;bottom:0;left:0;right:0;height:44px;background:#26272b;'
                f'border-top:1px solid #393b40;padding:0 12px">Sidecars {buttons}</div>'
            )
        members = [(active, top, bottom)]
        if split and bottom - top > 244:
            middle = round(top + (bottom - top) * 0.615)
            members = [(active, top, middle), (split, middle, bottom)]
        overlays = []
        for i, (member, start, end) in enumerate(members):
            if member:
                ico = icon("tab" if i else "below")
                body += (
                    f'<div class="line sub" style="position:absolute;top:{start}px;width:100%;height:40px;'
                    f'background:#292c31;padding:0 15px;border:1px solid #393b40">{icon("logs")} '
                    f'<b style="color:#eee">{member}</b> Sidecar<div class="grow"></div>{ico}　{icon("minus")}</div>'
                )
                start += 40
            foot = 0 if member or child else 28
            if self.native and member == "Shell" and i == 0:
                overlays.append((key + ".Shell", member, start, end - 6))
                continue
            prompt_y = end - foot - 55
            field = key + "." + member.replace(" ", "")
            focused = field == self.focus
            placeholder = (
                "Shell command"
                if member or p["kind"] == "shell"
                else ("Message Claude" if p["kind"] == "claude" else "Ask Codex to do anything")
            )
            draft = html.escape(self.drafts[field])
            if focused:
                value = self.drafts[field]
                at = self.caret.get(field, len(value))
                draft = html.escape(value[:at]) + '<span class="blue">▏</span>' + html.escape(value[at:])
            body += (
                f'<div class="line mono draft" style="position:absolute;top:{prompt_y}px;left:14px;right:14px;height:44px;'
                f'border-color:{"#a3c4fa" if focused else "#46484e"}">{icon("right", "#a3c4fa")}'
                f'<span style="color:{"#eee" if draft else "#a4a7ae"}">{draft or placeholder}</span></div>'
            )
            if foot:
                body += (
                    f'<div class="mono muted" style="position:absolute;top:{end - 29}px;left:16px;font-size:11px">'
                    f'<span class="blue">{data["programs"][p["kind"]]}</span>  ·  ~/src/canvas</div>'
                )
            overlays.append((field, member, start, prompt_y))
        body += "</div>"
        src = self.source(f"pane-{key}-{w}-{h}-{int(child)}-{int(pinned)}", w, h, body)
        self.add("pod-" + key, src, [x, y, w, h], {})
        for i, (field, member, start, py) in enumerate(overlays):
            content = data["text"][key] if not member else data["shell" if member == "Shell" else "build"]
            content_h = max(14, py - start)
            text_h = max(content_h, (315 if w > 720 else 435) if key == "api" and not member else 176)
            name = field.replace(".", "-")
            box = (
                self.grid_box(x + 2, y + start, w - 4, content_h)
                if self.native and not child and i == 0
                else None
            )
            if box:
                left, top, cols, rows = box
                cw, ch = self.cell
                rect = [left * cw, top * ch, cols * cw, rows * ch]
                session = self.shells.get(key) if member == "Shell" else None
                src = self.source(
                    f"text-{name}-grid-{cols}-{rows}",
                    rect[2],
                    rect[3],
                    native.preview(cols, rows, content, session),
                )
                self.add("text-" + name, src, rect, {}, clip=rect)
            else:
                txt = self.source(
                    f"text-{name}-{w}-{text_h}",
                    w - 4,
                    text_h,
                    f'<div style="padding:18px 22px">{content}</div>',
                )
                self.add(
                    "text-" + name,
                    txt,
                    [x + 2, y + start, w - 4, text_h],
                    {},
                    clip=[x + 2, y + start, w - 4, content_h],
                    scroll="text-" + name,
                )
            if not (self.native and member == "Shell" and i == 0):
                self.zone("input-" + name, [x + 12, y + py, w - 24, 45], tap="draft." + field)
            if member:
                self.zone("mode-" + name, [x + w - 90, y + start - 40, 46, 40], tap="tab" if i else "split")
                self.zone("min-" + name, [x + w - 44, y + start - 40, 44, 40], tap="minbelow" if i else "min")
        for i, tab in enumerate([""] + tabs if tabs else []):
            self.zone(
                f"tab-{key}-{i}", [x + 10 + i * 112, y + 66, 112, 40], tap="side." + tab.replace(" ", "")
            )
        for i, s in enumerate(shelf):
            self.zone(
                f"shelf-{key}-{i}", [x + 70 + i * 122, y + h - 44, 122, 44], tap="side." + s.replace(" ", "")
            )
        self.zone("header-" + key, [x, y, w, 66], tap=action(key) if child else "", **nav)
        # Exposed edges and the lower band share navigation but keep controls operable.
        for j, sx in enumerate((x, x + w - 12)):
            self.zone(f"edge-{key}-{j}", [sx, y + 66, 12, h - 66], **nav)
        if not split and not (self.native and active == "Shell"):
            by = max(y + 66, y + h - max(90, min(150, h * 0.22)))
            self.zone(
                "bottom-" + key,
                [x + 12, by, w - 24, max(0, y + h - by - (44 if shelf else 0))],
                tap="draft." + overlays[0][0],
                **nav,
            )
        if child and self.can_pin:
            self.zone("pin", [x + w - 108, y + 6, 108, 52], tap="pin")

    def layout(self, key, selected="", shown=False, pinned=False, ratio=None, tips=False):
        self.layers = []
        w, h = self.w, self.h
        up = parents.get(key)
        selected = selected or self.selected.get(key, "")
        pinned = bool(pinned and selected)
        shown = bool((shown or pinned) and selected)
        floating = shown and not pinned
        x, y = (58 if up else 14), 70
        full = h - y - 14
        edge = w - 78 if selected else w - 14
        span = edge - x
        main = [x, y, span, full]
        child = [max(x + 24, int(0.15 * w)), y, edge - max(x + 24, int(0.15 * w)), full]
        if pinned:
            factor = ratio if ratio is not None else self.pref.get(self.ratio_key, 0.4)
            if self.tall:
                ch = min(full - 232, max(220, round(full * factor)))
                main[3] = full - ch - 14
                child = [x, y + full - ch, span, ch]
            else:
                cw = min(span - 324, max(300, round((span + 64) * factor) - 64))
                main[2] = span - cw - 18
                child = [edge - cw, y, cw, full]
        if up:
            markup = (
                f'<div class="full panel" style="padding:13px 4px;background:#22242a">'
                f'{tile(up)}<div class="blue" style="position:absolute;top:50%;left:13px">{icon("left")}</div>'
                f'<div class="blue" style="position:absolute;top:58%;left:8px;transform:rotate(-90deg);font-size:12px">{pods[up]["letters"]}</div></div>'
            )
            src = self.source("parent-" + up, 48, full, markup)
            self.add("parent-" + up, src, [0, y, 48, full], {"tap": action(up)})
        nav = self.main_zones(key, selected, shown)
        self.pane(key, *main, nav, pinned=pinned)
        if pinned:
            handle = self.source(
                "grip", 6, 66, '<div class="full" style="background:#646979;border-radius:4px"></div>'
            )
            if self.tall:
                self.add("divider-" + key, handle, [x + span / 2 - 29, child[1] - 9, 58, 4])
                self.zone("track", [x, child[1] - 14, span, 14], resize="resize", **nav)
            else:
                self.add("divider-" + key, handle, [child[0] - 11, y + full / 2 - 32, 4, 64])
                self.zone("track", [child[0] - 18, y, 18, full], resize="resize", **nav)
        if shown:
            cn = self.main_zones(key, selected, shown, True, floating)
            if floating:
                scrim = self.source("scrim", 20, 20, '<div class="full" style="background:#111216"></div>')
                self.add("shade", scrim, main, dict(tap="close", **cn), alpha=0.58)
            self.pane(selected, *child, cn, child=True, pinned=pinned)
        for i, k in enumerate(kids(key)):
            p = pods[k]
            active = shown and k == selected
            border = f"border:2px solid {p['tint']};background:{shade(p['tint'])}" if active else ""
            src = self.source(
                f"tile-{k}-{int(active)}",
                52,
                52,
                f'<div class="full square" style="{border}">{tile(k)}</div>',
            )
            tap = ("close" if floating else action(k)) if active else "select." + k
            zone = {"tap": tap, "right": action(selected), "reorder": "sort." + k, "tip": "tip." + k}
            self.add(
                "tile-" + k,
                src,
                [w - 68, y + i * 54, 52, 52],
                zone,
                scroll="list-" + key,
                clip=[w - 78, y, 78, full],
            )
            if tips:
                tip = self.source(
                    "tip-" + k,
                    300,
                    142,
                    f'<div class="full tip"><div class="line">{title(k)}</div><pre style="margin-top:12px;font-size:12px">{data["samples"].get(k, "")}</pre></div>',
                )
                self.routes["tip." + k] = {
                    "views": [
                        {
                            "id": "tooltip",
                            "src": tip,
                            "r": [max(0, w - 380), min(h - 150, y + i * 54), 300, 142],
                        }
                    ]
                }
        self.top()
        return self.layers

    def camera(self, key, mode="overview"):
        tree = data["tree"]
        a = tree["points"][key]
        w, h = self.w, self.h - 126
        if mode in ("fit", "roots"):
            y = 0 if mode == "fit" else tree["points"][roots[0]]["y"]
            height = tree["bounds"]["h"] if mode == "fit" else tree["points"][roots[-1]]["y"] + 272 - y
            width = tree["bounds"]["w"] if mode == "fit" else 308
            k = max(0.035, min((w - 34) / width, (h - 28) / height, 1.3))
            return (max(16, (w - width * k) / 2), 58 + (h - height * k) / 2 - y * k, k)
        k = min(1.12, (w - 34) / 308) if mode == "center" else min(0.92, max(0.6, (w - 32) / 1096))
        x = w / 2 - (a["x"] + 154) * k
        if mode != "center":
            x = max(w - tree["bounds"]["w"] * k - 16, min(16, x))
        return (x, 58 + h / 2 - (a["y"] + 136) * k, k)

    def forest(self, key, camera):
        self.layers = []
        w, h = self.w, self.h
        pattern = self.source(
            "dots",
            w,
            h,
            '<div class="full" style="background:radial-gradient(circle,#393d47 1px,transparent 1.4px) 0 0/24px 24px"></div>',
        )
        self.add("dots", pattern, [0, 0, w, h], {})
        points = data["tree"]["points"]
        for k, pos in points.items():
            if k not in parents:
                continue
            start = points[parents[k]]["y"] + 136
            finish = pos["y"] + 136
            length = abs(finish - start) + 6
            a, b = (3, length - 3) if start < finish else (length - 3, 3)
            bend = 14 if b > a else -14
            d = (
                f"M0 {a} H29 Q43 {a} 43 {a + bend} V{b - bend} Q43 {b} 57 {b} H86"
                if abs(a - b) > 28
                else f"M0 {a} C43 {a} 43 {b} 86 {b}"
            )
            stroke = "#9bc5ff" if k == key else "#636c80"
            src = self.source(
                "wire-" + k,
                86,
                length,
                f'<svg width="86" height="{length}" viewBox="0 0 86 {length}"><path fill="none" stroke="{stroke}" stroke-width="2" d="{d}"/></svg>',
            )
            self.add("wire-" + k, src, [pos["x"] - 86, min(start, finish) - 3, 86, length], world=True)
        for k, pos in points.items():
            p = pods[k]
            status = p["activity"]
            tint = {"Idle": "#818897", "Running": "#8ed2a9", "Waiting": "#e7bf7f"}[status]
            edge = "#a3c4fa" if k == key else "#484c57"
            right = icon("fit") if k == key else ""
            stats = f"{icon('branch')} {len(kids(k))}" if kids(k) else ""
            x, y = pos["x"], pos["y"]
            body = (
                f'<div class="full card" style="border:2px solid {edge}">{bar(k, right)}'
                '<div class="mono muted" style="position:absolute;left:8px;right:8px;bottom:32px;background:#303236;font-size:7px;padding:2px">'
                f'❯ {data["programs"][p["kind"]]}　<span class="green" id="tick"></span></div>'
                f'<div class="line full sub" style="top:241px;background:#27292e;padding:0 12px;"><span style="color:{tint}">●</span>'
                f'{status}<div class="grow"></div>{stats}</div></div>'
            )
            src = self.source("card-" + k, 308, 272, body)
            self.add("pod-" + k, src, [x, y, 308, 272], {"tap": action(k)}, world=True)
            # If the main transcript is prepared, both views sample precisely that frame.
            name = "text-" + k + "-"
            source = (
                next((n for n in self.sources if n.startswith(name + "-")), None)
                if k in (key, self.selected.get(key))
                else None
            )
            if source:
                c, r, _ = self.sources[source]
                th = min(151, 290 * r * self.cell[1] / (c * self.cell[0]))
            else:
                source = self.source(
                    "mini-" + k, 810, 420, f'<div style="padding:16px">{data["text"][k]}</div>'
                )
                th = 150
            self.add(name, source, [x + 8, y + 72, 292, th], world=True)
        self.top(True)
        z = self.source(
            "zoomtools",
            308,
            47,
            '<div class="line full panel" style="background:#292c32;justify-content:space-around;font-size:13px">'
            f'{icon("minus")}<span id="level">{round(camera[2] * 100)}%</span>{icon("plus")}{icon("fit")} Fit {icon("branch")} Current</div>',
        )
        x = w / 2 - 154
        self.add("zoomtools", z, [x, h - 60, 308, 47], {})
        for name, left, width in [("minus", 0, 46), ("plus", 86, 44), ("fit", 130, 76), ("center", 206, 102)]:
            self.zone("tool-" + name, [x + left, h - 60, width, 47], tap=name)
        return self.layers

    def make_plan(self, ack, ms):
        self.sources, self.routes = {}, {}
        v = self.visit
        key = v.key
        selected = self.selected.get(key, "")
        pinned = self.pinned
        shown = bool(v.preview or pinned or (self.pref.get("pin") and not self.can_pin))
        if v.camera:
            for k in [key] + [p for p in pods if p != key]:
                target = self.layout(k, pinned=pinned)
                self.route(action(k), target)
            views = self.forest(key, v.camera)
            for op in ("fit", "roots", "center"):
                self.route(op, views, camera=self.camera(key, op))
        else:
            views = self.layout(key, selected, shown, pinned, tips=True)
            if selected:
                if not shown:
                    self.route("reveal", self.layout(key, selected, True), (-self.w * 0.8, 0))
                elif not pinned:
                    self.route("close", self.layout(key), (self.w * 0.8, 0))
                if shown and self.can_pin:
                    self.route("pin", self.layout(key, selected, True, not pinned))
                if pinned:
                    f = self.pref.get(self.ratio_key, 0.4)
                    span = self.h - 84 if self.tall else self.w - (72 if key in parents else 28)
                    limits = (1 - 232 / span, 220 / span) if self.tall else (1 - 260 / span, 364 / span)
                    f = max(limits[1], min(limits[0], f))
                    for direction, limit in zip(("L", "R"), limits):
                        self.route(
                            "resize" + direction,
                            self.layout(key, selected, True, True, limit),
                            distance=max(1, abs(limit - f) * span),
                        )
                for k in kids(key):
                    if k != selected or not shown:
                        self.route(
                            "select." + k,
                            self.layout(key, k, True, pinned),
                            (-self.w * 0.8, 0) if not shown else (0, 0),
                        )
                for label, d in [("cycleUp", 1), ("cycleDown", -1)]:
                    k = adjacent(selected, d)
                    if k:
                        self.route(label, self.layout(key, k, True, pinned), (0, -self.h * d), threshold=42)
                self.route(action(selected), self.layout(selected, pinned=pinned), (-self.w * 0.75, 0))
            if key in parents:
                p = parents[key]
                self.route(action(p), self.layout(p, key, pinned=pinned), (self.w * 0.75, 0))
            for label, d in [("peerUp", 1), ("peerDown", -1)]:
                k = adjacent(key, d)
                if k:
                    self.route(label, self.layout(k, pinned=pinned), (0, -self.h * d), threshold=42)
            camera = self.last_camera.get(key) or self.camera(key)
            self.route("map", self.forest(key, camera), camera=camera)
        if self.step:
            previous = self.history[self.step - 1]
            if previous.camera:
                self.route("back", self.forest(previous.key, previous.camera), camera=previous.camera)
            else:
                self.route(
                    "back",
                    self.layout(previous.key, previous.preview, bool(previous.preview), pinned),
                    (0, self.h * v.peer) if v.peer else (self.w * 0.75, 0) if v.preview else (0, 0),
                )
        plan = {"rev": self.rev, "views": views, "routes": self.routes, "ack": ack, "ms": ms, "reveal": "map"}
        if v.camera:
            plan["camera"] = list(v.camera)
        return plan

    def route(self, action_id, views, shift=(0, 0), distance=None, threshold=None, camera=None):
        # Only the active pose requires hit zones. The destination is visual until confirmed.
        target = [{k: v for k, v in item.items() if k != "hit"} for item in views if item["src"]]
        self.routes[action_id] = {
            "views": target,
            "shift": list(shift),
            "distance": distance or max(140, *map(abs, shift)),
            "threshold": threshold or min(70, self.w * 0.14),
        }
        if camera:
            self.routes[action_id]["camera"] = list(camera)

    @property
    def shell(self):
        if self.box and self.active[self.visit.key] == "Shell":
            return self.shells.get(self.visit.key)
        return None

    def grid_box(self, x, y, w, h):
        cw, ch = self.cell
        left = math.ceil((x + 12) / cw)
        top = math.ceil((y + 5) / ch)
        cols = min(self.size.columns, math.floor((x + w - 12) / cw)) - left
        rows = min(self.size.lines, math.floor((y + h - 2) / ch)) - top
        if cols >= 8 and rows >= 2:
            return [left, top, cols, rows]
        return None

    def bind_cells(self, plan):
        self.box = None
        if self.visit.camera:
            return
        key = self.visit.key
        member = self.active[key]
        name = "text-" + key + "-" + member.replace(" ", "")
        view = next((v for v in plan["views"] if v["id"] == name), None)
        if not view:
            return
        if "scroll" in view:
            return
        # The placement of the cells says where they are, and they are whole.
        del view["clip"]
        rect = view.pop("r")
        self.box = [round(n / unit) for n, unit in zip(rect, (*self.cell, *self.cell))]
        view["cells"] = "grid"
        self.markup = data["text"][key] if not member else data["build"]
        if member == "Shell":
            if key not in self.shells:
                self.shells[key] = native.Shell(self.box)
            self.shells[key].resize(self.box)
        record("native", key, member, self.box)

    def cell_text(self):
        if self.shell:
            return self.shell.paint(self.box)
        return native.sample(self.box, self.markup)

    def send(self, ack="", ms=300):
        self.rev += 1
        plan = self.make_plan(ack, ms)
        if self.native:
            self.bind_cells(plan)
        messages = ["\033[?25l"]
        for n, (c, r, doc) in self.sources.items():
            if self.sent.get(n) != (c, r, doc):
                messages.append(source(n, "scene", c, r, doc))
        for n in self.retired - self.sources.keys():
            messages.append(delete(n))
        messages += self.place_cells()
        stage = motion("scene", self.size.columns, self.size.lines, plan)
        messages += ["\033[H", stage]
        if self.box:
            messages.append(self.cell_text())
        self.tty.write("\033[?2026h" + "".join(messages) + "\033[?2026l")
        # Keep the outgoing backings until the next transition.
        self.retired = self.sent.keys() - self.sources.keys()
        self.sent = self.sources
        record(self.rev, self.visit, ack, "pinned", self.pinned, len(stage), len(messages))

    def place_cells(self):
        """Put the cells surface where the plan's view of it is. A stage
        without one is see-through, so what the cells said is erased."""
        if self.box == self.placed:
            return
        if self.placed:
            yield native.erase(self.placed)
        else:
            yield cells("grid")
        self.placed = self.box
        if self.box:
            x, y, c, r = self.box
            place = {"a": "place", "s": "grid", "c": c, "r": r, "C": 1}
            yield f"\033[{y + 1};{x + 1}H" + encode(place)
        else:
            yield delete("grid")

    def push(self, v):
        self.history[self.step + 1 :] = [v]
        self.step += 1

    def choose(self, k):
        self.selected[self.visit.key] = k
        if not self.pinned:
            new = replace(self.visit, preview=k)
            if self.visit.preview:
                self.history[self.step] = new
            else:
                self.push(new)

    def perform(self, op, detail=None):
        v = self.visit
        key = v.key
        k = self.selected.get(key)
        # The stage waits for the plan that answers its action, whatever comes
        # of it. One it had a route for is there already.
        ack = op if detail and op in self.routes else ""
        cmd, _, target = op.partition(".")
        detail = detail or {}
        record("action", op, detail)
        if v.camera and detail.get("camera"):
            v = replace(v, camera=tuple(detail["camera"]))
            self.last_camera[key] = v.camera
            self.history[self.step] = v
        if self.focus:
            self.last_focus[key] = self.focus
        self.focus = ""
        if cmd == "draft":
            self.focus = target
        elif cmd in ("close", "back", "forward"):
            self.step = max(0, min(self.step + (1 if cmd == "forward" else -1), len(self.history) - 1))
            if self.visit.preview:
                self.selected[self.visit.key] = self.visit.preview
        elif cmd == "map":
            self.push(Visit(key, camera=self.last_camera.get(key) or self.camera(key)))
        elif cmd in ("fit", "roots", "center", "plus", "minus", "pan") and v.camera:
            if cmd in ("plus", "minus", "pan"):
                x, y, k = v.camera
                scale = max(0.035, min(1.5, k * {"plus": 1.25, "minus": 0.8, "pan": 1}[cmd]))
                dx, dy = detail.get("travel", [0, 0])
                camera = (
                    self.w / 2 + (x - self.w / 2) * scale / k + dx,
                    self.h / 2 + (y - self.h / 2) * scale / k + dy,
                    scale,
                )
            else:
                camera = self.camera(key, cmd)
            self.history[self.step] = replace(v, camera=camera)
        elif cmd == "pin":
            new = not self.pinned
            self.pref["pin"] = new
            self.save()
            if new and v.preview:
                self.step = max(0, self.step - 1)
                self.history = self.history[: self.step + 1]
            elif not new:
                self.choose(k)
        elif cmd == "resize":
            span = self.h - 84 if self.tall else self.w - (72 if key in parents else 28)
            hi, lo = (1 - 232 / span, 220 / span) if self.tall else (1 - 260 / span, 364 / span)
            value = (
                max(lo, min(hi, self.pref.get(self.ratio_key, 0.4))) - detail["travel"][int(self.tall)] / span
            )
            self.pref[self.ratio_key] = min(hi, max(lo, value))
            self.save()
        elif cmd == "enter" and target in pods:
            if parents.get(key) == target:
                self.selected[target] = key
            self.push(Visit(target))
        elif cmd in ("peerUp", "peerDown", "cycleUp", "cycleDown"):
            direction = 1 if cmd.endswith("Up") else -1
            if cmd.startswith("peer"):
                other = adjacent(key, direction)
                if other:
                    self.push(Visit(other, peer=direction))
            elif k:
                self.choose(adjacent(k, direction) or k)
        elif cmd == "sort":
            other = detail.get("drop", "").partition(".")[2]
            ids = kids(key)
            if target in ids and other in ids:
                i = ids.index(other)
                ids.remove(target)
                ids.insert(i, target)
                order = json.dumps({name: kids(name) for name in pods if kids(name)})
                data["tree"] = json.loads(
                    subprocess.check_output(["/usr/bin/node", HERE / "fixture.cjs", prototype, order])
                )["tree"]
        elif cmd in ("reveal", "select"):
            self.choose(target or k)
        elif cmd in ("side", "min", "minbelow", "split", "tab"):
            tabs = self.tabs[key]
            if cmd == "minbelow":
                self.split[key] = ""
            elif cmd in ("split", "min"):
                active = self.active[key]
                if cmd == "split":
                    self.split[key] = active
                if active in tabs:
                    tabs.remove(active)
                self.active[key] = ""
            else:
                member = self.split[key] if cmd == "tab" else target.replace("Buildlog", "Build log")
                if cmd == "tab":
                    self.split[key] = ""
                if member and member not in tabs:
                    tabs.append(member)
                self.active[key] = member
        if (
            cmd in ("back", "forward", "close", "enter", "peerUp", "peerDown", "resize", "sort")
            and not self.visit.camera
        ):
            field = self.last_focus.get(self.visit.key, "")
            if field and field.split(".")[0] in (
                self.visit.key,
                self.visit.preview,
                self.selected.get(self.visit.key) if self.pinned else "",
            ):
                self.focus = field
        self.send(ack, 0 if cmd == "draft" else 220 if cmd == "resize" else 300)

    def key(self, b):
        if self.shell and not self.visit.preview:
            if b == b"\x1d":
                self.perform("side.")
            else:
                self.shell.queue += b
            return
        if b == b"\x14" and self.box and not self.visit.preview:
            if self.split[self.visit.key] == "Shell":
                self.split[self.visit.key] = ""
            self.perform("side.Shell")
            return
        if b in (b"\x03", b"\x04"):
            raise KeyboardInterrupt
        if b == b"\x1b":
            if self.focus:
                self.last_focus.pop(self.visit.key, None)
                self.focus = ""
                self.send(ms=0)
            else:
                self.perform("back" if self.visit.preview or self.visit.camera else "map")
        elif self.focus:
            value = self.drafts[self.focus]
            at = self.caret.get(self.focus, len(value))
            if b in (b"\x7f", b"\x08"):
                value = value[: max(0, at - 1)] + value[at:]
                at -= 1
            elif b == b"\x1b[3~":
                value = value[:at] + value[at + 1 :]
            elif b == b"\x1b[D":
                at -= 1
            elif b == b"\x1b[C":
                at += 1
            elif not b.startswith(b"\x1b"):
                insert = "".join(c for c in b.decode(errors="ignore") if c.isprintable())
                value = value[:at] + insert + value[at:]
                at += len(insert)
            self.drafts[self.focus] = value[:256]
            self.caret[self.focus] = max(0, min(at, len(value), 256))
            self.send(ms=0)
        elif b in (b"\x1b[D", b"\x1b[C", b"\x1b[A", b"\x1b[B"):
            direction = b[-1:]
            if self.visit.camera:
                move = {b"A": [0, 60], b"B": [0, -60], b"C": [-60, 0], b"D": [60, 0]}[direction]
                self.perform("pan", {"travel": move})
            else:
                k = self.visit.key
                if direction in (b"A", b"B") and kids(k):
                    i = kids(k).index(self.selected[k]) + (1 if direction == b"B" else -1)
                    if 0 <= i < len(kids(k)):
                        self.perform("select." + kids(k)[i])
                else:
                    self.perform("back" if direction == b"D" else "forward")
        elif b == b"q":
            raise KeyboardInterrupt
        elif b in (b"-", b"=", b"+", b"0"):
            self.perform(
                "map" if not self.visit.camera else "fit" if b == b"0" else "minus" if b == b"-" else "plus"
            )
        elif b == b"\r" and kids(self.visit.key):
            self.perform(action(self.selected[self.visit.key]))

    def camera_changed(self, detail):
        if not self.visit.camera or detail["rev"] != self.rev:
            return
        c = tuple(detail["camera"])
        self.last_camera[self.visit.key] = c
        self.history[self.step] = replace(self.visit, camera=c)
        self.tty.write(set_text("zoomtools", "level", f"{round(100 * c[2])}%"))

    def running_cards(self):
        x, y, k = self.visit.camera
        if k < 0.51:
            return
        for key, pos in data["tree"]["points"].items():
            if (
                pods[key]["activity"] == "Running"
                and -308 * k < x + pos["x"] * k < self.w
                and -272 * k < y + pos["y"] * k < self.h
            ):
                yield key

    def run(self):
        self.tty.write("\033[?1049h\033[?25l\033[H")
        self.tty.doc("scene", "<body>Pod canvas</body>")
        self.send(ms=0)
        tick = 0
        while True:
            for key, session in list(self.shells.items()):
                try:
                    if session.pump() and session is self.shell:
                        self.tty.write("\033[?2026h" + self.cell_text() + "\033[?2026l")
                except (EOFError, OSError):
                    session.close()
                    del self.shells[key]
                    if self.active[key] == "Shell":
                        self.active[key] = ""
                        self.send(ms=0)
            if self.tty.read(0.016 if self.shells else 0.1):
                msgs, keys = self.tty.take()
                for m in msgs:
                    if m["a"] == "err":
                        raise RuntimeError((m.control, m.payload))
                    if m["e"] == "motion" and m["s"] == "scene":
                        detail = m.body
                        if detail["rev"] == self.rev:
                            if delay := os.getenv("POD_DELAY_MS"):
                                record("delaying", m["t"], delay)
                                time.sleep(float(delay) / 1000)
                            self.perform(m["t"], detail)
                    if m["e"] == "camera" and m["s"] == "scene":
                        self.camera_changed(m.body)
                    if m["e"] == "caps" and "cellcss" in m.body:
                        self.cell = [m.body["cellcss"][k] for k in ("w", "h")]
                        self.resize()
                        self.send(ms=0)
                if keys:
                    self.key(keys)
            if self.size != shutil.get_terminal_size():
                self.resize()
                self.send(ms=0)
            if self.box and not self.shell and time.monotonic() > tick:
                tick = time.monotonic() + 1
                self.tty.write(native.grid([*self.box[:3], 1], [native.status_line(self.box[2])]))
            if self.visit.camera and time.monotonic() > tick:
                tick = time.monotonic() + 1
                self.tty.write(
                    "".join(
                        set_text("card-" + k, "tick", "● " + time.strftime("%H:%M:%S"))
                        for k in self.running_cards()
                    )
                )


def main():
    tty = Hotty()
    with tty.raw():
        caps = tty.query(3)
        if not caps or not caps.has("motion"):
            print("The terminal has no motion stages (hotty 0.13). Run examples/pod_canvas/run.sh.")
            return
        app = Canvas(tty, caps)
        try:
            app.run()
        except KeyboardInterrupt:
            pass
        finally:
            for session in app.shells.values():
                session.close()
            tty.write(encode({"a": "del"}) + "\033[?25h\033[?1049l")


if __name__ == "__main__":
    main()
