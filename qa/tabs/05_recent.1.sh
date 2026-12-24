# A second project, and a recent folder that no longer exists.
cp -R "$T/proj" "$T/proj2"
rm -rf "$T/proj2/.git"
printf '{"recent":[{"path":"%s","opened":2},{"path":"%s","opened":1}]}\n' "$T/proj2" "$T/gone-project" > "$T/cfg/workspaces.json"
