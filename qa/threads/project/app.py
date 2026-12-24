"""A tiny shop for the threads QA scripts."""


def total(prices):
    return sum(prices)


def checkout(cart):
    if not cart:
        raise ValueError("the cart is empty")
    return total(cart)
