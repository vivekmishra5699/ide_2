# A commit template, and the initial commit already pushed.
printf 'docs: \n\n# Why is this change needed?\n' > "$OUT/template.txt"
git config commit.template "$OUT/template.txt"
git push -q -u origin main 2>/dev/null
