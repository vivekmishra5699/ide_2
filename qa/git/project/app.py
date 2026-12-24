"""A small inventory service used by the git QA scripts."""

import json
from dataclasses import dataclass


@dataclass
class Item:
    name: str
    price: float
    qty: int

    def total(self) -> float:
        return self.price * self.qty


def load(path: str) -> list[Item]:
    with open(path) as f:
        rows = json.load(f)
    return [Item(**r) for r in rows]


def cheapest(items: list[Item]) -> Item | None:
    if not items:
        return None
    return min(items, key=lambda i: i.price)


def report(items: list[Item]) -> str:
    lines = []
    for item in items:
        lines.append(f"{item.name}: {item.qty} x {item.price:.2f}")
    lines.append(f"total: {sum(i.total() for i in items):.2f}")
    return "\n".join(lines)


def restock(items: list[Item], amount: int) -> None:
    for item in items:
        item.qty += amount


def main() -> None:
    items = load("items.json")
    restock(items, 1)
    print(report(items))


if __name__ == "__main__":
    main()
