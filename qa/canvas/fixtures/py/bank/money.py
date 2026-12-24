"""Money helpers."""


def format_money(cents: int, currency: str = "EUR") -> str:
    """Cents as a human amount: 1234 -> '12.34 EUR'."""
    sign = "-" if cents < 0 else ""
    cents = abs(cents)
    return f"{sign}{cents // 100}.{cents % 100:02d} {currency}"


def parse_money(text: str) -> int:
    """The inverse of format_money (without the currency)."""
    whole, _, frac = text.strip().partition(".")
    return int(whole) * 100 + int((frac + "00")[:2])
