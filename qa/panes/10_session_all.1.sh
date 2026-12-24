# A PDF (the polish suite's two-page guide), and gamma.conf changed on disk
# after the commit (the work-tree diff of it).
cp "$(dirname "$0")/../polish/project/guide.pdf" "$T/proj/guide.pdf"
(cd "$T/proj" && git add guide.pdf && git -c user.name=qa -c user.email=qa@local commit -qm pdf)
printf '# changed on disk\n' >> "$T/proj/gamma.conf"
