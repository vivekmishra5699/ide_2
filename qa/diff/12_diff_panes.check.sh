echo "CHECK line4 on disk: $(sed -n 4p app.py)  (want: import sys # view two)"
echo "CHECK line5 on disk: $(sed -n 5p app.py)  (want: typed_in_vim = 1)"
echo "CHECK staged: $(git diff --cached --stat | tail -1)  (want 1 file changed, 1 insertion: the import with the typed comment)"
echo "CHECK notes.md last line: $(tail -1 notes.md)  (want the committed returns note: the proposal was rejected, ⌘S wrote nothing)"
