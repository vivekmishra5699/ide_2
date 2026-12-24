"""Three functions whose share of the run is known by construction:
ten() burns 10% of the time, thirty() 30%, sixty() 60%."""
import time


def burn(ms):
    end = time.perf_counter() + ms / 1000
    x = 0.0
    while time.perf_counter() < end:
        x += (x + 1) ** 0.5
    return x


def ten():
    return burn(30)


def thirty():
    return burn(90)


def sixty():
    return burn(180)


for _ in range(10):
    ten()
    thirty()
    sixty()
print("done")
