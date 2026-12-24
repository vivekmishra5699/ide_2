"""Prints each customer's invoice subtotal."""
from dataclasses import dataclass, field


@dataclass
class Line:
    sku: str
    unit: float
    qty: int
    discount: float = 0.0

    def total(self):
        return round(self.unit * self.qty * (1 - self.discount), 2)


@dataclass
class Invoice:
    customer: str
    lines: list = field(default_factory=list)

    def clone(self, customer):
        return Invoice(customer, list(self.lines))

    def subtotal(self):
        return round(sum(line.total() for line in self.lines), 2)


STANDARD = Invoice("standard", [Line("A-100", 12.0, 2), Line("B-200", 15.0, 2)])
PROMOS = {"alice": {"A-100": 0.10, "B-200": 0.10}, "bob": {}, "carol": {"B-200": 0.5}}


def apply_promos(inv):
    for line in inv.lines:
        rate = PROMOS.get(inv.customer, {}).get(line.sku)
        if rate:
            line.discount = rate
    return inv


def invoice_for(customer):
    return apply_promos(STANDARD.clone(customer))


def main():
    for customer in ["alice", "bob", "carol"]:
        inv = invoice_for(customer)
        print(f"{customer}: subtotal {inv.subtotal():.2f}")


if __name__ == "__main__":
    main()
