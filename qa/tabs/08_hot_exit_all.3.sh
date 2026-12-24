# Phase 3 reads what phase 2 saved: crlf.conf must still end lines in CRLF.
n=$(tr -cd '\r' < "$T/proj/crlf.conf" | wc -c | tr -d ' ')
printf 'crlf-count %s\n' "$n" > "$T/proj/crlfcheck.conf"
