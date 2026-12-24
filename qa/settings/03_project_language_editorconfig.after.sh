# Saves follow the per-file settings: app.py trims (.editorconfig [*.py],
# added live), the Makefile keeps trailing spaces (project: trim off).
tail -c 12 "$OUT/proj/app.py" | od -c | head -2 | sed 's/^/CHECK app.py tail: /'
tail -c 6 "$OUT/proj/Makefile" | od -c | head -1 | sed 's/^/CHECK Makefile tail: /'
grep -q trim_trailing_whitespace "$OUT/cfg/settings.json" && echo "CHECK user settings.json got the project's trim value: YES (bad)" || echo "CHECK user settings.json untouched by the click on a project value: yes"
