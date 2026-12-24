"""A program over two files: most of the time goes in work.py."""
import json

import work


def report(rows):
    return json.dumps(rows)


def main():
    rows = work.crunch(1_000_000)
    text = report(rows)
    print("rows", len(rows), "bytes", len(text))


main()
