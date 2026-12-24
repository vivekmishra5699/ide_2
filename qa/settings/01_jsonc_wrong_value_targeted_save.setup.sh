# A wrong value for one key (font_size) next to good ones.
sed -i '' 's/"tab_width": 5,/"tab_width": 5,\
  "font_size": "big",/' "$OUT/cfg/settings.json"
cp "$OUT/cfg/settings.json" "$OUT/settings.before.json"
