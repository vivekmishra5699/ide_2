"""The hot code of multi/main.py."""


def score(i):
    s = 0
    for k in range(60):
        s += (i * k) % 7
    return s


def crunch(n):
    rows = []
    for i in range(n):
        rows.append({"i": i, "score": score(i)})
    return rows
