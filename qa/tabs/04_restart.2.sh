# beta.conf changes on disk while its unsaved version waits in the backup.
echo "changed outside the editor" >> "$T/proj/beta.conf"
ls "$T/cfg/backups"/* > "$T/backups.txt" 2>&1
