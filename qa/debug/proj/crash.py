def lookup(table, key):
    return table[key]


def main():
    try:
        lookup({}, "caught")
    except KeyError:
        pass
    print("survived the caught one")
    lookup({"a": 1}, "missing")


main()
