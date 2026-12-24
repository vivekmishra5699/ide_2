# Three more commits by different people on app.py, one with a body.
python3 - <<'PY'
s = open("app.py").read().replace("def load(path):", "def load_items(path):").replace('load("items.json")', 'load_items("items.json")')
open("app.py", "w").write(s)
PY
GIT_AUTHOR_NAME="Ada Lovelace" GIT_AUTHOR_EMAIL="ada@example.com" GIT_AUTHOR_DATE="2026-11-20T10:30:00+01:00" git commit -qam "Rename load to load_items

The old name clashed with json.load in reviews; every caller is updated."
python3 - <<'PY'
s = open("app.py").read().replace("    return min(items, key=lambda it: it.price)", "    return min(items, key=lambda it: (it.price, it.name))")
open("app.py", "w").write(s)
PY
GIT_AUTHOR_NAME="Grace Hopper" GIT_AUTHOR_EMAIL="grace@example.com" GIT_AUTHOR_DATE="2026-11-28T16:05:00-05:00" git commit -qam "Break price ties by name"
printf '\n# local tweak\n' >> app.py
