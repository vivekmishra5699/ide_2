class SquareGrid:
    def __init__(self, n):
        self.n = n


def square_cells(g: SquareGrid) -> int:
    return g.n * g.n
