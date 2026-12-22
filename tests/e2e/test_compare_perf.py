import unittest

from compare_perf import binary_size_limit, parse, regressions


def sample(rate, rss):
    return {"upload": rate, "download": {10: (rate, rss)}}


class PerfGuard(unittest.TestCase):
    def test_size_allowance_is_limited_to_pr_and_base(self):
        base = "0bc4775ecc54e77dc5edd2e892d7e3c55cae851e"
        old = 7_779_400
        normal = old + old * 0.01
        self.assertEqual(binary_size_limit(old, "90", base), 8_020_000)
        self.assertEqual(binary_size_limit(old, "91", base), normal)
        self.assertEqual(binary_size_limit(old, "90", "different"), normal)
        self.assertEqual(binary_size_limit(old), normal)
        self.assertEqual(binary_size_limit(1_000_000), 1_065_536)

    def test_parser(self):
        actual = parse("parallel-upload 3 workers 100.0 MiB/s\n"
                       "download-bench clients=10 200.0 MiB/s VmHWM:\t 10000 kB samples=[200]\n", [10])
        self.assertEqual(actual, {"upload": 100, "download": {10: (200, 10000)}})

    def test_missing_data_fails_closed(self):
        with self.assertRaises(ValueError):
            parse("parallel-upload 3 workers 100.0 MiB/s", [10])

    def test_one_slow_sample_is_not_a_regression(self):
        self.assertEqual(regressions([sample(100, 20000)] * 3,
                                    [sample(60, 40000), sample(99, 20000), sample(101, 20000)],
                                    [10]), [])

    def test_persistent_regression(self):
        found = regressions([sample(100, 20000)] * 3, [sample(70, 30000)] * 3, [10])
        self.assertEqual(len(found), 3)


if __name__ == "__main__":
    unittest.main()
