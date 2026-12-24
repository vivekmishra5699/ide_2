echo "CHECK line2: $(sed -n 2p app.py)"
echo "CHECK line27: $(sed -n 27p app.py)"
echo "CHECK status: $(git status --porcelain | tr '\n' ' ')"
echo "CHECK line26: $(sed -n 26p app.py)"
