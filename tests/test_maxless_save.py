"""Synthetic timing cases for the two-controller save diagnostic."""

import unittest

from tools.maxless_save_cases import progress, responsive


class SaveTimingTests(unittest.TestCase):
    def test_unchanged_ticks_are_not_progress(self):
        timing = dict(sent=0.0, releasing=4.2, answered=4.3)
        stuck = [(i / 10, 42) for i in range(45)]
        self.assertFalse(responsive(progress(timing, stuck)))

    def test_fast_replies_at_one_end_cannot_hide_a_stall(self):
        for unlock, answer in [(2.6, 3.1), (6.2, 5.3)]:
            timing = dict(sent=0.0, releasing=unlock, answered=answer)
            end = min(unlock, answer)
            cases = {
                "end": [(0.3, 5), (0.4, 7), (end + 0.1, 99)],
                "beginning": [(end - 0.4, 10), (end - 0.1, 12)],
                "middle": [(0.3, 3), (end - 0.2, 17)],
                "frozen": [(i / 10, 5) for i in range(1, 60)],
            }
            for where, observed in cases.items():
                with self.subTest(where=where, answer=answer):
                    self.assertFalse(responsive(progress(timing, observed)))
            observed = [(i / 10, i) for i in range(1, 60)]
            self.assertTrue(responsive(progress(timing, observed)))


if __name__ == "__main__":
    unittest.main()
