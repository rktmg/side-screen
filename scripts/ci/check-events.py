"""Check the output of event-logger.swift against examples/input.rs."""
import re
import sys

lines = open(sys.argv[1]).read().splitlines()
problems = []


def expect(what, ok):
    print(("ok    " if ok else "FAIL  ") + what)
    if not ok:
        problems.append(what)


def mouse(kind):
    out = []
    for line in lines:
        m = re.match(rf"{kind} (\S+) (\S+) clicks=(\d+)", line)
        if m:
            out.append((float(m[1]), float(m[2]), int(m[3])))
    return out


def near(p, x, y):
    return abs(p[0] - x) < 0.01 and abs(p[1] - y) < 0.01


down, up, drag = mouse("DOWN"), mouse("UP"), mouse("DRAG")
want = [(0.25, 0.25, 1), (0.5, 0.5, 1), (0.5, 0.5, 2), (0.3, 0.6, 1), (0.8, 0.8, 1)]
expect("click, double click and drag start in the right places",
       len(down) == len(want) and all(near(d, *w[:2]) for d, w in zip(down, want)))
expect("second tap counts as a double click", [d[2] for d in down] == [w[2] for w in want])
expect("every press is released, also after a disconnect", len(up) == len(down))
expect("drag moves with the button held and ends in the right place",
       len(drag) >= 5 and near(drag[-1], 0.7, 0.6) and len(up) > 3 and near(up[3], 0.7, 0.6))
expect("scrolling up", any(float(l.split()[1]) > 0 for l in lines if l.startswith("SCROLL")))


def key(kind, code, **flags):
    return any(l.startswith(f"{kind} code={code} ") and all(f"{k}={str(v).lower()}" in l for k, v in flags.items())
               for l in lines)


expect("A", key("KEYDOWN", 0, shift=False) and key("KEYUP", 0))
expect("Shift+B", key("KEYDOWN", 11, shift=True) and any('characters="B"' in l for l in lines))
expect("Return", key("KEYDOWN", 36, shift=False))
expect("left arrow", key("KEYDOWN", 123))
expect("Command+C", key("SHORTCUT", 8, command=True))
sys.exit(1 if problems else 0)
