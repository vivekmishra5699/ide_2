"""Animals for the outline QA."""
import math

MAX_LEGS = 4
registry = {}


class Animal:
    legs = 4

    def __init__(self, name):
        self.name = name

    def speak(self) -> str:
        return "..."

    @property
    def label(self) -> str:
        def shout(text):
            return text.upper()

        return shout(self.name)


class Dog(Animal):
    def speak(self) -> str:
        return "woof"

    def fetch(self, thing, times=1):
        return [thing] * times


def area(r: float) -> float:
    return math.pi * r * r


def main():
    d = Dog("rex")
    print(d.speak(), area(2))


if __name__ == "__main__":
    main()
