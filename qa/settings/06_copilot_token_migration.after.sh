[ -e "$OUT/cfg/copilot-auth.json" ] && echo "CHECK legacy copilot-auth.json: still there (bad)" || echo "CHECK legacy copilot-auth.json: deleted"
ls -l "$OUT/cfg/secrets.json" 2>/dev/null | awk '{print "CHECK secrets.json mode: " $1}'
grep -q qa-user "$OUT/cfg/secrets.json" 2>/dev/null && echo "CHECK secrets.json holds the sign-in: yes" || echo "CHECK secrets.json holds the sign-in: NO"
