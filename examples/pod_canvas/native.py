"""Write the selected pane into the outer terminal's real cell grid."""

import ctypes as c
import html
import os
import pty
import re
import select
import signal
import termios
import textwrap
import time
import unicodedata


def fit(text, cols):
    """Keep control sequences and wide characters inside the declared grid."""
    line = []
    used = 0
    for ch in text:
        if not ch.isprintable():
            continue
        width = 0 if unicodedata.combining(ch) else 2 if unicodedata.east_asian_width(ch) in "WF" else 1
        if used + width > cols:
            break
        line.append(ch)
        used += width
    return "".join(line) + " " * (cols - used)


def transcript(markup, width):
    for match in re.finditer(r"<(pre|p)\b([^>]*)>(.*?)</\1>", markup, re.DOTALL):
        tag, attrs, body = match.groups()
        text = html.unescape(re.sub("<[^>]+>", "", body))
        if tag == "pre":
            for line in text.splitlines():
                yield "38;2;156;211;186", "  " + line
        else:
            ask = "ask" in attrs
            for i, line in enumerate(textwrap.wrap(text, max(1, width - 3))):
                yield (
                    "38;2;169;203;252" if ask else "38;2;233;233;239",
                    ("  " if i else "❯ " if ask else "● ") + line,
                )
        yield "0", ""


def grid(box, lines):
    x, y, cols, rows = box
    entries = iter(lines)
    out = []
    for row in range(rows):
        color, text = next(entries, ("0", ""))
        out.append(f"\033[{y + row + 1};{x + 1}H\033[0;{color};48;2;32;33;36m{fit(text, cols)}")
    return "".join(out) + "\033[0m\033[H"


def erase(box):
    x, y, cols, rows = box
    return "\033[0m" + "".join(f"\033[{y + row + 1};{x + 1}H\033[{cols}X" for row in range(rows))


def status_line(cols):
    status = "● Native cells   " + time.strftime("%H:%M:%S") + ("    Ctrl+T  Shell" if cols >= 44 else "")
    return ("38;2;140;207;176", status)


def sample(box, markup):
    return grid(box, [status_line(box[2]), *transcript(markup, box[2])])


def preview(cols, rows, markup, session):
    """Match the native row breaks in destinations prepared before a visit."""
    lines = session.lines() if session else [status_line(cols), *transcript(markup, cols)]
    out = [
        '<div style="font-family:var(--hotty-font, monospace);font-size:var(--hotty-cell-h);line-height:var(--hotty-cell-h);white-space:pre;overflow:hidden">'
    ]
    for style, text in lines[:rows]:
        color = "rgb(" + style[5:].replace(";", ",") + ")" if style.startswith("38;2;") else "inherit"
        out.append(
            f'<div style="height:var(--hotty-cell-h);overflow:hidden;color:{color};font-size:calc(var(--hotty-cell-h) * .81);letter-spacing:calc(var(--hotty-cell-w) - 1ch)">{html.escape(fit(text, cols).rstrip())}</div>'
        )
    return "".join(out) + "</div>"


class Rect(c.Structure):
    _fields_ = [(name, c.c_int) for name in ("top", "bottom", "left", "right")]


class Pos(c.Structure):
    _fields_ = [("row", c.c_int), ("col", c.c_int)]


class Shell:
    """One local PTY. libvterm interprets output, only printable text reaches the host."""

    def __init__(self, box):
        vt = self.lib = c.CDLL("libvterm.so.0")
        ptr, integer, size = c.c_void_p, c.c_int, c.c_size_t

        def bind(name, result, *args):
            fn = getattr(vt, "vterm_" + name)
            fn.argtypes, fn.restype = args, result

        bind("new", ptr, integer, integer)
        bind("free", None, ptr)
        bind("set_size", None, ptr, integer, integer)
        bind("set_utf8", None, ptr, integer)
        bind("obtain_screen", ptr, ptr)
        bind("obtain_state", ptr, ptr)
        bind("screen_enable_altscreen", None, ptr, integer)
        bind("screen_reset", None, ptr, integer)
        bind("input_write", size, ptr, c.c_char_p, size)
        bind("screen_get_text", size, ptr, ptr, size, Rect)
        bind("state_get_cursorpos", None, ptr, c.POINTER(Pos))
        self.size = (box[3], box[2])
        self.vt = vt.vterm_new(*self.size)
        if not self.vt:
            raise MemoryError
        vt.vterm_set_utf8(self.vt, 1)
        self.screen = vt.vterm_obtain_screen(self.vt)
        self.state = vt.vterm_obtain_state(self.vt)
        vt.vterm_screen_enable_altscreen(self.screen, 1)
        vt.vterm_screen_reset(self.screen, 1)
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            try:
                termios.tcsetwinsize(0, self.size)
                env = dict(os.environ, TERM="xterm-256color", PS1="\\w $ ", HISTFILE="/dev/null")
                for name in (
                    "LD_LIBRARY_PATH",
                    "PROMPT_COMMAND",
                    "BASH_ENV",
                ):
                    env.pop(name, None)
                os.execve("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], env)
            finally:
                os._exit(127)
        os.set_blocking(self.fd, False)
        self.queue = b""

    def resize(self, box):
        size = box[3], box[2]
        if self.size != size:
            self.lib.vterm_set_size(self.vt, *size)
            termios.tcsetwinsize(self.fd, size)
            self.size = size

    def pump(self):
        if self.queue and select.select([], [self.fd], [], 0)[1]:
            self.queue = self.queue[os.write(self.fd, self.queue) :]
        if not select.select([self.fd], [], [], 0)[0]:
            return False
        data = os.read(self.fd, 65536)
        if not data:
            raise EOFError
        self.lib.vterm_input_write(self.vt, data, len(data))
        return True

    def lines(self):
        lines = []
        rows, cols = self.size
        buf = c.create_string_buffer(cols * 24 + 1)
        for row in range(rows):
            n = self.lib.vterm_screen_get_text(self.screen, buf, len(buf), Rect(row, row + 1, 0, cols))
            lines.append(("38;2;229;234;240", buf.raw[:n].decode(errors="replace")))
        return lines

    def paint(self, box):
        rows, cols = self.size
        lines = self.lines()
        pos = Pos()
        self.lib.vterm_state_get_cursorpos(self.state, c.byref(pos))
        text = grid(box, lines)
        if 0 <= pos.row < rows and 0 <= pos.col < cols:
            text += f"\033[{box[1] + pos.row + 1};{box[0] + pos.col + 1}H\033[?25h"
        return text

    def close(self):
        self.lib.vterm_free(self.vt)
        os.close(self.fd)
        if not os.waitpid(self.pid, os.WNOHANG)[0]:
            try:
                os.kill(self.pid, signal.SIGHUP)
            except ProcessLookupError:
                pass
            # Closing the PTY delivers a hangup. Do not block the UI if a
            # foreground child has installed a handler.
            for _ in range(10):
                if os.waitpid(self.pid, os.WNOHANG)[0]:
                    return
                time.sleep(0.01)
