printf 'CHECK hot.txt after restore + save: '; od -c "$OUT/proj/crlf/hot.txt" | sed 's/^[0-7]* *//' | tr -s ' ' | tr '\n' ' '; echo
printf 'CHECK lf.txt (changed to CRLF, not saved, restored, saved): '; od -c "$OUT/proj/lf.txt" | sed 's/^[0-7]* *//' | tr -s ' ' | tr '\n' ' '; echo
