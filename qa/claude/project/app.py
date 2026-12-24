"""A tiny app the Claude panel tests edit."""
from util import greet


def main() -> None:
    print(greet("world"))
    print(undefined_name)


if __name__ == "__main__":
    main()
