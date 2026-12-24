from bank.account import Account
from bank.money import parse_money


def main() -> None:
    acct = Account("Ada")
    acct.deposit(parse_money("120.50"))
    acct.withdraw(parse_money("20"))
    print(acct.statement())


if __name__ == "__main__":
    main()
