D=$(git diff --cached)
echo "CHECK staged has the added line 2: $(echo "$D" | grep -c '^+# Inventory helpers.$') (want 1)"
echo "CHECK staged has the restock deletion: $(echo "$D" | grep -c '^-def restock') (want 1)"
echo "CHECK staged lacks the round() change (unstaged again): $(echo "$D" | grep -c 'round(') (want 0)"
echo "CHECK work tree still has round(): $(grep -c 'round(' app.py) (want 1)"
echo "CHECK HEAD untouched: $(git rev-list --count HEAD) (want 1)"
