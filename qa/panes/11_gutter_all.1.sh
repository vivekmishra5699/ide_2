# A pytest file committed, then line 4 changed: a run mark (test), a
# problem (pyright: undefined name), a git change and a fold on one line.
mkdir -p "$T/proj/tests"
printf 'import math\n\n\ndef test_add():\n    assert 1 + 1 == 2\n    assert math.pi > 3\n\n\ndef test_sub():\n    assert 2 - 1 == 1\n' > "$T/proj/tests/test_calc.py"
python3 -c "
import sys
with open(sys.argv[1], 'w') as f:
    for i in range(12000):
        f.write('value_%d = %d\n' % (i, i))
" "$T/proj/tests/big_values.py"
(cd "$T/proj" && git add tests && git -c user.name=qa -c user.email=qa@local commit -qm tests)
sed -i '' 's/^def test_add():$/def test_add(x=undefined_name):/' "$T/proj/tests/test_calc.py"
