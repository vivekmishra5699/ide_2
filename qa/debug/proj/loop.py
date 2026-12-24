import os
import sys


def tally(items):
    total = 0
    for i, n in enumerate(items):
        total += n
        print(f"step {i}")
    return total


class Box:
    def __init__(self, v):
        self.v = v
        self.items = [1, 2, 3]


def main():
    data = [3, 5, 7, 9, 11]
    box = Box(42)
    t = tally(data)
    print("total", t, box.v)
    print("args", sys.argv[1:], "greeting", os.environ.get("GREETING"), "fromfile", os.environ.get("FROM_ENVFILE"))
    return t


if __name__ == "__main__":
    main()
