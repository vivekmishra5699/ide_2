"""Runs until stopped with Ctrl+C."""
import time


def spin():
    x = 0
    for i in range(200_000):
        x += i % 3
    return x


def rest():
    time.sleep(0.01)


while True:
    spin()
    rest()
