"""Inline assistant and per-hunk review fixture."""
import os


def total(items):
    s = 0
    for x in items:
        s += x
    return s


def average(items):
    if not items:
        return 0
    return total(items) / len(items)


def report(items):
    print("total", total(items))
    print("average", average(items))


if __name__ == "__main__":
    report([1, 2, 3])
