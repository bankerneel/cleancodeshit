#!/usr/bin/env python3
"""A stand-in for github.com and api.github.com on this computer, for update tests.

usage: fake-releases.py FOLDER

FOLDER holds cert.pem and key.pem. Each request is answered from a file in
FOLDER/HOST/PATH, where every character of the path but letters, digits, dots and
hyphens is an underscore. github.com and the others are on a TLS port, and the same
files are on a second port without TLS, to prove that nothing uses it:
  NAME.to      redirect to the address in the file
  NAME.hang    never answer
  NAME.status  answer with this status and no content
  NAME.cut     announce more than the content of the file, then close
  NAME         the content of the file
Anything else is a 404. Each request becomes a line in FOLDER/requests. The port is
written to FOLDER/port, the one without TLS to FOLDER/plain. The server ends by
itself after ten minutes.
"""
import http.server
import os
import re
import socketserver
import ssl
import sys
import threading
import time

FOLDER = sys.argv[1]


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def answer(self):
        host = self.headers.get("Host", "").split(":")[0]
        path = self.path.split("?")[0].lstrip("/")
        name = os.path.join(FOLDER, re.sub(r"[^a-z.]", "_", host), re.sub(r"[^A-Za-z0-9.-]", "_", path))
        with open(os.path.join(FOLDER, "requests"), "a") as log:
            log.write("%s %s://%s%s %s\n" % (self.command, self.server.scheme, host, self.path, self.headers.get("User-Agent")))

        def content(suffix):
            try:
                with open(name + suffix, "rb") as file:
                    return file.read()
            except OSError:
                return None

        if content(".hang") is not None:
            threading.Event().wait(60)
            return
        target, status, cut, body = content(".to"), content(".status"), content(".cut"), content("")
        if target is not None:
            self.send_response(302)
            self.send_header("Location", target.decode().strip())
            body = b""
        elif status is not None:
            self.send_response(int(status))
            body = b""
        elif cut is not None:
            self.send_response(200)
            body = cut
        elif body is not None:
            self.send_response(200)
        else:
            self.send_response(404)
            body = b"not found"
        self.send_header("Content-Length", str(len(body) + (1000 if cut is not None else 0)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)
        self.close_connection = True

    do_GET = do_HEAD = answer


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    scheme = "https"

    def server_bind(self):
        # The usual one looks up the name of this computer, which takes many seconds on
        # some Macs.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = "localhost", self.server_address[1]

    def handle_error(self, *args):
        pass


plain = Server(("127.0.0.1", 0), Handler)
plain.scheme = "http"
threading.Thread(target=plain.serve_forever, daemon=True).start()
with open(os.path.join(FOLDER, "plain"), "w") as file:
    file.write(str(plain.server_port))
server = Server(("127.0.0.1", 0), Handler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(os.path.join(FOLDER, "cert.pem"), os.path.join(FOLDER, "key.pem"))
server.socket = context.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
threading.Thread(target=server.serve_forever, daemon=True).start()
with open(os.path.join(FOLDER, "port.new"), "w") as file:
    file.write(str(server.server_port))
os.rename(os.path.join(FOLDER, "port.new"), os.path.join(FOLDER, "port"))
time.sleep(600)
