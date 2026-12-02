#!/usr/bin/env python3
"""S-version compatibility, especially PLC v7 versus Pico I2S read-back v5/6."""
import struct
import unittest

import pack_stats


def line(version, size=21, word18=0, word19=0):
    words = [0] * size
    words[0], words[1] = 0x53540000 + version, 12000
    if size > 18:
        words[18] = word18
    if size > 19:
        words[19] = word19
    return "S[" + ", ".join(str(b) for b in struct.pack(f"<{size}I", *words)) + "]"


class Compatibility(unittest.TestCase):
    def test_old_versions_do_not_claim_zero_plc(self):
        for version, size in [(1, 16), (2, 16), (3, 16), (4, 18), (5, 20), (6, 21)]:
            with self.subTest(version=version):
                r, = pack_stats.records([line(version, size)])
                self.assertIsNone(r["plc_loss_onsets"])
                self.assertIsNone(r["plc_lost_blocks"])

    def test_old_i2s_readback_still_decodes(self):
        for version, size in [(5, 20), (6, 21)]:
            r, = pack_stats.records([line(version, size, (12 << 16) | 34, (56 << 16) | 78)])
            self.assertEqual((r["out_spikes_l"], r["out_spikes_r"], r["out_slips"], r["out_words"]), (12, 34, 56, 7800))
            self.assertIsNone(r["plc_lost_blocks"])

    def test_v7_counters_are_not_packed_i2s_fields(self):
        r, = pack_stats.records([line(7, word18=70000, word19=90000)])
        self.assertEqual((r["plc_loss_onsets"], r["plc_lost_blocks"]), (70000, 90000))
        self.assertEqual((r["out_spikes_l"], r["out_spikes_r"], r["out_slips"], r["out_words"]), (0, 0, 0, 0))

    def test_v7_short_and_unknown_versions_rejected(self):
        for size in (16, 18, 20):
            self.assertEqual(list(pack_stats.records([line(7, size)])), [])
        self.assertEqual(list(pack_stats.records([line(8)])), [])


if __name__ == "__main__":
    unittest.main()
