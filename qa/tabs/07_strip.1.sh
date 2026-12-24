# A Python file with an error (Pyright), a changed tracked file, a new one.
printf 'def main():\n    return undefined_name\n' > "$T/proj/broken.py"
echo "edited on disk" >> "$T/proj/notes.conf"
for n in a-rather-long-file-name-one b-rather-long-file-name-two c-rather-long-file-name-three; do echo "$n" > "$T/proj/$n.conf"; done
