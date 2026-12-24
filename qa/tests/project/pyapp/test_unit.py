import unittest

from calc import add, divide


class TestCalc(unittest.TestCase):
    def test_add(self):
        total = add(2, 3)
        self.assertEqual(total, 5)

    def test_divide(self):
        self.assertEqual(divide(9, 3), 3)

    def test_broken(self):
        self.assertEqual(add(1, 1), 3, "one plus one")

    @unittest.skip("not yet")
    def test_later(self):
        pass


if __name__ == "__main__":
    unittest.main()
