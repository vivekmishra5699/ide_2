has() { git show "HEAD:$1" | grep -q "$2" && echo yes || echo no; }
echo "CHECK commits: $(git rev-list --count HEAD) (want 3)"
echo "CHECK util edit in HEAD: $(has src/util.js 'edited util') (want yes)"
echo "CHECK two edit in HEAD: $(has src/two.js 'edited two') (want yes)"
echo "CHECK two formatted in HEAD: $(has src/two.js 'return a + b') (want yes)"
echo "CHECK status: [$(git status --porcelain | tr '\n' ' ')] (want empty)"
