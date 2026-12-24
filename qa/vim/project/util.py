import os


class Greeter:
    def __init__(self, name):
        self.name = name

    @staticmethod
    def shout(text, times=2):
        return text.upper() * times


def helper(a, b, c):
    total = a + b + c
    return total


print(helper(1, 2, 3), os.sep)
