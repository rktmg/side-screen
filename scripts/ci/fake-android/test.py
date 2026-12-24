#!/usr/bin/env python3
"""Runs the real Android app code on Linux against a stand-in for Android (see
android.c) and the real test Mac, and checks every connection state.

    scripts/ci/fake-android/run.sh [output directory]

The pictures it saves are what the app draws, but they are not screenshots of
a phone or an emulator."""
import os, re, signal, subprocess, sys, threading, time

FAKE, APP, REPLAY, RENDER, FONT, OUT = sys.argv[1:]
CODE = "482915"
failures = 0


def result(ok, what):
    global failures
    failures += not ok
    print(("PASS  " if ok else "FAIL  ") + what, flush=True)


def ppm(path):
    data = open(path, "rb").read()
    head = data.split(b"\n", 1)[0]
    w, h = map(int, head.split()[1:3])
    return w, h, data[len(head) + 1 :]


class Mac:
    """The real session code of the Mac app, with a file as its screen."""

    def __init__(self, code=CODE, pictures=True):
        video = os.path.join(OUT, "video.h264" if pictures else "empty.h264")
        nal = lambda kind, body: b"\0\0\0\1" + bytes([kind, 0x80]) + body
        units = [nal(0x65 if i % 30 == 0 else 0x41, bytes([i + 1]) * 400) for i in range(60)] if pictures else []
        open(video, "wb").write(nal(0x67, b"\1\2") + nal(0x68, b"\3\4") + b"".join(units))
        self.log = open(os.path.join(OUT, "mac.txt"), "ab")
        self.p = subprocess.Popen(["stdbuf", "-oL", REPLAY, code, video, "1920", "1080", "30"], stdout=subprocess.PIPE, stderr=self.log)
        self.lines = []
        threading.Thread(target=self.read, daemon=True).start()
        time.sleep(0.3)

    def read(self):
        for line in self.p.stdout:
            self.lines.append(line.decode().strip())

    def saw(self, text, seconds=5):
        return wait(lambda: any(text in l for l in self.lines), seconds)

    def kill(self):
        """Ends every connection at once, like pulling the cable."""
        self.p.kill()
        self.p.wait()


def wait(condition, seconds):
    end = time.time() + seconds
    while time.time() < end:
        if condition():
            return True
        time.sleep(0.05)
    return bool(condition())


class Phone:
    def __init__(self, name, w=1080, h=2400, density=2.625, font=1.0, cutout=(0, 0, 0, 0), reader=0, api=28):
        self.name, self.settings = name, (density, font, *cutout)
        self.log = []
        self.p = subprocess.Popen([FAKE, APP], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        threading.Thread(target=self.read, daemon=True).start()
        self.do(f"api {api}")
        self.do("settings " + " ".join(map(str, self.settings)) + f" {reader}")
        self.size(w, h)
        self.do("start")

    def read(self):
        for line in self.p.stdout:
            self.log.append(line.decode(errors="replace").rstrip())

    def do(self, command):
        n = len(self.log)
        self.p.stdin.write((command + "\n").encode())
        self.p.stdin.flush()
        ok = wait(lambda: any(l == "OK " + command.split()[0] for l in self.log[n:]) or self.p.poll() is not None, 10)
        if not ok or self.p.poll() is not None:
            print("\n".join(self.log[-30:]))
            sys.exit(f"FAIL  {self.name}: the app hung or crashed at '{command}'")
        return self.log[n:]

    def size(self, w, h):
        self.w, self.h = w, h
        self.do(f"size {w} {h}")
        self.expected = os.path.join(OUT, f"expected-{self.name}-{w}x{h}")
        os.makedirs(self.expected, exist_ok=True)
        density, font, *cutout = self.settings
        subprocess.run([RENDER, FONT, self.expected, *map(str, (w, h, density, font, *cutout))], check=True)
        self.at = {}
        for line in open(os.path.join(self.expected, "positions.txt")):
            screen, button, x, y = line.split()
            self.at[screen, button] = (x, y)

    def tap(self, screen, button):
        self.do("tap %s %s" % self.at[screen, button])

    def type(self, code):
        for d in code:
            self.tap("ready", d)

    def shot(self):
        path = os.path.join(OUT, "now.ppm")
        self.do("shot " + path)
        return ppm(path)

    def shows(self, screen, seconds=8, save=None):
        """Wait until the app shows exactly this screen. The video, which the
        expected picture lacks, is left out; progress dots may differ."""
        want = ppm(os.path.join(self.expected, screen + ".ppm"))
        best = [1.0]
        video = screen.startswith("streaming")

        def same():
            w, h, now = self.shot()
            if (w, h) != want[:2]:
                return False
            # The stand-in for the decoder makes plain blue pictures.
            middle = (h // 2 * w + w // 2) * 3
            if video and now[middle : middle + 3] != bytes([40, 90, 140]):
                return False
            differ = sampled = 0
            for i in range(0, len(now) - 2, 3 * 7):
                a, b = now[i : i + 3], want[2][i : i + 3]
                if (video or screen == "menu") and a != b and sum(b) < 12:
                    continue  # the video
                sampled += 1
                differ += max(abs(x - y) for x, y in zip(a, b)) > 24
            best[0] = min(best[0], differ / max(sampled, 1))
            return best[0] < (0.02 if video else 0.004)

        ok = wait(same, seconds)
        if save or not ok:
            os.replace(os.path.join(OUT, "now.ppm"), os.path.join(OUT, f"{save or 'failed-' + self.name + '-' + screen}.ppm"))
        result(ok, f"{self.name}: shows '{screen}'" + ("" if ok else f" ({best[0]:.1%} differs)"))
        return ok

    def says(self, text, seconds=5):
        return wait(lambda: any(text in l for l in self.log), seconds)

    def end(self):
        self.p.stdin.write(b"quit\n")
        self.p.stdin.flush()
        try:
            self.p.wait(10)
        except subprocess.TimeoutExpired:
            self.p.kill()
        time.sleep(0.1)
        clean = self.p.returncode == 0 and "ENDED CLEANLY" in self.log
        result(clean, f"{self.name}: closes cleanly")
        if not clean:
            print("\n".join(self.log[-15:]))


def whole_visit(name, **device):
    """Everything a user does, on one device."""
    phone = Phone(name, **device)
    phone.shows("start", save=f"{name}-1-start")
    phone.type("345")
    phone.shows("typing")
    phone.type("678")
    phone.shows("ready", save=f"{name}-2-ready")

    # Nothing listens: the code stays, only the reason is new.
    phone.tap("ready", "connect")
    phone.shows("error", save=f"{name}-3-cannot-reach-the-mac")

    mac = Mac()
    phone.tap("ready", "connect")
    phone.shows("wrong-code", save=f"{name}-4-wrong-code")

    phone.type(CODE)
    phone.tap("ready", "connect")
    result(mac.saw("PAIRED"), f"{name}: pairs")
    phone.shows("streaming", save=f"{name}-5-streaming")
    phone.shows("streaming-later")
    result(phone.says("KEEP SCREEN ON 1"), f"{name}: keeps the screen on")

    # Touch the middle of the video, then use the menu.
    phone.do(f"tap {phone.w / 2} {phone.h / 2}")
    result(wait(lambda: any(re.search(r"Pointer { x: 0\.(5|49)\d*, y: 0\.(5|49)\d*, action: Down", l) for l in mac.lines), 5) and mac.saw("action: Up"), f"{name}: touch reaches the Mac")
    phone.do("key 29")
    result(mac.saw("Key { key_code: 29, pressed: true }"), f"{name}: keys reach the Mac")
    if ("streaming", "menu") in phone.at:
        n = len(mac.lines)
        phone.tap("streaming", "menu")
        phone.shows("menu", save=f"{name}-6-menu")
        phone.tap("menu", "keep")
        phone.shows("streaming-later")
        result(not any("Pointer" in l for l in mac.lines[n:]), f"{name}: the menu button does not click on the Mac")
    phone.do("key 4")
    phone.shows("menu")
    phone.do("key 4")

    # A dialog that opens during a drag lets go of the Mac's mouse button.
    phone.do(f"down {phone.w / 2} {phone.h / 2}")
    phone.do("key 4")
    result(mac.saw("action: Cancel"), f"{name}: a drag is let go when the menu opens")
    phone.do(f"up {phone.w / 2} {phone.h / 2}")
    phone.do("key 4")

    # Turn the phone while streaming, and back.
    phone.size(phone.h, phone.w)
    phone.shows("streaming-later", save=f"{name}-7-turned")
    phone.size(phone.h, phone.w)
    phone.shows("streaming-later")

    # Leave the app and come back.
    phone.do("hide")
    time.sleep(0.5)
    phone.do("show")
    phone.shows("streaming-later")

    # Pull the cable; plug it in again; the same Mac is found by itself.
    mac.kill()
    phone.shows("reconnecting", save=f"{name}-8-reconnecting")
    mac = Mac()
    result(mac.saw("PAIRED", 10), f"{name}: reconnects by itself")
    phone.shows("streaming")

    phone.do("key 4")
    phone.tap("menu", "disconnect")
    phone.shows("disconnected", save=f"{name}-9-disconnected")
    result(phone.says("KEEP SCREEN ON 0"), f"{name}: lets the screen sleep again")
    n = len(phone.log)
    phone.do("key 4")
    result(any("LEFT TO THE SYSTEM: key 4" in l for l in phone.log[n - 1 :]) or phone.says("LEFT TO THE SYSTEM: key 4"), f"{name}: Back closes the app from here")
    mac.kill()
    phone.end()


def special_cases():
    name = "special"
    phone = Phone(name, w=1920, h=1080)

    # The Mac app hangs: connecting can be stopped.
    mac = Mac()
    os.kill(mac.p.pid, signal.SIGSTOP)
    phone.type("345678")
    phone.tap("ready", "connect")
    phone.shows("connecting", save="special-connecting")
    phone.tap("connecting", "cancel")
    result(phone.says("Cancelled"), f"{name}: connecting can be cancelled")
    os.kill(mac.p.pid, signal.SIGCONT)
    mac.kill()

    # The Mac sends no picture, for example without permission.
    for _ in range(6):
        phone.do("key 67")
    mac = Mac(pictures=False)
    phone.type(CODE)
    phone.tap("ready", "connect")
    phone.shows("waiting", save="special-waiting")
    phone.shows("no-picture", 12, save="special-no-picture")
    phone.tap("waiting", "disconnect")
    phone.shows("disconnected")
    mac.kill()

    # The Mac app restarts with another code while the phone reconnects.
    mac = Mac()
    phone.type(CODE)
    phone.tap("ready", "connect")
    phone.shows("streaming", save="special-video-fills-the-screen")
    mac.kill()
    phone.shows("reconnecting")
    mac = Mac(code="111111")
    result(phone.says("Wrong code", 10), f"{name}: a new code ends reconnecting")
    time.sleep(5)
    tries = sum("wrong pairing code" in l for l in open(os.path.join(OUT, "mac.txt"), errors="replace"))
    result(tries == 1 + VISITS, f"{name}: a new code is tried once, not again and again ({tries - VISITS})")
    # Reconnecting can be stopped.
    phone.type("111111")
    phone.tap("ready", "connect")
    phone.shows("streaming")
    mac.kill()
    phone.shows("reconnecting")
    phone.do("key 4")
    phone.shows("disconnected")
    mac = Mac(code="111111")
    result(not mac.saw("PAIRED", 4), f"{name}: after stopping, the app does not reconnect")
    mac.kill()

    # Without touch: Tab highlights "1", Enter presses it.
    mac = Mac(code="111111")
    phone.do("key 61")
    for _ in range(6):
        phone.do("key 66")
    phone.do("key 111")  # nothing to go back to
    for d in "111111":
        phone.do("key 67")
    for d in "111111":
        phone.do("key 8")
    phone.do("key 61")
    while_highlighted = phone.says("LEFT TO THE SYSTEM: key 111")
    result(while_highlighted, f"{name}: Escape on the first screen is left to the system")
    phone.end()
    mac.kill()


def screen_reader():
    name = "screen reader"
    phone = Phone("reader", reader=1)
    views = lambda: [l for l in phone.do("views") if l.startswith("VIEW")]
    result(wait(lambda: any(l.endswith("7, button") for l in views()), 5), f"{name}: every key has a description")
    line = next(l for l in views() if l.endswith("7, button"))
    x, y, w, h = map(int, line.split()[1:5])
    result(phone.at["ready", "7"] == (str(x + w // 2), str(y + h // 2)) or abs(int(phone.at["ready", "7"][0]) - x - w / 2) < 3, f"{name}: it lies on the key")
    phone.do(f"hover {x + 5} {y + 5}")
    result(phone.says("EXPLORES 7, button"), f"{name}: exploring by touch finds the key")
    phone.type("7")
    result(phone.says("SAYS 1 of 6 digits"), f"{name}: typing is read out")
    result(wait(lambda: any("1 of 6 digits entered" in l for l in views()), 5), f"{name}: the code field is up to date")
    phone.type("77777")
    phone.tap("ready", "connect")
    result(phone.says("SAYS Can't reach the Mac"), f"{name}: errors are read out")
    mac = Mac(code="777777")
    phone.tap("ready", "connect")
    result(phone.says("SAYS Connected to Test Mac"), f"{name}: the connection is read out")
    result(wait(lambda: any("Disconnect, button" in l for l in views()) and len(views()) <= 3, 5), f"{name}: old controls are gone")
    mac.kill()
    result(phone.says("SAYS Connection lost. Reconnecting."), f"{name}: a lost connection is read out")
    phone.end()
    phone = Phone("no-reader", api=26)
    phone.type("1")
    result(not [l for l in phone.do("views") if l.startswith("VIEW")], "without a screen reader no views are made (also on Android 8)")
    phone.end()


VISITS = 3
open(os.path.join(OUT, "mac.txt"), "w").close()
whole_visit("portrait", w=1080, h=2400)
whole_visit("landscape", w=2400, h=1080)
whole_visit("small-large-text", w=720, h=1280, density=2.0, font=1.3, cutout=(0, 48, 0, 0))
special_cases()
screen_reader()
print(f"{failures} failures")
sys.exit(failures > 0)
