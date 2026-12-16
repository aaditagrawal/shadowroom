"""A scene drawn for key dispatch can reach the screen without a second render."""

import importlib.util
import json
import tempfile
import unittest
from pathlib import Path


def load(name):
    path = Path(__file__).resolve().parents[1] / f"{name}.py"
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


driver = load("native-responsiveness")
window = load("native-window-latency")
summary = load("summarize-responsiveness")
MS = 1_000_000


def draw(start, presented):
    return {
        "k": "frame",
        "view": "loupe",
        "overlay": "none",
        "textures": 1,
        "photo": "full",
        "render_start": start * MS,
        "render_end": (start + 1) * MS,
        "prepainted": (start + 2) * MS,
        "painted": (start + 3) * MS,
        "present": (start + 4) * MS,
        "presented": presented,
    }


def measure(keys, frames):
    events = []
    inputs = []
    for start in keys:
        inputs.append(
            {
                "scenario": "zoom",
                "label": "Z",
                "kind": "key",
                "expect": "z",
                "sent": start * MS,
            }
        )
        events.extend(
            [
                {"k": "input", "kind": "key", "detail": "z", "t": (start + 1) * MS},
                {"k": "handled", "t": (start + 2) * MS},
            ]
        )
    with tempfile.TemporaryDirectory() as tmp:
        trace = Path(tmp) / "trace.jsonl"
        trace.write_text("".join(json.dumps(row) + "\n" for row in events + frames))
        return driver.analyse(inputs, [], trace, [23 * MS, 925 * MS], 60)


class InputLatency(unittest.TestCase):
    def test_key_release_draw_before_an_unrelated_repaint(self):
        result = measure([0], [draw(12, False), draw(914, True)])
        (row,) = result["samples"]
        self.assertEqual(row["input_to_paint_ms"], 15)
        self.assertTrue(row["dispatch_first"])
        self.assertNotIn("input_to_present_ms", row)
        self.assertNotIn("input_to_sharp_ms", row)
        self.assertNotIn("input_to_damage_ms", row)
        table = result["scenarios"]["zoom"]
        self.assertEqual(table["inputs_without_new_frame"], 0)
        self.assertEqual(table["inputs_drawn_for_dispatch_first"], 1)
        self.assertEqual(table["inputs_presented_after_two_intervals"], 0)

    def test_ordinary_submission_and_unobserved_presentation_pool_separately(self):
        result = measure([0, 300], [draw(15, True), draw(312, False)])
        row, last = result["samples"]
        self.assertEqual(row["input_to_paint_ms"], 18)
        self.assertEqual(row["input_to_present_ms"], 19)
        self.assertEqual(row["input_to_damage_ms"], 23)
        self.assertTrue(last["dispatch_first"])
        table = summary.pool([result])[0]["zoom"]
        self.assertEqual(table["input_to_paint_ms"]["n"], 2)
        self.assertEqual(table["input_to_present_ms"]["n"], 1)
        self.assertEqual(table["inputs_drawn_for_dispatch_first"], 1)
        columns = summary.portable_run(result)["samples"]["zoom"]
        self.assertEqual(columns["input_to_paint_ms"], [18, 15])
        self.assertEqual(columns["input_to_present_ms"], [19, None])

    def test_each_key_uses_only_draws_in_its_own_interval(self):
        result = measure([10, 30], [draw(5, False), draw(43, False), draw(39, False)])
        a, b = result["samples"]
        self.assertTrue(a["no_frame"])
        self.assertEqual(b["input_to_paint_ms"], 12)
        self.assertEqual(result["scenarios"]["zoom"]["inputs_without_new_frame"], 1)


class PixelLatency(unittest.TestCase):
    def test_varied_intervals_preserve_spacing_for_both_zoom_directions(self):
        for scenario, count, gap in (
            ("zoom", 24, 410),
            ("loupe", 36, 290),
            ("grid", 24, 290),
        ):
            fixed = [window.tap_gap_ms(scenario, i, False) for i in range(count)]
            varied = [window.tap_gap_ms(scenario, i, True) for i in range(count)]
            self.assertEqual(set(fixed), {gap})
            self.assertGreater(len(set(varied)), 1)
            for offset in (0, 1):
                self.assertEqual(sum(varied[offset::2]), sum(fixed[offset::2]))

    def check_sample(self, frames, changed=19, key="right"):
        event = {"k": "input", "kind": "key", "detail": key, "t": 5 * MS}
        handled = {"k": "handled", "t": 6 * MS}
        row = {"sent": 0, "key": "right", "changed_ms": changed}
        with tempfile.TemporaryDirectory() as tmp:
            trace = Path(tmp) / "trace.jsonl"
            trace.write_text(
                "".join(json.dumps(r) + "\n" for r in [event, handled, *frames])
            )
            window.check_paints(trace, [row])
        return row

    def test_draw_started_before_input_does_not_belong_to_key(self):
        after = draw(7, True)
        after["cpu_ns"] = 2 * MS
        row = self.check_sample([draw(1, False), after])
        self.assertFalse(row["dispatch"])
        self.assertEqual(row["paint_ms"], 10)
        self.assertEqual(row["draw_cpu_ms"], 2)
        self.assertEqual(row["delivery_ms"], 5)
        self.assertEqual(row["handler_ms"], 1)
        self.assertEqual(row["wait_for_draw_ms"], 1)
        self.assertEqual(row["render_ms"], 3)

    def test_pixels_before_next_submission_can_follow_a_dispatch_draw(self):
        row = self.check_sample([draw(6, False), draw(50, True)])
        self.assertTrue(row["dispatch"])
        self.assertEqual(row["paint_ms"], 9)

    def test_unrelated_pixel_change_is_rejected(self):
        with self.assertRaisesRegex(AssertionError, "unexpected key"):
            self.check_sample([draw(6, True)], key="left")
        with self.assertRaisesRegex(AssertionError, "corresponding paint"):
            self.check_sample([draw(6, True)], changed=8)
        with self.assertRaisesRegex(AssertionError, "corresponding paint"):
            self.check_sample([])
