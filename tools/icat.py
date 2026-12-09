#!/usr/bin/env python3
"""Shows a PNG in the terminal with the kitty graphics protocol.

A small stand-in for `kitten icat`, to try pictures in rosh:

    tools/icat.py assets/icon.png
    tools/icat.py --cols 20 assets/icon.png
    tools/icat.py --query

The file is sent as it is, in chunks of 4096 characters of base64, and the
terminal decodes it. --cols and --rows set the size in cells; with one of
them the other follows from the picture's shape, with neither it is shown
pixel for pixel. --query asks the terminal whether it knows the protocol
and prints its answer (Unix only).
"""

import argparse
import base64
import sys

CHUNK = 4096


def command(keys: str, data: bytes = b"") -> bytes:
    return b"\x1b_G" + keys.encode() + b";" + data + b"\x1b\\"


def show(path: str, cols: int, rows: int) -> bytes:
    with open(path, "rb") as file:
        data = base64.standard_b64encode(file.read())
    keys = "a=T,f=100,q=2"
    if cols:
        keys += f",c={cols}"
    if rows:
        keys += f",r={rows}"
    out = b""
    for start in range(0, len(data), CHUNK):
        more = int(start + CHUNK < len(data))
        out += command(f"{keys},m={more}" if start == 0 else f"m={more}", data[start : start + CHUNK])
    return out


def query() -> str:
    import os
    import select
    import termios
    import tty

    fd = sys.stdin.fileno()
    saved = termios.tcgetattr(fd)
    tty.setraw(fd)
    try:
        # One black pixel, not shown; then the device attributes, which
        # every terminal answers, so that the wait has an end.
        os.write(sys.stdout.fileno(), command("i=31,s=1,v=1,a=q,t=d,f=24", b"AAAA") + b"\x1b[c")
        answer = b""
        while not answer.endswith(b"c") and select.select([fd], [], [], 2)[0]:
            answer += os.read(fd, 1)
    finally:
        termios.tcsetattr(fd, termios.TCSADRAIN, saved)
    return "pictures: " + ("yes" if b"_Gi=31;OK" in answer else "no") + f"  (answer: {answer!r})"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("files", nargs="*", help="PNG files")
    parser.add_argument("--cols", type=int, default=0, help="columns to show a picture on")
    parser.add_argument("--rows", type=int, default=0, help="rows to show a picture on")
    parser.add_argument("--query", action="store_true", help="ask the terminal whether it shows pictures")
    args = parser.parse_args()
    if args.query:
        print(query())
    for path in args.files:
        sys.stdout.buffer.write(show(path, args.cols, args.rows) + b"\n")
        sys.stdout.buffer.flush()


if __name__ == "__main__":
    main()
