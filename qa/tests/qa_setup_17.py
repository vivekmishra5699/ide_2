# QA_SETUP for 17_gutter_everything.txt (run in the project copy).
import subprocess
p = "pyapp/test_unit.py"
s = open(p).read()
s = s.replace('        self.assertEqual(add(1, 1), 3, "one plus one")\n',
              '        total = add(1, 1)\n        self.assertEqual(total, 3, "one plus one, a long message to wrap " + undefined_msg)\n')
open(p, "w").write(s)
subprocess.run(["git", "-c", "user.name=qa", "-c", "user.email=qa@local", "commit", "-qam", "line 15"], check=True)
