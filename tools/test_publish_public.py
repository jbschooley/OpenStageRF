"""Self-test for tools/publish_public.py's generic patterns (python3 tools/test_publish_public.py)."""
import importlib.util, os, re, unittest

spec = importlib.util.spec_from_file_location(
    "publish_public", os.path.join(os.path.dirname(__file__), "publish_public.py"))
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
PAT = re.compile("|".join(m.PATTERNS), re.IGNORECASE)


class Patterns(unittest.TestCase):
    def test_caught(self):
        for t in ["US 9,876,543", "US Pat. No. 1,234,567", "7,654,321 B2", "US 2099/0000001",
                  "99/123,456", "(PATENT_RULES 9.99)", "needs counsel", "a design-around"]:
            self.assertRegex(t, PAT)

    def test_plain_numbers_pass(self):
        for t in ["1,034,724 B", "999,985-1,000,017 b/s", "8,000,000 checks"]:
            self.assertIsNone(PAT.search(t), t)


if __name__ == "__main__":
    unittest.main()
