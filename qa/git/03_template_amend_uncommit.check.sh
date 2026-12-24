echo "CHECK commits: $(git rev-list --count HEAD) (want 1: commit, amend, uncommit; the pushed one kept)"
echo "CHECK HEAD is origin/main: $(test "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" && echo yes) (want yes)"
echo "CHECK staged after uncommit: [$(git diff --cached --name-only | tr '\n' ' ')] (want notes.md)"
echo "CHECK reflog: $(git reflog -4 --format=%gs | tr '\n' '|')"
