echo "CHECK diff of settings.json (before -> after the minimap toggle):"
diff "$OUT/settings.before.json" "$OUT/cfg/settings.json" | sed 's/^/CHECK   /'
grep -q '// Comments and trailing commas are fine.' "$OUT/cfg/settings.json" && echo "CHECK comment kept: yes" || echo "CHECK comment kept: NO"
grep -q 'zzz_future_setting' "$OUT/cfg/settings.json" && echo "CHECK unknown key kept: yes" || echo "CHECK unknown key kept: NO"
grep -q '"font_size": "big"' "$OUT/cfg/settings.json" && echo "CHECK untouched wrong value left alone: yes" || echo "CHECK untouched wrong value left alone: NO"
