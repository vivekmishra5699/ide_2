# Live edits of the layers 07 reads, while files are open.
P="$OUT/proj"
sleep 12
printf '[*.ts]\nindent_style = tab\nindent_size = 3\nend_of_line = crlf\n\n[Makefile]\nindent_style = space\nindent_size = 2\n\n[*.mk]\nindent_style = space\n\n[*.txt]\nmax_line_length = 30\n' > "$P/ind/.editorconfig"
echo "t+12s: ind/.editorconfig: *.ts tabs 3 crlf, Makefile spaces 2, *.txt max_line_length 30"
sed -i '' 's/"\[python\]": { "tab_width": 3 }/"[python]": { "tab_width": 3, "insert_spaces": false }/' "$P/.ide2/settings.json"
echo "t+12s: .ide2/settings.json [python] insert_spaces false"
sleep 18
sed -i '' 's/indent_size = 3/indent_size = 4/' "$P/ind/.editorconfig"
echo "t+30s: ind/.editorconfig: *.ts indent_size 3 -> 4"
