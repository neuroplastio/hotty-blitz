"""State and plan tests using the same fixtures as the native window."""

import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import canvas
import native


class TestCanvas(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        pref = patch.object(canvas, "prefs", Path(tmp.name) / "prefs.json")
        pref.start()
        self.addCleanup(pref.stop)
        self.app = canvas.Canvas(Mock(), SimpleNamespace(cell_css=(9, 18)))
        self.app.w, self.app.h = 1197, 738
        self.app.rev = 1

    def test_native_source_only_on_active_grid(self):
        app = self.app
        app.native = True
        app.size = SimpleNamespace(columns=133, lines=41)
        app.cell = (9, 18)
        plan = app.make_plan("", 0)
        app.bind_cells(plan)
        [main] = [v for v in plan["views"] if "cells" in v]
        self.assertEqual(main["cells"], "grid")
        # Cells take no clip, scroll group, alpha or world, and their placement
        # has their rectangle.
        self.assertEqual(set(main), {"id", "src", "cells", "hit"})
        self.assertTrue(all("cells" not in v for r in plan["routes"].values() for v in r["views"]))
        app.perform("select.host")
        placed = "".join(app.tty.write.call_args.args[0])
        self.assertIn("a=cells:s=grid", placed)
        self.assertIn(f"\033[{app.box[1] + 1};{app.box[0] + 1}H", placed)
        app.perform("back")
        self.assertNotIn("s=grid", app.tty.write.call_args.args[0])
        app.perform("map")
        self.assertIsNone(app.box)
        self.assertIn("a=del:s=grid", app.tty.write.call_args.args[0])
        app.perform("back")
        self.assertIn("a=cells:s=grid", app.tty.write.call_args.args[0])

    def test_grid_fits_its_pane_at_any_cell_size(self):
        app = self.app
        app.native = True
        for cell in [(9, 18), (8.4, 17.6), (10.666666, 21.333333), (6.5, 13.25)]:
            app.cell = cell
            app.size = SimpleNamespace(columns=int(1197 / cell[0]), lines=int(738 / cell[1]))
            plan = app.make_plan("", 0)
            [view] = [v for v in plan["views"] if v["id"] == "text-api-"]
            [pane] = [v["r"] for v in plan["views"] if v["id"] == "pod-api"]
            rect = view["r"]
            app.bind_cells(plan)
            x, y, w, h = app.box
            exact = [x * cell[0], y * cell[1], w * cell[0], h * cell[1]]
            for got, want in zip(rect, exact):
                self.assertAlmostEqual(got, want)
            self.assertGreaterEqual(exact[0], pane[0])
            self.assertLessEqual(exact[0] + exact[2], pane[0] + pane[2])
            self.assertLessEqual(y + h, app.size.lines)
            self.assertLessEqual(x + w, app.size.columns)

    def test_real_pty_keeps_size_and_identity(self):
        box = [2, 2, 56, 8]
        terminal = native.Shell(box)
        self.addCleanup(terminal.close)
        terminal.queue = b"stty size; echo $$\r"
        end = time.monotonic() + 3
        while time.monotonic() < end:
            if terminal.pump():
                text = terminal.paint(box)
                if str(terminal.pid) in text and "8 56" in text:
                    break
            time.sleep(0.02)
        else:
            self.fail("shell did not report its PID and terminal size")
        terminal.resize([2, 2, 64, 16])
        self.assertEqual(terminal.size, (16, 64))

    def test_preview_replaces_one_visit_and_pin_consumes_it(self):
        app = self.app
        app.perform("select.host")
        app.perform("select." + canvas.kids("api")[2])
        self.assertEqual(len(app.history), 2)
        app.perform("select.host")
        app.perform("pin")
        self.assertTrue(app.pinned)
        self.assertEqual(app.history, [canvas.Visit("api")])
        app.w = 480
        self.assertFalse(app.pinned)
        app.w = 1197
        self.assertTrue(app.pinned)
        app.perform("enter.host")
        app.perform("back")
        self.assertEqual(app.visit.key, "api")
        self.assertEqual(app.selected["api"], "host")

    def test_back_restores_camera_and_editor(self):
        app = self.app
        app.perform("draft.api.")
        app.key(b"abc")
        app.key(b"\x1b[D")
        app.key(b"X")
        app.perform("map")
        camera = (25, -930, 1.5)
        app.camera_changed({"rev": app.rev, "camera": camera})
        app.camera_changed({"rev": app.rev - 1, "camera": (0, 0, 1)})
        app.perform("enter.host")
        app.perform("back")
        self.assertEqual(app.visit.camera, camera)
        app.perform("back")
        self.assertEqual(app.focus, "api.")
        self.assertEqual(app.drafts[app.focus], "abXc")
        self.assertEqual(app.caret[app.focus], 3)

    def test_every_destination_has_unique_ids_and_bound_sources(self):
        app = self.app
        for width, height in [(390, 844), (1197, 738), (760, 960)]:
            app.w, app.h = width, height
            app.pref["pin"] = True
            for visit in [canvas.Visit("api"), canvas.Visit("api", camera=app.camera("api"))]:
                app.history[0] = visit
                plan = app.make_plan("", 300)
                for pose in [plan, *plan["routes"].values()]:
                    ids = set()
                    for view in pose["views"]:
                        self.assertNotIn(view["id"], ids)
                        ids.add(view["id"])
                        if view["src"]:
                            self.assertIn(view["src"], app.sources)
                if visit.camera:

                    def frame(pose):
                        return next(v["src"] for v in pose["views"] if v["id"] == "text-api-")

                    self.assertEqual(frame(plan), frame(plan["routes"]["enter.api"]))


if __name__ == "__main__":
    unittest.main()
