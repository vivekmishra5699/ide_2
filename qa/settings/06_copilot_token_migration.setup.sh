# An old plain-text Copilot sign-in beside settings.json. No token inside
# (github_token null), so nothing is sent to GitHub after the move.
printf '{"github_token":null,"username":"qa-user","avatar_url":null,"plan":null}' > "$OUT/cfg/copilot-auth.json"
