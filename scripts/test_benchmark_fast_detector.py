import unittest

from benchmark_fast_detector import score


class TestFastDetectorScore(unittest.TestCase):
    def test_repeated_utf8_values_and_partial_replacement(self):
        source = "🧾 Жук 917 Жук 918 public"
        contents = source.encode()
        first = contents.index("Жук".encode())
        second = contents.rindex("Жук".encode())
        first_digit = contents.index(b"917")
        replacements = [
            {"start": first, "end": first + len("Жук".encode()), "original": "Жук"},
            {"start": second, "end": second + len("Ж".encode()), "original": "Ж"},
            {"start": first_digit, "end": first_digit + 3, "original": "917"},
        ]
        private, public = score(source, {"Жук": "PROJ", "917": "ID", "918": "ID"},
                                ["public"], {"replacements": replacements})
        self.assertEqual(private["PROJ"], {"full": 1, "partial": 1})
        self.assertEqual(private["ID"], {"full": 1, "none": 1})
        self.assertEqual(public, {"untouched": 1})


if __name__ == "__main__":
    unittest.main()
