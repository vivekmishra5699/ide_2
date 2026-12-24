# A pre-commit "formatter" that rewrites staged JS files and re-stages them,
# and commit signing through a stub gpg program (never a real key).
cat > .git/hooks/pre-commit <<'H'
#!/bin/sh
for f in $(git diff --cached --name-only -- '*.js'); do
  sed -i.bak 's/^var /let /' "$f" && rm -f "$f.bak"
  git add "$f"
done
H
chmod +x .git/hooks/pre-commit
cat > "$OUT/stub-gpg.sh" <<'H'
#!/bin/sh
cat > /dev/null
echo "[GNUPG:] SIG_CREATED D 1 8 00 1700000000 STUBKEY" >&2
printf -- '-----BEGIN PGP SIGNATURE-----\n\nc3R1Yg==\n-----END PGP SIGNATURE-----\n'
H
chmod +x "$OUT/stub-gpg.sh"
git config commit.gpgsign true
git config gpg.program "$OUT/stub-gpg.sh"
git config user.signingkey STUBKEY
