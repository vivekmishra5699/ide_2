"""A small inventory tool: load items, price them, print a report."""

import json
from dataclasses import dataclass


@dataclass
class Item:
    name: str
    price: float
    qty: int

    def total(self) -> float:
        return self.price * self.qty


def load(path):
    with open(path) as f:
        rows = json.load(f)
    return [Item(**r) for r in rows]


def apply_discount(items, pct):
    for it in items:
        it.price = round(it.price * (1 - pct / 100), 2)
    return items


def cheapest(items):
    return min(items, key=lambda it: it.price)


def most_valuable(items):
    return max(items, key=lambda it: it.total())


def report(items):
    lines = []
    for it in items:
        lines.append(f"{it.name:<12} {it.qty:>4} x {it.price:>8.2f} = {it.total():>9.2f}")
    grand = sum(it.total() for it in items)
    lines.append(f"{'TOTAL':<12} {'':>4}   {'':>8}   {grand:>9.2f}")
    return "\n".join(lines)


def main():
    items = load("items.json")
    items = apply_discount(items, 10)
    print(report(items))
    print("cheapest:", cheapest(items).name)
    print("most valuable:", most_valuable(items).name)


if __name__ == "__main__":
    main()
