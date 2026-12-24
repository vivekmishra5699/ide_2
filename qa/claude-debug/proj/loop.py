import time

count = 0
while True:
    count += 1
    if count % 100 == 0:
        print("tick", count, flush=True)
    time.sleep(0.01)
