# Live edits of the project's own layers while the app runs.
sleep 11
P="$OUT/proj"
sed -i '' 's/"\[python\]": { "tab_width": 3 }/"[python]": { "tab_width": 6 }/' "$P/.ide2/settings.json"
echo "t+11s: .ide2/settings.json [python] tab_width 3 -> 6"
printf '\n[*.py]\ntrim_trailing_whitespace = true\nend_of_line = crlf\n' >> "$P/.editorconfig"
echo "t+11s: .editorconfig: [*.py] trim_trailing_whitespace = true, end_of_line = crlf"
