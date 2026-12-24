#!/bin/sh
# Run every script and check what each must show. Usage: qa/debug/all.sh OUTROOT
# (DEBUG_TOOLS as for run.sh; RUN=… to prefix each run, e.g. a semaphore wrapper).
HERE=$(cd "$(dirname "$0")" && pwd)
R=${1:?OUTROOT}
mkdir -p "$R"
PASS=0; FAIL=0
# (An assignment before a function call would stay set in sh: those runs go in subshells.)
unset KEEP LAUNCH
check() { # name log pattern [absent]
  if grep -E -q -- "$3" "$2"; then ok=1; else ok=0; fi
  [ "$4" = absent ] && ok=$((1 - ok))
  if [ $ok = 1 ]; then PASS=$((PASS + 1)); else FAIL=$((FAIL + 1)); echo "FAIL $1: ${4:-expected} /$3/"; fi
}
run() { # script out [fixture] — env LAUNCH / KEEP pass through
  $RUN "$HERE/run.sh" "$1" "$R/$2" $3 > /dev/null 2>&1
}
run 01_toolbar_pause.txt o01
L=$R/o01/log.txt; check 01 $L 'state=Stopped stopped_at=Some\("spin.py:4"\)'; check 01 $L 'stopped_at=Some\("spin.py:5"\)'; check 01 $L 'STATE debug: none'
run 02_conditional_logpoint_hit.txt o02
L=$R/o02/log.txt; check 02 $L 'vars=\["i=2", "items=\[3, 5, 7, 9, 11\]", "n=7"'; check 02 $L 'Out:i=4 n=11 total=35'; check 02 $L '"n=9"'
run 03_exceptions.txt o03
L=$R/o03/log.txt; check 03 $L "key='missing'"; check 03 $L "key='caught'"
run 04_watch_hover_values.txt o04
L=$R/o04/log.txt; check 04 $L 'total \+ 1=101'; check 04 $L 'copied=Some\("3"\)'; check 04 $L 'stopped_at=Some\("loop.py:9"\)'; check 04 $L 'total@8:9=3 '; check 04 $L 'Result:3'
run 05a_breakpoint_ui.txt o05
(KEEP=1 run 05b_breakpoints_saved.txt o05)
L=$R/o05/log.txt; check 05 $L 'loop.py:8 if\(n > 4\) off \[Disabled\]", "loop.py:15 log\(v is \{v\}\) \[Log\]'
run 06_restart.txt o06
L=$R/o06/log.txt; [ "$(grep -c '"i=0"' $L)" -ge 2 ] && PASS=$((PASS + 1)) || { FAIL=$((FAIL + 1)); echo "FAIL 06: restart did not stop at the breakpoint again"; }
(LAUNCH=1 run 07_launch_json.txt o07)
L=$R/o07/log.txt; check 07 $L "'--name', 'proj', 'two words'"; check 07 $L "='yes from file'"; check 07 $L 'preLaunchTask “failing task” failed'; check 07 $L 'target=Some\("Py: task then run"\)'
run 08a_node.txt o08a
L=$R/o08a/log.txt; check 08a $L 'vars=\["n=7"'; check 08a $L 'Out:i=4 n=11'; check 08a $L 'stopped_at=Some\("crash.js:2"\)'
(LAUNCH=1 run 08b_node_launch_attach.txt o08b)
L=$R/o08b/log.txt; check 08b $L "\\['a1', 'b2'\\]"; check 08b $L 'stopped_at=Some\("wait.js:4"\)'
run 09_rust_build_first.txt o09ok rust-ok
check 09ok $R/o09ok/log.txt 'WOULD-LAUNCH lldb program=.*/target/debug/hello-dbg'
run 09_rust_build_first.txt o09bad rust-bad
check 09bad $R/o09bad/log.txt 'E0308'; check 09bad $R/o09bad/log.txt 'WOULD-LAUNCH' absent
run 10_add_configuration.txt o10bare bare
check 10bare $R/o10bare/log.txt 'last_config=Some\("Python: Current File"\)'
run 10_add_configuration.txt o10rust rust-ok
check 10rust $R/o10rust/log.txt 'WOULD-LAUNCH lldb launch'
run 11_call_stack.txt o11
check 11 $R/o11/log.txt 'frames=16 vars=\["n=12"'
run 12_attach_python.txt o12
check 12 $R/o12/log.txt 'stopped_at=Some\("spin.py:4"\)'
run 13_hover_vs_problems.txt o13
check 13 $R/o13/log.txt 'hover=Some\("size@5:5=12 \(int\)"\)'; check 13 $R/o13/log.txt 'hover-diag: sev=1 ".*undefined_thing.* is not defined'
run 14_breakpoints_follow_rename.txt o14
check 14 $R/o14/log.txt 'stopped_at=Some\("renamed.py:8"\)'; check 14 $R/o14/log.txt '"sub/crash2.py:3 '
run 15_preview_save_find_paused.txt o15
check 15 $R/o15/log.txt 'Saved loop.py'; check 15 $R/o15/log.txt '>preview:helper.py\]'; check 15 $R/o15/log.txt 'stopped_at=Some\("helper.py:2"\)'
run 16a_hot_exit_breakpoints.txt o16
(KEEP=1 run 16b_hot_exit_breakpoints.txt o16)
check 16 $R/o16/log.txt 'stopped_at=Some\("loop.py:10"\) frames=3 vars=\["i=0"'
(IDE2_WINDOW_SIZE=900x900 run 17_wrapped_runto_vim_field.txt o17)
check 17 $R/o17/log.txt 'stopped_at=Some\("loop.py:24"\)'; check 17 $R/o17/log.txt '"loop.py:25 if\(t > 1\)'
run 19_panes_hover_bp.txt o19
check 19 $R/o19/log.txt 'hover=Some\("pane0:size@5:5=12 \(int\)"\)'
(IDE2_WINDOW_SIZE=900x900 run 20_narrow_condition.txt o20)
check 20 $R/o20/log.txt '"hover.py:5 \[Plain\]", "loop.py:8 if\(n > 4\) \[Conditional\]"'
grep -l "panicked" "$R"/*/log.txt 2>/dev/null && FAIL=$((FAIL + 1))
echo "passed $PASS, failed $FAIL"
