"""Tests for rust_reader.py. Run with `python3 -m unittest discover -s bench`."""

import unittest

import rust_reader as reader


class Tokens(unittest.TestCase):
    def test_tokens(self):
        for code, wanted in [
            ("a/*/* b */*/+c // d\n- e", ["a", "+", "c", "-", "e"]),
            (r"""r#"a"b"# b"\"" 'a' '\'' 'a b'c'""", ['r#"a"b"#', r'b"\""', "'a'", r"'\''", "'a", "b'c'"]),
            ("0..=1.5e-3 a.0.1 1.max(2)", ["0", "..=", "1.5e-3", "a", ".", "0.1", "1", ".", "max", "(", "2", ")"]),
            ("a<<=b>>c::<d>", ["a", "<<=", "b", ">>", "c", "::", "<", "d", ">"]),
            ("r#type br\"a\\\"", ["r#type", 'br"a\\"']),
        ]:
            self.assertEqual([each.text for each in reader.tokens(code)], wanted)


if __name__ == "__main__":
    unittest.main()
