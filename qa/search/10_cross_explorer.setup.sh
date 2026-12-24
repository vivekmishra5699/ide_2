# Folders whose names a glob would misread, a folder with spaces (shown as
# one compact row), and a CRLF file that isn't open.
mkdir -p "$PROJ/app/[slug]" "$PROJ/my docs/deep folder" "$PROJ/legacy"
printf 'export const cursor = 1;\n' > "$PROJ/app/[slug]/page.js"
printf 'export const cursor = 2;\n' > "$PROJ/app/s.js"
printf 'the cursor in a folder with spaces\n' > "$PROJ/my docs/deep folder/note.md"
printf 'fetchData(a)\r\nfetchData(b)\r\n' > "$PROJ/legacy/old.js"
