# Hand edits while the app runs: a good edit, then a syntax error, then the fix.
F="$OUT/cfg/settings.json"
sleep 5
sed -i '' 's/"tab_width": 5/"tab_width": 6/' "$F"
echo "t+5s: tab_width 5 -> 6"
sleep 5
sed -i '' 's/"minimap": false,/"minimap": false/' "$F"
cp "$F" "$OUT/settings.broken.json"
echo "t+10s: removed the comma after \"minimap\": false (line $(grep -n '"minimap"' "$F" | cut -d: -f1))"
sleep 10
if cmp -s "$F" "$OUT/settings.broken.json"; then echo "t+20s: broken file untouched by the app: yes"; else echo "t+20s: broken file untouched by the app: NO"; diff "$OUT/settings.broken.json" "$F"; fi
sed -i '' 's/"minimap": false$/"minimap": false,/' "$F"
sed -i '' 's/"tab_width": 6/"tab_width": 8/' "$F"
echo "t+20s: fixed the comma, tab_width 6 -> 8"
