"""Prices and carts."""

TAX = 0.2


def price(item):
    return item["price"]


def with_tax(amount):
    return amount * (1 + TAX)


def cart_total(cart):
    return sum(price(i) for i in cart)
