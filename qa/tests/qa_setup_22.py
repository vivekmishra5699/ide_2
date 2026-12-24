# QA_SETUP for 22_debug_test_launch_json.txt (run in the project copy): a
# launch.json whose first configuration is not the test.
import os
os.makedirs(".vscode", exist_ok=True)
open(".vscode/launch.json", "w").write("""{
  "version": "0.2.0",
  "configurations": [
    { "name": "Py: calc", "type": "debugpy", "request": "launch", "program": "${workspaceFolder}/calc.py" },
    { "name": "Py: current", "type": "debugpy", "request": "launch", "program": "${file}" }
  ]
}
""")
