# A pre-commit hook that rejects FIXME lines, and a commit-msg hook that
# appends a trailer.
cat > .git/hooks/pre-commit <<'H'
#!/bin/sh
if git diff --cached | grep -q '^+.*FIXME'; then
  echo "pre-commit: FIXME left in the staged changes of:" >&2
  git diff --cached --name-only >&2
  echo "Remove it before committing." >&2
  exit 1
fi
H
cat > .git/hooks/commit-msg <<'H'
#!/bin/sh
printf '\nChecked-by: commit-msg hook\n' >> "$1"
H
chmod +x .git/hooks/pre-commit .git/hooks/commit-msg
