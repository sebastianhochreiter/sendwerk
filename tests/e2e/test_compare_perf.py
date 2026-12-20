import unittest

from compare_perf import parse, regressions


def sample(rate, rss):
    return {"upload": rate, "download": {10: (rate, rss)}}


class PerfGuard(unittest.TestCase):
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
