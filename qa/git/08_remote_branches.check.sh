echo "CHECK history is linear (no merge): $(git rev-list --merges --count HEAD) (want 0)"
echo "CHECK log: $(git log --format=%s | tr '\n' '|')"
echo "CHECK remote main = local (force-pushed): $(test "$(git rev-parse HEAD)" = "$(git --git-dir="$OUT/remote.git" rev-parse main)" && echo yes) (want yes)"
echo "CHECK branches: $(git branch --format='%(refname:short)' | tr '\n' ' ') (want: trunk only)"
