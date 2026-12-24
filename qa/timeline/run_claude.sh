#!/bin/bash
# D: one short prompt to the real Claude CLI (uses the signed-in account).
# Run after run_all.sh (it continues that project's history).
source "$(dirname "$0")/common.sh"
TMO=120 qa_run "$HERE/sD.txt" > "$S/D.log"
grep -E "STATE timeline|STATE chat\[|SCRIPT !" "$S/D.log" | tail -25
