import unittest
from metrics import summarize, passes

class MetricsTest(unittest.TestCase):
    def test_warm_only(self):
        rows = [(0, 999)] + [(i, i) for i in range(1, 22)]
        self.assertEqual(summarize(rows), (21, 11, 20))
        with self.assertRaises(ValueError):
            summarize(rows[:-1])

    def test_strict_limits(self):
        # Method ms, file regression fraction, resolved precision
        self.assertTrue(passes(249, .09, .96))
        for args in [(250, .09, .96), (249, .10, .96), (249, .09, .95)]:
            self.assertFalse(passes(*args))

    def test_reject_invalid_samples(self):
        valid = [(i, float(i)) for i in range(1, 22)]
        for extra in [(1, 1), (22, float("nan")), (22, float("inf")), (22, -1), (-1, 1), (22, None)]:
            with self.assertRaises(ValueError):
                summarize(valid + [extra])

    def test_precision_needs_a_denominator(self):
        for precision in (None, float("nan"), float("inf"), 1.01):
            self.assertFalse(passes(1, 0, precision))
        self.assertFalse(passes(-1, 0, 1))
        self.assertFalse(passes(1, None, 1))
        self.assertTrue(passes(1, -.3, 1))

    def test_even_length_and_rank(self):
        self.assertEqual(summarize((i, 23-i) for i in range(1, 23)), (22, 11.5, 21))
