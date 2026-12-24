# A picture, and a file big enough (> 4 MB) to load in the background.
printf '\211PNG\r\n\032\n\000\000\000\rIHDR\000\000\000\001\000\000\000\001\010\006\000\000\000\037\025\304\211\000\000\000\rIDATx\234c\370\377\377?\000\005\376\002\376\247\065\201\204\000\000\000\000IEND\256B`\202' > "$T/proj/pic.png"
awk 'BEGIN { for (i = 0; i < 90000; i++) printf "line %06d of a big file, long enough to pass four megabytes\n", i }' > "$T/proj/big.conf"
