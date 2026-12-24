#!/usr/bin/env python3
"""Serves the repositories in DIR over http on this Mac only, badly.

    slow_git.py DIR PORT_FILE

/hang/NAME.git accepts the connection and never answers; /slow/NAME.git
answers after a second and a half. Ends by itself after a minute.
"""
import functools, http.server, os, sys, threading, time


class Handler(http.server.SimpleHTTPRequestHandler):
    def do_GET(self):
        if self.path.startswith("/hang/"):
            time.sleep(60)
            return
        if self.path.startswith("/slow/"):
            if "info/refs" in self.path:
                time.sleep(1.5)
            self.path = self.path[len("/slow"):]
        super().do_GET()

    def log_message(self, *a):
        pass


s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Handler, directory=sys.argv[1]))
s.daemon_threads = True
with open(sys.argv[2] + ".part", "w") as f:
    f.write(str(s.server_address[1]))
os.rename(sys.argv[2] + ".part", sys.argv[2])
threading.Timer(60, lambda: os._exit(0)).start()
s.serve_forever()
