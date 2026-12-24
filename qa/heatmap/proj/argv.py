import sys, time
end = time.perf_counter() + 0.6
x = 0
while time.perf_counter() < end:
    x += 1
print("PYARGV", sys.argv[1:])
