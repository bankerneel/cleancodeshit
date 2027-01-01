#!/usr/bin/env python3
"""Runs a command in a pseudo terminal and types keys or sends signals to it.

usage: pty-run.py CONSOLE [--pids FILE] [STEP...] -- COMMAND [ARG...]

Steps run in order:
  --text TEXT    wait until TEXT is printed after the previous match
  --file FILE    wait until FILE exists and is not empty
  --match F=RE   wait until the file F holds text that matches RE
  --keys KEYS    type KEYS; ^C stands for Ctrl+C and ^M for Enter
  --signal NAME  send a signal to the command alone, such as TERM

Everything the command prints goes to CONSOLE. The result is one "exit N" line,
then one "alive PID" line for each process in the --pids file that is still
running when the command ends. Those processes are then killed.
"""
import fcntl
import os
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import termios
import time

LIMIT = 20


def main():
    args = sys.argv[1:]
    split = args.index("--")
    console_path, options, command = args[0], args[1:split], args[split + 1:]
    steps = list(zip(options[::2], options[1::2]))
    pid_files = [value for name, value in steps if name == "--pids"]
    steps = [step for step in steps if step[0] != "--pids"]

    child, terminal = pty.fork()
    if child == 0:
        # A test runner in the background ignores Ctrl+C, and so would the command.
        signal.signal(signal.SIGINT, signal.SIG_DFL)
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
        os.execvp(command[0], command)

    seen, matched, status = b"", 0, None
    deadline = time.time() + LIMIT

    def drain(wait):
        nonlocal seen
        while select.select([terminal], [], [], wait)[0]:
            try:
                data = os.read(terminal, 65536)
            except OSError:
                data = b""
            if not data:
                time.sleep(wait)
                return
            seen += data
            wait = 0

    while time.time() < deadline:
        drain(0.05)
        ended, code = os.waitpid(child, os.WNOHANG)
        if ended:
            status = code
            break
        while steps:
            name, value = steps[0]
            if name == "--text":
                at = seen.find(value.encode(), matched)
                if at < 0:
                    break
                matched = at + len(value.encode())
                # A person needs a moment to react. Bash 3.2 can hold back a Ctrl+C
                # that lands between printing a prompt and starting to read.
                time.sleep(0.5)
            elif name == "--file":
                if not (os.path.exists(value) and os.path.getsize(value)):
                    break
                # Lets the animation draw, so the signal lands in the middle of it.
                time.sleep(0.5)
            elif name == "--match":
                path, _, pattern = value.partition("=")
                if not (os.path.isfile(path) and re.search(pattern, open(path).read())):
                    break
            elif name == "--keys":
                keys = value.replace("^C", "\x03").replace("^M", "\r")
                os.write(terminal, keys.encode())
            elif name == "--signal":
                os.kill(child, getattr(signal, "SIG" + value))
            else:
                sys.exit("unknown step " + name)
            steps.pop(0)

    if status is None:
        print("still running after %s seconds" % LIMIT)
        os.kill(child, signal.SIGKILL)
        os.waitpid(child, 0)
    elif os.WIFEXITED(status):
        print("exit", os.WEXITSTATUS(status))
    else:
        print("signal", os.WTERMSIG(status))
    if steps:
        print("never reached", *steps[0])
    drain(0.1)
    with open(console_path, "wb") as console:
        console.write(seen)

    # The terminal is still open here, so its hangup has not ended anything yet.
    for path in pid_files:
        pids = open(path).read().split() if os.path.exists(path) else []
        for pid in pids:
            state = subprocess.run(
                [os.environ["CCS_REAL_PS"], "-o", "stat=", "-p", pid],
                stdout=subprocess.PIPE, universal_newlines=True).stdout.strip()
            if state and not state.startswith("Z"):
                print("alive", pid)
                os.kill(int(pid), signal.SIGKILL)


main()
