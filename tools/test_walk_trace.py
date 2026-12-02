#!/usr/bin/env python3
"""The Teensy pack's saved walk trace with its WSY words (2026-11-06 layout)."""
import contextlib
import io
import os
import struct
import sys
import tempfile
import unittest

import walk_trace


def rec(kind, boots, nxt, first, words):
    b = struct.pack(f"<3I{len(words)}I", boots, nxt, first, *words)
    return f"INFO {kind}[" + ", ".join(str(x) for x in b) + "]"


W = (1 << 31) | 120 | (5 << 8) | (2 << 26)            # -80 dBm, 5 concealed, 2 reconfirms
X = (1 << 31) | 121 | (122 << 8) | (7 << 16)           # A -79, B -78, 7 from B
Y = 1000 | (40 << 12) | (255 << 24)                    # 1000 silent, 40 PLC, 255+ gated
QUIET = (1 << 31) | 125


class SavedTrace(unittest.TestCase):
    def run_tool(self, lines, *args):
        with tempfile.NamedTemporaryFile("w", suffix=".log", delete=False) as f:
            f.write("\n".join(lines) + "\n")
        try:
            out = io.StringIO()
            argv, sys.argv = sys.argv, ["walk_trace.py", f.name, *args]
            try:
                with contextlib.redirect_stdout(out):
                    walk_trace.main()
            finally:
                sys.argv = argv
            return out.getvalue()
        finally:
            os.unlink(f.name)

    def test_fields(self):
        self.assertEqual(walk_trace.y_fields(Y), {"silent": 1000, "plc": 40, "gated": 255})
        self.assertEqual(walk_trace.fields(W, True)["reconfirms"], 2)
        self.assertEqual(walk_trace.fields(W, False)["reconfirms"], 0, "old layouts never set bits 26..30")

    def test_csv_rows(self):
        lines = [rec("WS", 3, 102, 100, [QUIET, W]), rec("WSX", 3, 102, 100, [X, X]), rec("WSY", 3, 102, 100, [0, Y])]
        out = self.run_tool(lines, "--all", "--csv").splitlines()
        i = out.index("trace_s,s_ago,rssi,rssi_a,rssi_b,from_b,concealed,unlocks,silent,plc,gated,reconfirms,boot")
        self.assertEqual(out[i + 1:], ["100,1,-75,-79,-78,7,0,0,0,0,0,0,0", "101,0,-80,-79,-78,7,5,0,1000,40,255,2,0"])

    def test_events_table(self):
        lines = [rec("WS", 3, 102, 100, [QUIET, W]), rec("WSX", 3, 102, 100, [X, X]), rec("WSY", 3, 102, 100, [0, Y])]
        out = self.run_tool(lines)
        self.assertIn("silent blocks (decoded, <= -90 dBFS) 1000", out)
        self.assertIn("reconfirm mutes 2", out)
        self.assertIn("0:00:01       0    -80    -79    -78      7      5    0   1000     40    255    2 <<", out)


if __name__ == "__main__":
    unittest.main()
