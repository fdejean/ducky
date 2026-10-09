import unittest
import xml.etree.ElementTree as ET

from coverage_badge import render


def report(total, covered):
    return {"data": [{"totals": {"lines": {"count": total, "covered": covered}}}]}


class BadgeTests(unittest.TestCase):
    def test_badge_uses_measured_counts(self):
        svg, summary = render(report(125, 100))
        self.assertEqual(ET.fromstring(svg).attrib["aria-label"], "line coverage: 80.0%")
        self.assertIn("100/125", summary)

    def test_zero_covered_is_valid(self):
        self.assertIn("0.0%", render(report(100, 0))[0])

    def test_empty_or_invalid_counts_are_rejected(self):
        for total, covered in [(0, 0), (100, -1), (100, 101)]:
            with self.subTest(total=total, covered=covered), self.assertRaises(ValueError):
                render(report(total, covered))

    def test_missing_coverage_is_rejected(self):
        with self.assertRaises((KeyError, IndexError)):
            render({"data": []})
