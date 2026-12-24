# main is pushed and tracked; another clone pushes a commit (so main is
# behind after a fetch) while we have a local commit (diverged). Two extra
# branches: one merged, one with a commit of its own. Auto fetch is on.
git push -q -u origin main 2>/dev/null
git branch feature/old
git checkout -q -b feature/unmerged && echo "# wip" >> notes.md && git commit -qam "WIP on a side branch" && git checkout -q main
git clone -q "$OUT/remote.git" "$OUT/other" 2>/dev/null
(cd "$OUT/other" && echo "- Pushed from another clone." >> notes.md && git commit -qam "Remote change" && git push -q 2>/dev/null)
echo '{"pen": 1}' > items.json && git commit -qam "Local change"
printf '{"lsp_auto_install":false,"git_auto_fetch_minutes":3}\n' > "$OUT/cfg/settings.json"
