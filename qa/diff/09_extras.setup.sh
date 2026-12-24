# main()'s body reindented from four spaces to two (whitespace only) and
# one real change; two similar config files to compare from the explorer.
python3 - <<'PY'
s = open("app.py").read()
a = s.index("def main():\n")
b = s.index('\n\nif __name__')
body = s[a:b].replace("\n    ", "\n  ")
s = s[:a] + body + s[b:]
s = s.replace("apply_discount(items, 10)", "apply_discount(items, 15)")
open("app.py", "w").write(s)
PY
printf '{\n  "host": "localhost",\n  "port": 8080,\n  "debug": true,\n  "workers": 2\n}\n' > config.dev.json
printf '{\n  "host": "example.com",\n  "port": 443,\n  "debug": false,\n  "workers": 2\n}\n' > config.prod.json
git add config.*.json && git commit -qm "Configs"
