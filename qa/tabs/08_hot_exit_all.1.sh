# Extra files: a CRLF file, one to trash from the explorer, one deleted
# outside the app before phase 2.
printf 'crlf one\r\ncrlf two\r\n' > "$T/proj/crlf.conf"
printf 'trash me\n' > "$T/proj/trash.conf"
printf 'zap me\n' > "$T/proj/zap.conf"
(cd "$T/proj" && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm extra)
