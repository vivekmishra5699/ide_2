# QA_SETUP for 18_coverage_heat_diff.txt (run in the project copy).
import subprocess
p = "src/calc.js"
s = open(p).read()
s += "\nif (require.main === module) {\n  let s = 0;\n  for (let i = 0; i < 4e7; i++) s = add(s, i % 7);\n  console.log('sum', s);\n}\n"
open(p, "w").write(s)
subprocess.run(["git", "-c", "user.name=qa", "-c", "user.email=qa@local", "commit", "-qam", "busy main"], check=True)
