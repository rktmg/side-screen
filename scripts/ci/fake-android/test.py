#!/usr/bin/env python3
"""Runs the real Android app code on Linux against a stand-in for Android (see
android.c) and the real test Mac, and checks every connection state.

    scripts/ci/fake-android/run.sh [output directory]

The pictures it saves are what the app draws, but they are not screenshots of
a phone or an emulator."""
import atexit, json, os, re, shutil, signal, socket, subprocess, sys, threading, time

FAKE, APP, REPLAY, RENDER, FONT, OUT = sys.argv[1:]
DATA = os.path.join(OUT, "data")
VERSION = re.search(r'^version = "(.*)"', open("Cargo.toml").read(), re.M).group(1)
failures = 0
children = []  # ended with this test, however it ends
atexit.register(lambda: [p.kill() for p in children if p.poll() is None])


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

    def __init__(self, name, pictures=True, deaf=False, screen=(1920, 1080), fit=False):
        video = os.path.join(OUT, "video.h264" if pictures else "empty.h264")
        nal = lambda kind, body: b"\0\0\0\1" + bytes([kind, 0x80]) + body
        units = [nal(0x65 if i % 30 == 0 else 0x41, bytes([i + 1]) * 400) for i in range(60)] if pictures else []
        open(video, "wb").write(nal(0x67, b"\1\2") + nal(0x68, b"\3\4") + b"".join(units))
        self.log = open(os.path.join(OUT, "mac.txt"), "ab")
        command = ["stdbuf", "-oL", REPLAY, os.path.join(DATA, "mac-" + name), video, *map(str, screen), "30", "--ask", *(["--deaf"] if deaf else []), *(["--fit"] if fit else [])]
        self.p = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log)
        children.append(self.p)
        self.lines = []
        threading.Thread(target=self.read, daemon=True).start()
        time.sleep(0.3)

    def read(self):
        for line in self.p.stdout:
            self.lines.append(line.decode().strip())

    def saw(self, text, seconds=5):
        return wait(lambda: any(text in l for l in self.lines), seconds)

    def number(self):
        """The newest number that the Mac shows, once there is one."""
        found = lambda: [l.split()[1] for l in self.lines if l.startswith("NUMBER")]
        result(wait(found, 5), "the Mac shows a number")
        return found()[-1]

    def answer(self, yes):
        self.p.stdin.write(b"yes\n" if yes else b"no\n")
        self.p.stdin.flush()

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
    def __init__(self, name, data=None, w=1080, h=2400, density=2.625, font=1.0, cutout=(0, 0, 0, 0), reader=0, api=28, keystore="ok", hide_callback=False):
        self.name, self.settings, self.api, self.known = name, (density, font, *cutout), api, {}
        self.log = []
        private = self.private = os.path.join(DATA, "phone-" + (data or name))
        for d in ("files", "no_backup"):  # as Android makes them
            os.makedirs(os.path.join(private, d), exist_ok=True)
        self.p = subprocess.Popen([FAKE, APP, private], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        children.append(self.p)
        # Two pipes: the app's log lines would otherwise mix with the answers.
        for pipe in (self.p.stdout, self.p.stderr):
            threading.Thread(target=self.read, args=(pipe,), daemon=True).start()
        self.do(f"api {api}")
        self.do(f"keystore {keystore}")
        if hide_callback:
            self.do("norendercb")  # the NDK of this phone lacks the callback
        self.do("settings " + " ".join(map(str, self.settings)) + f" {reader}")
        self.size(w, h)
        self.do("start")

    def read(self, pipe):
        for line in pipe:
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
        self.render()

    def render(self, number="000000"):
        """Draw what the app should show, with this number to compare."""
        self.expected = os.path.join(OUT, f"expected-{self.name}-{self.w}x{self.h}")
        os.makedirs(self.expected, exist_ok=True)
        density, font, *cutout = self.settings
        command = [RENDER, FONT, self.expected, *map(str, (self.w, self.h, density, font, *cutout))]
        known = {
            "RENDER_BUILD": os.environ.get("GITHUB_SHA", "")[:7] or "Local build",
            "RENDER_ANDROID": f"{ {28: 9, 29: 10, 32: 12, 33: 13, 35: 15}[self.api] } (API {self.api})",
            "RENDER_PHONE": "Fake phone",
            **self.known,
        }
        subprocess.run(command, check=True, env={**os.environ, **known, "RENDER_NUMBER": number})
        self.at = {}
        for line in open(os.path.join(self.expected, "positions.txt")):
            screen, button, x, y = line.split()
            self.at[screen, button] = (x, y)

    def tap(self, screen, button):
        self.do("tap %s %s" % self.at[screen, button])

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


def get_to_know(phone, mac, save=None):
    """The first connection: a number on both screens, confirmed on both."""
    name = phone.name
    phone.shows("new", save=save and f"{save}-2-new-mac")
    phone.tap("new", "mac")
    number = mac.number()
    phone.render(number)
    phone.shows("number", save=save and f"{save}-3-number")
    result(not mac.saw("STREAMING", 0.5), f"{name}: no picture before both have confirmed")
    phone.tap("number", "matches")
    phone.shows("number-confirmed", save=save and f"{save}-4-confirmed")
    result(not mac.saw("STREAMING", 0.5), f"{name}: the phone's confirmation alone is not enough")
    mac.answer(True)
    result(mac.saw("STREAMING"), f"{name}: streams once both have confirmed")


def whole_visit(name, **device):
    """Everything a user does, on one device."""
    phone = Phone(name, **device)
    phone.shows("no-mac", save=f"{name}-1-looking")
    mac = Mac(name)
    get_to_know(phone, mac, save=name)
    phone.shows("streaming", save=f"{name}-5-streaming")
    phone.shows("streaming-later")
    result(phone.says("KEEP SCREEN ON 1"), f"{name}: keeps the screen on")

    # Touch the middle of the video, then use the menu.
    phone.do(f"tap {phone.w / 2} {phone.h / 2}")
    down = r"Pointer { x: 0\.(5|49)\d*, y: 0\.(5|49)\d*, action: Down"
    result(wait(lambda: any(re.search(down, l) for l in mac.lines), 5) and mac.saw("action: Up"), f"{name}: touch reaches the Mac")
    n = len(mac.lines)
    phone.do(f"twofingers {phone.w / 2 - 60} {phone.h / 2} {phone.h // 10}")
    result(wait(lambda: any("Scroll {" in l for l in mac.lines[n:]), 5), f"{name}: two fingers scroll")
    result(not any("action: Down" in l for l in mac.lines[n:]), f"{name}: without pressing the mouse button")
    n = len(mac.lines)
    phone.do(f"twofingers {phone.w / 2 - 60} {phone.h / 2} 0")
    result(wait(lambda: any("SecondaryClick" in l for l in mac.lines[n:]), 5), f"{name}: a tap with two fingers is a right click")
    n = len(mac.lines)
    phone.do(f"rightclick {phone.w / 2} {phone.h / 2}")
    result(wait(lambda: any("SecondaryClick" in l for l in mac.lines[n:]), 5) and not any("action: Down" in l for l in mac.lines[n:]), f"{name}: so is a mouse's right button")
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
    phone.do(f"move {phone.w / 2} {phone.h / 2 + phone.h // 10}")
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
    mac = Mac(name)
    result(mac.saw("STREAMING", 10), f"{name}: reconnects by itself")
    phone.shows("streaming")

    phone.do("key 4")
    phone.tap("menu", "disconnect")
    phone.shows("ended", save=f"{name}-9-disconnected")
    result(phone.says("KEEP SCREEN ON 0"), f"{name}: lets the screen sleep again")
    n = len(mac.lines)
    time.sleep(2.5)
    result(not any("STREAMING" in l for l in mac.lines[n:]), f"{name}: does not reconnect after Disconnect")

    # From now on one tap is enough, also after restarting both apps.
    phone.tap("ended", "mac")
    phone.shows("streaming")
    phone.end()
    mac.kill()
    mac = Mac(name)
    phone = Phone(name, **device)
    phone.shows("available", save=f"{name}-10-trusted")
    phone.tap("available", "mac")
    phone.shows("streaming")
    result(not any(l.startswith("NUMBER") for l in mac.lines), f"{name}: a trusted phone is not asked again")
    phone.do("key 4")
    phone.tap("menu", "disconnect")
    phone.shows("ended")
    phone.do("key 4")
    result(phone.says("LEFT TO THE SYSTEM: key 4"), f"{name}: Back closes the app from the list")
    mac.kill()
    phone.end()


def pages(name, **device):
    """The menu, everything behind it, and forgetting a Mac there."""
    phone, mac = Phone(name, **device), Mac(name)
    phone.tap("no-mac", "open-menu")
    phone.tap("page-menu", "trusted")
    phone.shows("page-trusted-none", save=f"{name}-page-trusted-none")
    phone.do("key 4")
    phone.do("key 4")
    get_to_know(phone, mac)
    phone.shows("streaming")
    saved = open(os.path.join(phone.private, "no_backup", "trusted.json")).read()
    key = re.search(r'"(?:key|public_key)":\s*"([0-9a-f]{64})"', saved).group(1)
    phone.known = {"RENDER_KEY": key[:8], "RENDER_SINCE": time.strftime("%d %b %Y").lstrip("0")}
    phone.render()

    # During the connection: the picture goes on behind the pages, and
    # touches on them never reach the Mac.
    phone.do("key 4")
    n = len(mac.lines)
    phone.tap("menu", "open-menu")
    phone.shows("page-menu-connected", save=f"{name}-page-menu-connected")
    phone.tap("page-menu-connected", "trusted")
    phone.shows("page-trusted-connected", save=f"{name}-page-trusted-connected")
    phone.do("key 4")
    phone.shows("page-menu-connected")
    phone.tap("page-menu-connected", "home")
    phone.shows("streaming-later")
    result(not any("Pointer" in l or "Key" in l for l in mac.lines[n:]), f"{name}: nothing done on a page reaches the Mac")
    phone.do(f"tap {phone.w / 2} {phone.h / 2}")
    result(wait(lambda: any("action: Down" in l for l in mac.lines[n:]), 5), f"{name}: touch works again after the pages")
    phone.size(phone.h, phone.w)
    phone.do("key 4")
    phone.tap("menu", "open-menu")
    phone.shows("page-menu-connected")
    phone.size(phone.h, phone.w)
    phone.shows("page-menu-connected")
    # The connection breaks and comes back while a page is open.
    mac.kill()
    phone.shows("reconnecting")
    mac = Mac(name)
    phone.shows("streaming", 12)

    # Forgetting the Mac in use ends the connection at once.
    phone.do("key 4")
    phone.tap("menu", "open-menu")
    phone.tap("page-menu-connected", "trusted")
    phone.tap("page-trusted-connected", "options")
    phone.shows("page-forget-connected", save=f"{name}-page-forget")
    phone.tap("page-forget-connected", "keep-mac")
    phone.shows("page-trusted-connected")
    result(json.loads(saved) == json.load(open(os.path.join(phone.private, "no_backup", "trusted.json"))), f"{name}: Keep changes nothing")
    phone.tap("page-trusted-connected", "options")
    phone.tap("page-forget-connected", "forget")
    phone.shows("page-trusted-forgotten", save=f"{name}-page-trusted-forgotten")
    result(phone.says("Disconnecting from a Mac that is forgotten"), f"{name}: forgetting it ends the connection")
    result(key not in open(os.path.join(phone.private, "no_backup", "trusted.json")).read(), f"{name}: it is gone from the file")
    n = len(mac.lines)
    time.sleep(2.5)
    result(not any("STREAMING" in l for l in mac.lines[n:]), f"{name}: the forgotten Mac gets no connection by itself")
    phone.do("key 4")
    phone.do("key 4")
    phone.tap("new", "mac")
    result(wait(lambda: any(l.startswith("NUMBER") for l in mac.lines[n:]), 5), f"{name}: it needs a new number")
    result(not any("STREAMING" in l for l in mac.lines[n:]), f"{name}: and gets nothing without it")
    phone.render(mac.number())
    phone.shows("number")
    phone.tap("number", "matches")
    mac.answer(True)
    phone.shows("streaming")
    phone.do("key 4")
    phone.tap("menu", "disconnect")
    phone.shows("ended")
    phone.tap("ended", "dismiss")
    phone.shows("available")

    # Everything else in the menu.
    phone.tap("available", "open-menu")
    phone.shows("page-menu", save=f"{name}-page-menu")
    phone.tap("page-menu", "trusted")
    phone.shows("page-trusted", save=f"{name}-page-trusted")
    phone.tap("page-trusted", "up")
    phone.tap("page-menu", "help")
    phone.shows("page-help-1", save=f"{name}-page-help")
    phone.tap("page-help-1", "next")
    phone.shows("page-help-2")
    phone.do(f"down {phone.w / 2} {phone.h * 0.3}")
    phone.do(f"up {phone.w / 2} {phone.h * 0.8}")
    phone.shows("page-help-1")
    phone.do("key 4")
    phone.tap("page-menu", "about")
    phone.shows("page-about", save=f"{name}-page-about")
    phone.do("key 4")
    phone.do("key 4")
    phone.shows("available")
    mac.kill()
    phone.end()


def settings():
    """Every setting does what it says, at once, and after a restart."""
    name = "settings"
    phone, mac = Phone(name), Mac(name)
    file = os.path.join(phone.private, "no_backup", "settings.json")
    result(phone.says("PhoneSettings { rotation: Auto, touch: true, scaling: Fit, resolution: FullHd,"), f"{name}: the first start uses the defaults")
    result(not os.path.exists(file), f"{name}: and saves nothing")
    result(not any(l.startswith("ORIENTATION") for l in phone.log), f"{name}: nor asks Android to turn")
    get_to_know(phone, mac)
    phone.shows("streaming")
    # What a connected Mac says, as the settings page shows it.
    phone.known.update(RENDER_SHOWN="1920x1080@30", RENDER_SOUND="playing")
    phone.render()
    streams = lambda: sum("STREAMING" in l for l in mac.lines)
    limits = lambda: [l.split()[1] for l in mac.lines if l.startswith("LIMIT")]
    result(limits() == ["1920x1080"], f"{name}: the phone asks for 1080p at first")
    pointers = lambda n: [l for l in mac.lines[n:] if "Pointer" in l or "Scroll" in l]
    seen = lambda: [l for l in phone.log if l.startswith("VIDEO")][-1]
    frames = lambda: int(next(l for l in phone.do("frames") if l.startswith("FRAMES")).split()[1])

    def open_settings():
        phone.do("key 4")
        phone.tap("menu", "open-menu")
        phone.tap("page-menu-connected", "settings")

    def back_to_the_picture():
        phone.do("key 4")
        phone.do("key 4")

    # A picture that does not fit adds a preview and a way back, which moves
    # what follows: then the places are those of the changed page.
    layout = ["page-settings"]

    def choose(button):
        """On whichever leaf the button is."""
        for leaf in range(1, 13):
            screen = f"{layout[0]}-{leaf}"
            if (screen, button) in phone.at:
                for _ in range(leaf - 1):
                    phone.tap("page-settings-1", "next")
                phone.tap(screen, button)
                for _ in range(leaf - 1):
                    phone.tap(screen, "previous")
                if button in ("fit", "fill"):
                    layout[0] = "page-settings" if button == "fit" else "page-settings-changed"
                return
        result(False, f"{name}: no button '{button}'")

    # Rotation, while the Mac's screen is shown.
    open_settings()
    phone.shows("page-settings-1", save="settings-page")
    choose("portrait")
    result(phone.says("ORIENTATION 7"), f"{name}: Portrait asks Android for it")
    choose("landscape")
    result(phone.says("ORIENTATION 6"), f"{name}: Landscape, too")
    phone.size(phone.h, phone.w)  # as Android then does

    # Touch off: nothing of it reaches the Mac, whatever kind it is.
    choose("touch-off")
    choose("fill")
    choose("720p")
    result(wait(lambda: limits()[-1] == "1280x720", 5), f"{name}: 720p reaches the Mac while it streams")
    phone.shows("page-settings-changed-1", save="settings-page-changed")
    saved = json.load(open(file))
    result([saved[k] for k in ("rotation", "touch", "scaling", "resolution")] == ["landscape", False, "fill", "720p"], f"{name}: all of it is saved")
    phone.do("key 4")
    phone.do("key 4")
    phone.shows("streaming-fill", save="settings-fill")
    result(seen() == f"VIDEO at 0 0 {phone.w} {phone.h} shows 0 100 1000 900", f"{name}: Fill covers the window and cuts off two edges ({seen()})")

    def every_touch():
        x, y = phone.w / 2, phone.h / 2
        for command in (f"tap {x} {y}", f"down {x} {y}", f"move {x + 90} {y}", f"up {x + 90} {y}", f"hover {x} {y}", f"scroll {x} {y}", "tap 3 3"):
            phone.do(command)

    n, shown = len(mac.lines), frames()
    every_touch()
    phone.do("key 29")
    result(wait(lambda: any("Key { key_code: 29" in l for l in mac.lines[n:]), 5), f"{name}: with touch off, a keyboard still works")
    result(not pointers(n), f"{name}: with touch off, no touch, pointer or wheel reaches the Mac")
    result(wait(lambda: frames() > shown + 10, 5), f"{name}: the picture goes on")
    phone.do(f"down {phone.w / 2} {phone.h / 2}")
    phone.do("key 4")
    time.sleep(0.5)
    result(not pointers(n), f"{name}: not even the end of a touch")
    phone.do(f"up {phone.w / 2} {phone.h / 2}")
    phone.do("key 4")

    # On again: the same connection, and what is under the finger is hit.
    open_settings()
    choose("touch-on")
    choose("1080p")
    result(wait(lambda: limits()[-1] == "1920x1080", 5), f"{name}: and back to 1080p")
    back_to_the_picture()
    n = len(mac.lines)
    every_touch()
    result(wait(lambda: any("Scroll" in l for l in pointers(n)) and sum("Down" in l for l in pointers(n)) == 3, 5), f"{name}: with touch on, everything arrives")
    down = [re.search(r"x: ([\d.]+), y: ([\d.]+)", l).groups() for l in pointers(n) if "Down" in l]
    near = lambda p, x, y: abs(float(p[0]) - x) < 0.005 and abs(float(p[1]) - y) < 0.005
    result(len(down) == 3 and near(down[0], 0.5, 0.5), f"{name}: Fill: the middle is the middle ({down})")
    result(len(down) == 3 and near(down[2], 0.001, 0.102), f"{name}: Fill: the corner is the first point that is not cut off")
    open_settings()
    choose("fit")
    back_to_the_picture()
    phone.shows("streaming-later")
    result(seen() == "VIDEO at 240 0 2160 1080 shows 0 0 1000 1000", f"{name}: Fit shows all of it ({seen()})")
    n = len(mac.lines)
    phone.do("tap 243 3")
    result(wait(lambda: any("Down" in l for l in pointers(n)), 5), f"{name}: Fit: touch arrives")
    result(near(re.search(r"x: ([\d.]+), y: ([\d.]+)", pointers(n)[0]).groups(), 0.0016, 0.0028), f"{name}: Fit: the corner is the corner")
    n = len(mac.lines)
    phone.do("tap 100 500")
    time.sleep(0.5)
    result(not pointers(n), f"{name}: Fit: the black bar is not the Mac")
    result(streams() == 3 and not phone.says("Trying to reconnect", 0), f"{name}: no setting has interrupted the connection")

    # In the background and back, then a restart.
    open_settings()
    choose("touch-off")
    choose("1440p")
    result(wait(lambda: limits()[-1] == "2560x1440", 5), f"{name}: 1440p, too")
    back_to_the_picture()
    phone.do("hide")
    phone.do("show")
    n = len(mac.lines)
    every_touch()
    time.sleep(0.5)
    result(not pointers(n), f"{name}: touch stays off after leaving the app")
    phone.end()
    phone = Phone(name, w=2400, h=1080)
    result(phone.says("PhoneSettings { rotation: Landscape, touch: false, scaling: Fit, resolution: Qhd,"), f"{name}: kept over a restart")
    result(phone.says("ORIENTATION 6"), f"{name}: the rotation, too, from the start")
    phone.shows("available", 12)
    phone.tap("available", "mac")
    phone.shows("streaming-touch-off", 12, save="settings-touch-off")
    result(limits()[-1] == "2560x1440" and limits()[-2] == "2560x1440", f"{name}: and it is asked for from the start")
    n = len(mac.lines)
    every_touch()
    time.sleep(0.5)
    result(not pointers(n), f"{name}: touch is still off")
    phone.do("key 4")
    phone.do("key 4")
    phone.end()

    # A damaged file, and values from another version.
    trusted = open(os.path.join(phone.private, "no_backup", "trusted.json")).read()
    for text, expected in [
        ('{"rotation": "portr', "PhoneSettings { rotation: Auto, touch: true, scaling: Fit, resolution: FullHd,"),
        ("\0\1\2", "PhoneSettings { rotation: Auto, touch: true, scaling: Fit, resolution: FullHd,"),
        ('{"rotation": "diagonal", "touch": false, "scaling": 3}', "PhoneSettings { rotation: Auto, touch: false, scaling: Fit, resolution: FullHd,"),
    ]:
        open(file, "w").write(text)
        phone = Phone(name)
        result(phone.says(expected), f"{name}: {text!r} gives safe values")
        phone.shows("available", 12)
        phone.end()
    result(open(os.path.join(phone.private, "no_backup", "trusted.json")).read() == trusted, f"{name}: none of it touches the trusted Macs")

    # Settings that cannot be saved are used, but the user is told.
    os.remove(file)
    os.mkdir(file)
    phone = Phone(name)
    phone.shows("available", 12)
    phone.tap("available", "open-menu")
    phone.tap("page-menu", "settings")
    choose("fill")
    phone.shows("page-settings-not-saved", save="settings-not-saved")
    os.rmdir(file)
    phone.tap("page-settings-not-saved", "fit")
    phone.shows("page-settings-1")
    result(json.load(open(file))["scaling"] == "fit", f"{name}: saved once that works again")
    phone.end()
    mac.kill()


def diagnostics():
    """Read out by a screen reader, so that every value can be checked."""
    name = "diagnostics"
    phone = Phone(name, reader=1, api=29)
    lines = lambda: [l.split(" ", 5)[5] for l in phone.do("views") if l.startswith("VIEW")]
    has = lambda *facts: wait(lambda: set(facts) <= set(lines()), 5)
    phone.tap("no-mac", "open-menu")
    phone.tap("page-menu", "diagnostics")
    result(has("State: Not connected", "USB debugging: On", "Power by cable: Yes", "USB connection: No Mac can be reached", "Search: Looking for a Mac", "Trusted Macs: 0"), f"{name}: without a Mac")
    result(has("Last connected: Not available", "Last error: None since the start", "Resolution: Not available", "Shown per second: Not available", "Shown so far: Not available"), f"{name}: what is not known is not made up")
    result(has("Version: " + VERSION, "Android: 10 (API 29)"), f"{name}: the app and Android")
    phone.do("usb 0 0")
    result(has("USB debugging: Off", "Power by cable: No"), f"{name}: a change is seen by itself")
    phone.do("usb -1 -1")
    result(has("USB debugging: Not available", "Power by cable: Not available"), f"{name}: also that Android no longer says")
    phone.do("usb 1 2")
    mac = Mac(name)
    result(has("USB connection: Works", "Search: Mac found", "State: Not connected"), f"{name}: a Mac appears")
    phone.do("key 4")
    phone.do("key 4")
    get_to_know(phone, mac)
    phone.shows("streaming")
    phone.do("key 4")
    phone.tap("menu", "open-menu")
    phone.tap("page-menu-connected", "diagnostics")
    result(has("State: Connected to Test Mac", "Resolution: 1920 × 1080", "Trusted Macs: 1", "Search: Connected"), f"{name}: during a connection")
    value = lambda what: next((l.split(": ")[1].split()[0] for l in lines() if l.startswith(what)), "?")
    result(wait(lambda: value("Shown per second").isdigit(), 5), f"{name}: the rate is measured")
    time.sleep(1.5)
    before, start = int(value("Shown so far")), time.time()
    time.sleep(3)
    counted, rate = (int(value("Shown so far")) - before) / (time.time() - start), int(value("Shown per second"))
    result(rate > 0 and abs(counted - rate) <= max(12, rate * 0.5), f"{name}: the rate ({rate}) agrees with the count ({counted:.1f} per second)")
    day = time.strftime("%d %b %Y").lstrip("0")
    result(any(l.startswith(f"Last connected: {day}, ") for l in lines()), f"{name}: the time of the connection")
    everything = " ".join(lines())
    key = json.load(open(os.path.join(phone.private, "no_backup", "trusted.json")))["devices"][0]
    result(not any(secret[:8] in everything for secret in (key["public_key"], key["admission"])), f"{name}: no keys or secrets")
    mac.kill()
    phone.shows("reconnecting")
    phone.tap("reconnecting", "cancel")
    phone.tap("disconnected", "open-menu")
    phone.tap("page-menu", "diagnostics")
    result(wait(lambda: any(l.startswith("Last error: Connection lost") for l in lines()), 5), f"{name}: the last error is kept")
    result(has("Shown per second: Not available", "Resolution: Not available"), f"{name}: old values of the picture are gone")
    phone.end()


def refusals():
    name = "refusals"
    phone = Phone(name)
    mac = Mac(name)
    # The Mac says no.
    phone.shows("new")
    phone.tap("new", "mac")
    phone.render(mac.number())
    phone.shows("number")
    phone.tap("number", "matches")
    mac.answer(False)
    phone.shows("refused", save="refused-by-the-mac")
    # That cannot be dismissed, and coming back to the app does not hide it.
    result(("refused", "dismiss") not in phone.at, f"{name}: a refusal cannot be dismissed")
    phone.do("hide")
    time.sleep(0.5)
    phone.do("show")
    phone.shows("refused")
    # Asking again at once is not possible.
    phone.tap("new", "mac")
    time.sleep(5.5)
    result(sum(l.startswith("NUMBER") for l in mac.lines) == 1, f"{name}: a tap too early asks nothing")

    # The phone says no: the question disappears from the Mac.
    phone.tap("new", "mac")
    result(wait(lambda: len([l for l in mac.lines if l.startswith("NUMBER")]) == 2, 5), f"{name}: the Mac can be asked again later")
    phone.render(mac.number())
    phone.shows("number")
    phone.tap("number", "cancel")
    phone.shows("new")
    mac.answer(True)  # too late
    time.sleep(1)
    result(not mac.saw("STREAMING", 0.5), f"{name}: a late answer has no effect")
    phone.end()
    mac.kill()
    trusted = os.path.join(DATA, "mac-" + name, "trusted.json")
    result(not os.path.exists(trusted), f"{name}: nobody was remembered")


def guidance():
    """What the phone says while there is no Mac, and how messages end."""
    name = "guidance"
    phone = Phone(name)
    # The Mac app is not open, adb is missing on the Mac, or the question about
    # USB debugging waits for an answer or was refused: the phone sees no
    # difference and must not claim one.
    phone.shows("no-mac", save="guidance-no-mac")
    phone.do("usb 0 0")
    phone.shows("no-debugging", save="guidance-no-debugging")
    phone.do("usb 1 0")
    phone.shows("no-cable", save="guidance-no-cable")
    phone.do("usb -1 -1")
    phone.shows("no-mac")
    phone.do("usb 1 2")

    # The tunnel exists, but nothing answers at its other end: adb accepts the
    # connection and closes it.
    with socket.create_server(("127.0.0.1", 54321)) as s:
        s.settimeout(0.2)
        stop = threading.Event()

        def refuse():
            while not stop.is_set():
                try:
                    s.accept()[0].close()
                except TimeoutError:
                    pass

        thread = threading.Thread(target=refuse)
        thread.start()
        phone.shows("no-mac-app", save="guidance-no-mac-app")
        stop.set()
        thread.join()
    phone.shows("no-mac")

    # The Mac app starts after the phone app: allowed at last, or just opened.
    mac = Mac(name)
    get_to_know(phone, mac)
    phone.shows("streaming")
    phone.do("key 4")
    phone.tap("menu", "disconnect")
    phone.shows("ended")
    phone.tap("ended", "dismiss")
    phone.shows("available")
    time.sleep(2)
    phone.shows("available", 1)

    # The connection breaks while the list is shown.
    mac.kill()
    phone.shows("broke", save="guidance-connection-broke")
    time.sleep(2.5)
    phone.shows("broke", 1)
    mac = Mac(name)
    phone.shows("available")
    result(True, f"{name}: the old error is gone once the Mac is back")
    mac.kill()
    phone.shows("broke")
    phone.tap("broke", "dismiss")
    phone.shows("disconnected", save="guidance-disconnected")
    time.sleep(3)
    phone.shows("disconnected", 1)
    phone.do("usb 0 2")
    phone.shows("no-debugging-trusted")
    phone.end()


def identity(phone):
    """The key the app says it has, and how many Macs it trusts."""
    line = next(l for l in phone.log if "This phone is" in l)
    return line.split("This phone is ")[1].split(",")[0], int(line.split()[-1])


def storage():
    """The phone's key: kept by the Keystore, and never lost by accident."""
    name = "storage"
    start = lambda **more: Phone(name, **more)
    path = lambda f, d="no_backup": os.path.join(DATA, "phone-" + name, d, f)
    key = lambda: open(path("identity.json"), "rb").read()

    phone, mac = start(), Mac(name)
    first, _ = identity(phone)
    phone.shows("new")
    phone.tap("new", "mac")
    phone.render(mac.number())
    phone.shows("number")
    phone.tap("number", "matches")
    mac.answer(True)
    result(mac.saw("STREAMING"), f"{name}: trusted")
    phone.end()
    mac.kill()

    # An app from before kept them where Android 12 could copy them.
    for f in ("identity.json", "trusted.json"):
        open(path(f, "files"), "w").write("old")
    phone = start()
    result(identity(phone) == (first, 1), f"{name}: the same after a restart")
    result(not os.listdir(path("", "files")), f"{name}: unprotected files are removed")
    phone.end()

    saved = key()
    phone = start(keystore="locked")
    temporary, trusted = identity(phone)
    result(temporary != first and trusted == 0, f"{name}: works while the Keystore does not answer, trusting nobody")
    phone.shows("no-mac")
    phone.end()
    result(key() == saved, f"{name}: and leaves the key alone")
    phone = start()
    result(identity(phone) == (first, 1), f"{name}: all is back once the Keystore answers")
    phone.end()

    # All files on another phone, whose Keystore has another key or none.
    keystore_key = os.path.join(DATA, "phone-" + name + ".keystore")
    os.rename(keystore_key, keystore_key + "-old")
    phone = start()
    second, trusted = identity(phone)
    result(second != first and trusted == 0, f"{name}: files copied to another phone give it a new key and no trust")
    phone.end()
    open(path("identity.json"), "wb").write(saved)
    phone = start()
    third, trusted = identity(phone)
    result(third not in (first, second) and trusted == 0, f"{name}: also if it has a key of its own")
    phone.end()

    open(path("identity.json"), "w").write("{ damaged")
    phone = start()
    fourth, trusted = identity(phone)
    result(fourth != third and trusted == 0, f"{name}: a damaged file is replaced")
    phone.end()
    phone = start()
    result(identity(phone)[0] == fourth, f"{name}: by one that lasts")
    phone.end()
    phone = start(keystore="invalid")
    fifth, _ = identity(phone)
    phone.end()
    result(fifth != fourth and b"private_key" not in key(), f"{name}: an invalidated Keystore key is replaced")
    phone = start()
    result(identity(phone)[0] == fifth, f"{name}: for good")
    phone.end()

    # A phone without a working Keystore: still private, sealed when possible.
    shutil.rmtree(path("")); os.remove(keystore_key)
    phone = start(keystore="none")
    plain, _ = identity(phone)
    phone.end()
    result(os.stat(path("identity.json")).st_mode & 0o777 == 0o600, f"{name}: without a Keystore the file is at least private")
    phone = start()
    result(identity(phone)[0] == plain and b"private_key" not in key(), f"{name}: and sealed as soon as there is one")
    phone.end()


def changes():
    name = "changes"
    phone = Phone(name, w=1920, h=1080)
    mac = Mac(name)
    get_to_know(phone, mac)
    phone.shows("streaming", save="special-video-fills-the-screen")

    # The Mac no longer trusts the phone when it comes back.
    mac.kill()
    phone.shows("reconnecting")
    os.remove(os.path.join(DATA, "mac-" + name, "trusted.json"))
    mac = Mac(name)
    time.sleep(2)
    result(not any("STREAMING" in l or "NUMBER" in l for l in mac.lines), f"{name}: a revoked phone gets nothing and does not ask by itself")
    phone.tap("new", "mac")
    phone.render(mac.number())
    phone.shows("number")
    phone.tap("number", "matches")
    mac.answer(True)
    phone.shows("streaming")
    phone.do("key 4")
    phone.tap("menu", "disconnect")
    phone.shows("ended")

    # Another Mac with the same name is another Mac.
    mac.kill()
    other = Mac("other")
    phone.shows("two-macs", save="special-two-macs")
    phone.tap("two-macs", "mac")
    result(wait(lambda: any(l.startswith("NUMBER") for l in other.lines), 5), f"{name}: another Mac of the same name must be confirmed, too")
    phone.do("key 4")
    other.kill()
    phone.end()

    # The Mac app hangs: connecting can be stopped.
    mac = Mac(name)
    phone = Phone(name, w=1920, h=1080)
    phone.shows("available")
    os.kill(mac.p.pid, signal.SIGSTOP)
    phone.tap("available", "mac")
    phone.shows("connecting", save="special-connecting")
    phone.tap("connecting", "cancel")
    result(phone.says("Cancelled"), f"{name}: connecting can be cancelled")
    os.kill(mac.p.pid, signal.SIGCONT)
    mac.kill()

    # The Mac sends no picture, for example without permission.
    mac = Mac(name, pictures=False)
    phone.shows("available", 12)
    phone.tap("available", "mac")
    phone.shows("waiting", save="special-waiting")
    phone.shows("no-picture", 12, save="special-no-picture")
    phone.tap("waiting", "disconnect")
    phone.shows("ended")

    # Forget the Mac: it must be confirmed again.
    phone.tap("available", "options")
    phone.shows("forget", save="special-forget")
    phone.tap("forget", "forget")
    phone.tap("new", "mac")
    result(wait(lambda: any(l.startswith("NUMBER") for l in mac.lines), 5), f"{name}: a forgotten Mac must be confirmed again")
    phone.do("key 4")
    # Hidden, the app does not stay connected.
    phone.do("hide")
    time.sleep(1)
    log = lambda: open(os.path.join(OUT, "mac.txt"), errors="replace").read().count("Connection ended")
    before = log()
    time.sleep(3)
    result(log() == before, f"{name}: a hidden app leaves the Mac alone")
    phone.do("show")
    mac.kill()
    phone.end()


def first_sizes():
    """Android 15 made a window of 1x1 at first, Android 9 one without the
    space of the navigation bar."""
    for name, w, h in (("tiny", 1, 1), ("bars", 2274, 1080)):
        phone = Phone(name, w=w, h=h)
        result(phone.says(f"Window {w}x{h}"), f"{name}: starts with a window of {w}x{h}")
        phone.size(2400, 1080)
        phone.shows("no-mac")
        phone.end()


def system_bars():
    """The navigation bar stays away, although Android 9 and 10 now and then
    forget that it should. A user can bring it back by swiping; Android keeps
    the flags then, so there is nothing to see here."""
    name = "system bars"
    phone = Phone("bars-hidden")
    phone.shows("no-mac")

    def state(change=""):
        line = next(l for l in phone.do(f"bars {change}") if l.startswith("BARS"))
        flags, wishes, looks = map(int, line.split()[2::2])
        return flags & 6 == 6, wishes, looks

    message = "Android showed the system bars again"
    messages = lambda: sum(message in l for l in phone.log)
    result(state()[0], f"{name}: hidden from the start")
    result(messages() == 0, f"{name}: which is nothing to report")

    before = state()
    time.sleep(3.2)
    hidden, wishes, looks = state()
    result(hidden and wishes == before[1] and 2 <= looks - before[2] <= 4, f"{name}: only looked at while nothing happens, once per second")

    # What a late report of the system UI does on Android 9.
    result(not state("take")[0], f"{name}: Android 9 takes the flags away")
    result(wait(lambda: state()[0], 2.5), f"{name}: the navigation bar goes away again by itself")
    result(messages() == 1, f"{name}: and the log says so")
    state("take")
    result(wait(lambda: state()[0], 2.5), f"{name}: also the next time")

    # Another window in front, such as the notifications, decides itself.
    phone.do("focus 0")
    _, wishes, looks = state("take")
    time.sleep(2.5)
    hidden, *now = state()
    result(not hidden and now == [wishes, looks], f"{name}: left alone under another window")
    phone.do("focus 1")
    result(state()[0], f"{name}: hidden at once when the focus comes back")

    # Paused without losing the focus, and resumed without getting it again.
    phone.do("pause")
    _, wishes, looks = state("take")
    time.sleep(2.5)
    hidden, *now = state()
    result(not hidden and now == [wishes, looks], f"{name}: left alone while paused")
    phone.do("resume")
    result(state()[0], f"{name}: hidden at once on resuming")
    phone.do("hide")
    result(not state()[0], f"{name}: the home screen shows them")
    phone.do("show")
    result(state()[0], f"{name}: hidden at once when the app is opened again")

    # A divided screen: Android insists on the bars, so do not fight.
    _, wishes, _ = state("insist")
    said = messages()
    state("take")
    time.sleep(9)
    more = state()[1] - wishes
    result(2 <= more <= 5, f"{name}: asks less and less often while Android insists on them ({more} times in 9 s)")
    result(messages() - said == more, f"{name}: every time is in the log")
    state("allow")
    result(wait(lambda: state()[0], 9), f"{name}: hidden once Android allows it")
    phone.do("focus 0")
    phone.do("focus 1")  # back to looking every second

    # Errors are reported, once, and are not the end of it.
    state("broken")
    state("take")
    result(phone.says("Android refused to hide the system bars", 3), f"{name}: an error is reported")
    time.sleep(3.5)
    result(sum("refused to hide" in l for l in phone.log) == 1, f"{name}: once")
    phone.shows("no-mac")
    state("allow")
    result(wait(lambda: state()[0], 9), f"{name}: hidden after the error is gone")
    phone.end()


def screen_reader():
    name = "screen reader"
    phone = Phone("reader", reader=1)
    views = lambda: [l for l in phone.do("views") if l.startswith("VIEW")]
    result(wait(lambda: any("USB data cable" in l for l in views()), 5), f"{name}: says what to do")
    mac = Mac("reader")
    result(phone.says("SAYS Test Mac is available"), f"{name}: a new Mac is read out")
    result(wait(lambda: any(l.endswith("Test Mac, Available, not trusted yet, button") for l in views()), 5), f"{name}: the Mac is described")
    line = next(l for l in views() if "Test Mac" in l)
    x, y, w, h = map(int, line.split()[1:5])
    mx, my = map(int, phone.at["new", "mac"])
    result(abs(mx - x - w / 2) < 3 and abs(my - y - h / 2) < 3, f"{name}: the description lies on the button")
    phone.do(f"hover {x + 5} {y + 5}")
    result(phone.says("EXPLORES Test Mac"), f"{name}: exploring by touch finds it")
    phone.tap("new", "mac")
    number = " ".join(mac.number())
    result(phone.says(f"SAYS Does the Mac show the number {number}?"), f"{name}: the number is read out digit by digit")
    phone.tap("number", "matches")
    result(phone.says("SAYS Now click Allow on the Mac"), f"{name}: the next step is read out")
    mac.answer(True)
    result(phone.says("SAYS Connected to Test Mac"), f"{name}: the connection is read out")
    result(wait(lambda: any("Disconnect, button" in l for l in views()) and len(views()) <= 3, 5), f"{name}: old controls are gone")
    mac.kill()
    result(phone.says("SAYS Connection lost. Reconnecting."), f"{name}: a lost connection is read out")
    phone.end()
    phone = Phone("no-reader")
    phone.shows("no-mac")
    result(not [l for l in phone.do("views") if l.startswith("VIEW")], "without a screen reader no views are made")
    phone.end()


with socket.socket() as s:
    if s.connect_ex(("127.0.0.1", 54321)) == 0:
        sys.exit("FAIL  another program uses port 54321, for example SideScreen or an earlier test")
def sound():
    """The Mac's sound is asked for, played, turned down, stopped and resumed."""
    name = "sound"
    phone, mac = Phone(name), Mac(name)
    get_to_know(phone, mac)
    phone.shows("streaming")
    phone.known.update(RENDER_SHOWN="1920x1080@30", RENDER_SOUND="playing")
    phone.render()
    count = lambda what: sum(what in l for l in phone.log)
    result(mac.saw("WISHES audio=true mode=mac desktop=0x0 fps=0"), f"{name}: sound is wished for, and the Mac's choice of screen")
    result(mac.saw("SOUND started"), f"{name}: the Mac captures")
    result(phone.says("SOUND level 10000"), f"{name}: it is played at full volume")

    def choose(button, layout="page-settings"):
        for leaf in range(1, 13):
            screen = f"{layout}-{leaf}"
            if (screen, button) in phone.at:
                for _ in range(leaf - 1):
                    phone.tap("page-settings-1", "next")
                phone.tap(screen, button)
                for _ in range(leaf - 1):
                    phone.tap(screen, "previous")
                return
        result(False, f"{name}: no button '{button}'")

    phone.do("key 4")
    phone.tap("menu", "open-menu")
    phone.tap("page-menu-connected", "settings")
    choose("quieter")
    result(phone.says("SOUND level 8100"), f"{name}: quieter")
    n = len(phone.log)
    choose("mute")
    result(wait(lambda: any(l.endswith("SOUND level 0") for l in phone.log[n:]), 5), f"{name}: muted")
    choose("mute")  # the same button, which now says Unmute
    result(wait(lambda: any("SOUND level 8100" in l for l in phone.log[n:]), 5), f"{name}: muted and heard again")
    stops = sum("SOUND stopped" in l for l in mac.lines)
    choose("audio-off")
    result(wait(lambda: sum("SOUND stopped" in l for l in mac.lines) > stops, 5), f"{name}: off stops the capture")
    result(wait(lambda: count("SOUND closed") == 1, 8), f"{name}: and gives the output back")
    choose("audio-on", "page-settings-silent")
    result(wait(lambda: count("SOUND open") == 2, 8), f"{name}: on again plays again")
    streams = sum("STREAMING" in l for l in mac.lines)
    choose("extend")
    result(mac.saw("mode=extend desktop=1920x1080"), f"{name}: Extend asks for a desktop of its own")
    result(wait(lambda: sum("STREAMING" in l for l in mac.lines) == streams + 1, 5), f"{name}: the picture starts anew")
    choose("as-on-mac")
    phone.do("key 4")
    phone.do("key 4")

    opened, closed = count("SOUND open"), count("SOUND closed")
    phone.do("hide")
    result(wait(lambda: count("SOUND closed") > closed, 5), f"{name}: quiet while the app is not on screen")
    phone.do("show")
    result(wait(lambda: count("SOUND open") > opened, 5), f"{name}: and back with it")

    closed = count("SOUND closed")
    mac.kill()
    result(wait(lambda: count("SOUND closed") > closed, 8), f"{name}: the cable pulled: the output is closed")
    mac = Mac(name)
    result(mac.saw("SOUND started", 15), f"{name}: reconnected, the sound comes back")
    result(wait(lambda: count("SOUND open") > opened + 1, 8), f"{name}: and is played")
    phone.end()
    mac.kill()

    # A Mac that cannot capture: no output is opened, and it is said.
    phone, mac = Phone(name), Mac(name, deaf=True)
    phone.shows("available", 12)
    phone.tap("available", "mac")
    result(phone.says("This test Mac has no sound.", 8), f"{name}: the reason arrives")
    time.sleep(0.5)
    result(not phone.says("SOUND open", 0), f"{name}: nothing pretends to play")
    phone.end()
    mac.kill()


def sizes():
    """A picture size that the decoder cannot play is not asked for twice."""
    name = "sizes"
    big = dict(screen=(3840, 2160), fit=True)

    def limits(mac):
        return [l.split()[1] for l in mac.lines if l.startswith("LIMIT")]

    def visit(decoder):
        """Start the app with this setting and decoder, and tap the Mac."""
        phone = Phone(name)
        phone.do(f"decoder {decoder}")
        phone.shows("available", 12)
        phone.tap("available", "mac")
        return phone

    def played(phone, size, seconds=15):
        result(phone.says(f"Decoder ready: {size} ", seconds), f"{name}: {size} plays")

    def stored():
        path = os.path.join(DATA, "phone-" + name, "no_backup", "sizes.json")
        return json.load(open(path)) if os.path.exists(path) else {}

    def settings(resolution, mode="mac"):
        with open(os.path.join(DATA, "phone-" + name, "no_backup", "settings.json"), "w") as f:
            json.dump({"resolution": resolution, "mode": mode, "audio": False}, f)
        os.chmod(f.name, 0o600)  # as the app keeps it

    # Trust first, at the usual size.
    phone, mac = Phone(name), Mac(name, **big)
    get_to_know(phone, mac)
    played(phone, "1920x1080")
    result(wait(lambda: stored().get("confirmed") == {"width": 1920, "height": 1080}, 5), f"{name}: a size is confirmed by a picture")
    phone.end()
    mac.kill()

    # 4K fails: back to the size that worked, by itself.
    settings("4K")
    mac = Mac(name, **big)
    phone = visit(1920)
    played(phone, "1920x1080")
    result(limits(mac) == ["3840x2160", "1920x1080"], f"{name}: 4K is asked for once, then what worked ({limits(mac)})")
    result(not phone.says("Decoder ready: 3840x2160 ", 0), f"{name}: 4K was never ready")
    result(stored()["failed"] == [{"width": 3840, "height": 2160}], f"{name}: and remembered as failed")
    # The cable pulled: the same size again.
    mac.kill()
    mac = Mac(name, **big)
    result(wait(lambda: limits(mac), 20), f"{name}: it reconnects")
    result(limits(mac) == ["1920x1080"], f"{name}: without trying 4K again ({limits(mac)})")
    phone.end()
    mac.kill()

    # A new start of the app remembers it, too.
    mac = Mac(name, **big)
    phone = visit(1920)
    played(phone, "1920x1080")
    result(limits(mac) == ["1920x1080"], f"{name}: remembered after a restart ({limits(mac)})")
    phone.end()
    mac.kill()

    # A desktop of its own has the size of the picture that can be played.
    os.remove(os.path.join(DATA, "phone-" + name, "no_backup", "sizes.json"))
    settings("1440p", "extend")
    mac = Mac(name, **big)
    phone = visit(1920)
    played(phone, "1920x1080")
    result(mac.saw("mode=extend desktop=2560x1440"), f"{name}: the wished desktop first")
    result(mac.saw("mode=extend desktop=1920x1080"), f"{name}: then one that can be played")
    result([l for l in mac.lines if l.startswith("PICTURE")][-1] == "PICTURE 1920x1080", f"{name}: picture and desktop agree")
    phone.end()
    mac.kill()

    # Nothing but 720p works: step by step.
    os.remove(os.path.join(DATA, "phone-" + name, "no_backup", "sizes.json"))
    settings("1440p")
    mac = Mac(name, **big)
    phone = visit(1280)
    played(phone, "1280x720", 30)
    result(limits(mac) == ["2560x1440", "1920x1080", "1280x720"], f"{name}: 1440p, 1080p, 720p ({limits(mac)})")
    phone.end()
    mac.kill()

    # The decoder cannot be set up at all: stop, and say it.
    os.remove(os.path.join(DATA, "phone-" + name, "no_backup", "sizes.json"))
    mac = Mac(name, **big)
    phone = visit(0)
    result(wait(lambda: len(limits(mac)) == 3, 30), f"{name}: each size once")
    time.sleep(4)
    result(limits(mac) == ["2560x1440", "1920x1080", "1280x720"], f"{name}: and then no further attempt ({limits(mac)})")
    result("confirmed" not in stored(), f"{name}: nothing is marked as working")
    phone.shot()
    os.replace(os.path.join(OUT, "now.ppm"), os.path.join(OUT, "sizes-nothing-left.ppm"))
    n = len(limits(mac))
    phone.tap("available", "mac")
    time.sleep(2)
    result(len(limits(mac)) == n, f"{name}: a tap does not try a failed size either")
    phone.end()
    mac.kill()


def confirmation():
    """The API 33 callback, looked up with dlsym. Android 9 to 12 never look it
    up at all, and a phone of 33 or newer whose NDK lacks it must still work on
    the weaker evidence alone. Neither may ever be told a picture was confirmed."""
    name = "confirmation"
    symbol = "AMediaCodec_setOnFrameRenderedCallback"
    fallback = lambda api: f"Frame-rendered confirmation: not available (API {api})"
    for api in (28, 29, 32, 33, 35):
        phone = Phone(f"{name}-{api}", api=api)
        mac = Mac(f"{name}-{api}")
        get_to_know(phone, mac)
        phone.shows("streaming")
        looked_up = any(l == "DLSYM " + symbol for l in phone.log)
        if api >= 33:
            result(looked_up, f"{name}: API {api} looks the callback up")
            result(phone.says("Frame-rendered confirmation: available", 0.5), f"{name}: API {api} gets the strong signal")
            result(phone.says("RENDERED CALLBACK set", 0.5), f"{name}: API {api} registers it")
            result(not phone.says(fallback(api), 0.5), f"{name}: API {api} does not fall back")
        else:
            result(not looked_up, f"{name}: API {api} never looks it up, so it cannot be missing there")
            result(phone.says(fallback(api), 0.5), f"{name}: API {api} has no strong signal")
            result(not phone.says("RENDERED CALLBACK set", 0.5), f"{name}: API {api} registers nothing")
        result(not phone.says("Frame-rendered confirmation: available", 0.5) if api < 33 else True, f"{name}: API {api} never claims one below 33")
        phone.shows("streaming-later")
        mac.kill()
        if api >= 33:
            # Giving up on the Mac ends the session, and with it the decoder.
            phone.shows("reconnecting")
            phone.tap("reconnecting", "cancel")
            result(wait(lambda: any(l == "RENDERED CALLBACK cleared" for l in phone.log), 5), f"{name}: API {api} clears it again when the decoder ends")
        phone.end()

    # The NDK of this phone lacks the symbol, at an API that would ask for it.
    # The lookup returns NULL, nothing is registered, and the picture still works.
    phone = Phone(f"{name}-missing", api=33, hide_callback=True)
    mac = Mac(f"{name}-missing")
    get_to_know(phone, mac)
    phone.shows("streaming")
    result(any(l == "DLSYM " + symbol for l in phone.log), f"{name}: a missing symbol is looked up, and not assumed")
    result(phone.says(fallback(33), 0.5), f"{name}: a missing symbol gives no strong signal")
    result(not phone.says("RENDERED CALLBACK set", 0.5), f"{name}: and nothing is registered")
    result(not phone.says("Frame-rendered confirmation: available", 0.5), f"{name}: never a false confirmation")
    result(not phone.says("could not ask for frame-rendered", 0.5), f"{name}: no error from a missing symbol")
    phone.shows("streaming-later")
    mac.kill()
    phone.end()
    result("ENDED CLEANLY" in phone.log, f"{name}: shuts down cleanly without the callback")

    # Nothing in the app may need the symbol at load time: a phone lacking it
    # must not fail to start, so no link to it may be left in the binary.
    undefined = subprocess.run(["nm", "-D", "--undefined-only", APP], capture_output=True, text=True).stdout
    result("OnFrameRendered" not in undefined, f"{name}: the library does not link the API 33 callback")
    result(subprocess.run(["nm", "-D", "--undefined-only", APP], capture_output=True).returncode == 0, f"{name}: the library can be read")
    result("dlsym" in undefined, f"{name}: the callback is found with dlsym, which is what makes this safe")


shutil.rmtree(DATA, ignore_errors=True)
open(os.path.join(OUT, "mac.txt"), "w").close()
whole_visit("portrait", w=1080, h=2400)
whole_visit("landscape", w=2400, h=1080)
whole_visit("small-large-text", w=720, h=1280, density=2.0, font=1.3, cutout=(0, 48, 0, 0))
pages("pages", w=1080, h=2400)
pages("pages-large-text", w=720, h=1280, density=2.0, font=1.3)
settings()
sound()
sizes()
confirmation()
diagnostics()
refusals()
guidance()
storage()
changes()
first_sizes()
system_bars()
screen_reader()
for directory, _, files in os.walk(DATA):
    for f in files:
        path = os.path.join(directory, f)
        name = os.path.relpath(path, DATA)
        if ".keystore" in name:
            continue  # not the app's; Android keeps these keys itself
        result(os.stat(path).st_mode & 0o777 == 0o600, f"{name} is private")
        if name.startswith("phone-") and os.sep in name:
            result(os.sep + "no_backup" + os.sep in name, f"{name} is not backed up")
            result(b"private_key" not in open(path, "rb").read(), f"{name} has no readable key")
print(f"{failures} failures")
sys.exit(failures > 0)
