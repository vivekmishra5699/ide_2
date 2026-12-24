def lookup(table, key):
    return table[key]


def report(names):
    ages = {"ann": 31, "ben": 27}
    out = []
    for n in names:
        out.append(f"{n} is {lookup(ages, n)}")
    return out


print("starting")
print(report(["ann", "ben", "cid"]))
