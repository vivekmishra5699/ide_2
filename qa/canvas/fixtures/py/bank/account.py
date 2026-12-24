from dataclasses import dataclass, field

from bank.money import format_money


@dataclass
class Account:
    owner: str
    balance: int = 0
    history: list[int] = field(default_factory=list)

    def deposit(self, cents: int) -> None:
        if cents <= 0:
            raise ValueError("deposit must be positive")
        self.balance += cents
        self.history.append(cents)

    def withdraw(self, cents: int) -> None:
        if cents > self.balance:
            raise ValueError("insufficient funds")
        self.balance -= cents
        self.history.append(-cents)

    def statement(self) -> str:
        lines = [f"{self.owner}"]
        for amount in self.history:
            lines.append(f"  {format_money(amount)}")
        lines.append(f"= {format_money(self.balance)}")
        return "\n".join(lines)
