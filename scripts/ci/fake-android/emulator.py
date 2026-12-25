#!/usr/bin/env python3
"""Stands in for `adb` and an emulator, with the real app code on the phone of
android.c, so that test-android.sh itself can be tested on Linux.

    emulator.py serve DIRECTORY PHONE APP API TROUBLE    the emulator
    adb ...                                              (a link to this file)

TROUBLE is what goes wrong, see test-the-emulator-test.sh. This proves things
about the test script, not about Android."""
import ctypes, io, json, os, re, shutil, signal, socket, subprocess, sys, threading, time

SOCKET = os.environ.get("FAKE_EMULATOR", "/tmp/fake-emulator.socket")


def ask(arguments):
    with socket.socket(socket.AF_UNIX) as s:
        try:
            s.connect(SOCKET)
        except OSError:
            return 1, b"no devices\n"
        s.sendall(json.dumps(arguments).encode() + b"\n")
        data = b"".join(iter(lambda: s.recv(1 << 16), b""))
    return data[0], data[1:]


class Phone:
    def __init__(self, directory, phone, app, api, trouble):
        self.directory, self.command, self.api, self.trouble = directory, [phone, app, os.path.join(directory, "phone")], int(api), trouble
        self.size, self.p, self.starts, self.log, self.log_start, self.frames = (1080, 2400), None, 0, [], 0, None
        self.held_upright, self.wish = True, 10
        self.root, self.gone_until, self.tunnel = False, 0, True
        for d in ("files", "no_backup"):
            os.makedirs(os.path.join(directory, "phone", d))

    def running(self):
        return self.p is not None and self.p.poll() is None

    def say(self, line):
        pid = self.p.pid if self.p else 1
        self.log.append(f"12-24 00:00:00.000 {pid:5} {pid:5} " + line)

    def read(self, pipe, answers):
        for line in pipe:
            line = line.decode(errors="replace").rstrip()
            if line.startswith("ORIENTATION"):
                self.wish = int(line.split()[1])
                threading.Timer(0.3, self.turn).start()  # not here: `do` needs this thread
            m = re.match(r"\[(\w)\w+\] (.*)", line)
            self.say(f"{m[1]} SideScreen: {m[2]}") if m else answers.append(line)

    def do(self, command):
        if not self.running():
            return []
        n = len(self.answers)
        try:
            self.p.stdin.write((command + "\n").encode())
            self.p.stdin.flush()
        except (BrokenPipeError, ValueError):
            return []  # ended meanwhile
        end = time.time() + 10
        while time.time() < end and self.running() and "OK " + command.split()[0] not in self.answers[n:]:
            time.sleep(0.01)
        return self.answers[n:]

    def turn(self):
        """The window as it is held, unless the app wishes otherwise."""
        short, long = sorted(self.size)
        upright = {6: False, 7: True}.get(self.wish, self.held_upright)
        size = (short, long) if upright else (long, short)
        if size != self.size:
            self.size = size
            self.resize()

    def resize(self):
        self.do("size %d %d" % self.size)

    def start(self):
        if self.running():
            return self.do("show")
        self.starts += 1
        self.answers = []
        self.p = subprocess.Popen(self.command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        for pipe in (self.p.stdout, self.p.stderr):
            threading.Thread(target=self.read, args=(pipe, self.answers), daemon=True).start()
        self.do(f"api {self.api}")
        cold = self.starts > 1  # the first start is an ordinary one
        w, h = self.size
        first = {"tiny window": (1, 1), "stuck window": (1, 1) if cold else (w, h), "bars at first": (w - 126, h) if w > h else (w, h - 126)}
        self.do("size %d %d" % first.get(self.trouble, self.size))
        self.do("start")
        if self.trouble == "bars come back":
            threading.Timer(2.0, self.do, ("bars take",)).start()
        if self.trouble in ("tiny window", "bars at first"):
            threading.Timer(2.5, self.resize).start()

    def stop(self, how=signal.SIGKILL):
        if self.running():
            self.p.send_signal(how)
            self.p.wait()
            try:
                self.p.stdin.close()
            except BrokenPipeError:
                pass

    def cut_connections(self):
        """End the app's TCP connections, as adb does when it goes away."""
        if not self.running():
            return
        directory = f"/proc/{self.p.pid}/fd"
        process = os.pidfd_open(self.p.pid)
        for fd in os.listdir(directory):
            try:
                if not os.readlink(f"{directory}/{fd}").startswith("socket:"):
                    continue
                copy = ctypes.CDLL(None, use_errno=True).syscall(438, process, int(fd), 0)  # pidfd_getfd
                if copy >= 0:
                    with socket.socket(fileno=copy) as s:
                        s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
        os.close(process)

    def restart_adb(self):
        """`adb root`: for a while nothing answers, and the tunnels are gone."""
        self.root, self.tunnel = True, False
        self.gone_until = time.time() + (1e9 if self.trouble == "no way back" else 4)

        def without_tunnel():
            while not self.tunnel:
                self.cut_connections()
                time.sleep(0.2)

        threading.Thread(target=without_tunnel, daemon=True).start()

    def screenshot(self):
        import numpy
        from PIL import Image

        path = os.path.join(self.directory, "now.ppm")
        self.do("shot " + path)
        try:
            shot = numpy.array(Image.open(path).convert("RGB"))
        except OSError:
            return None
        # The stand-in for the decoder makes plain blue pictures. Show there
        # what a real one would.
        blue = (shot == (40, 90, 140)).all(axis=2)
        if blue.mean() > 0.1:
            if self.frames is None:
                video = os.path.join("test-output", "video.h264")
                raw = subprocess.run(["ffmpeg", "-v", "error", "-i", video, "-vf", "scale=960:540", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"], capture_output=True).stdout
                self.frames = numpy.frombuffer(raw, "uint8").reshape(-1, 540, 960, 3)
            ys, xs = numpy.where(blue)
            y0, y1, x0, x1 = ys.min(), ys.max() + 1, xs.min(), xs.max() + 1
            frame = self.frames[int(time.time() * 30) % len(self.frames)]
            frame = numpy.array(Image.fromarray(frame).resize((int(x1 - x0), int(y1 - y0))))
            part = shot[y0:y1, x0:x1]
            part[blue[y0:y1, x0:x1]] = frame[blue[y0:y1, x0:x1]]
        if self.api <= 29 and not self.bar_flags() & 2:
            shot = numpy.array(self.navigation_bar(Image.fromarray(shot)))
        out = io.BytesIO()
        Image.fromarray(shot).save(out, "PNG", compress_level=1)
        return out.getvalue()

    def bar_flags(self):
        line = next((l for l in self.do("bars") if l.startswith("BARS")), "BARS flags 0")
        return int(line.split()[2])

    def navigation_bar(self, shot):
        """As Android 9 draws it over the app: 48 dp wide, with three buttons."""
        from PIL import ImageDraw

        w, h = shot.size
        draw = ImageDraw.Draw(shot)
        draw.rectangle((w - 126, 0, w, h) if w > h else (0, h - 126, w, h), fill=(0, 0, 0))
        for i in (1, 2, 3):
            x, y = (w - 63, h * i / 4 + (i - 2) * 30) if w > h else (w * i / 4 + (i - 2) * 30, h - 63)
            draw.ellipse((x - 20, y - 20, x + 20, y + 20), outline=(255, 255, 255), width=5)
        return shot

    def adb(self, a):
        """Returns the output, or None if the command fails."""
        if a[0] == "shell":
            a = " ".join(a[1:]).split()
        if self.trouble == "lost emulator" and self.starts > 1:
            return None
        text = " ".join(a)
        if time.time() < self.gone_until:
            if a[0] != "wait-for-device":
                return None
            time.sleep(min(self.gone_until - time.time(), 20))
        if a[0] == "root":
            if self.trouble == "no root":
                return "adbd cannot run as root in production builds\n"
            if self.root:
                return "adbd is already running as root\n"
            self.restart_adb()
            return "restarting adbd as root\n"
        if a[0] == "reverse":
            self.tunnel = True
            return ""
        if text == "id -u":
            return "0\n" if self.root else "2000\n"
        if a[0] == "devices":
            return "List of devices attached\nemulator-5554 device\n"
        if self.root and self.trouble == "no second start" and text.startswith("am start"):
            return "Error: Activity not started\n"
        if text in ("logcat -d -s SideScreen", "dumpsys window displays") and self.trouble == "slow emulator" and self.starts == 1 and self.frames is not None:
            time.sleep(17)  # as on Android 9 in the CI while it showed the video
        if text == "logcat -d -s SideScreen; dumpsys window displays":
            log, displays = (self.adb(part.split()) for part in text.split("; "))
            return log + displays
        if a[0] in ("kill-server", "install", "wait-for-device", "settings", "true"):
            return ""
        if a[0] == "getprop":
            return {"sys.boot_completed": "1", "ro.build.version.release": {28: "9", 29: "10", 35: "15"}[self.api], "ro.product.model": "Fake phone", "ro.build.version.sdk": str(self.api)}[a[1]] + "\r\n"
        if a[0] == "pull":
            shutil.copy("/system/fonts/Roboto-Regular.ttf", a[-1])
            return ""
        if a[0] == "logcat":
            if "-c" in a:
                self.log_start = len(self.log)
                return ""
            return "".join(l + "\n" for l in self.log[self.log_start :] if "-s" not in a or " SideScreen: " in l)
        if text.startswith("emu rotate"):
            self.held_upright = not self.held_upright
            self.turn()
            return ""
        if text.startswith("am start"):
            self.start()
            return "Starting: Intent\n"
        if text.startswith("am force-stop"):
            self.stop()
            return ""
        if text.startswith("am broadcast") or text.startswith("for i in"):
            return ""
        if a[0] == "input" and a[1] == "tap":
            self.do(f"tap {a[2]} {a[3]}")
            return ""
        if a[0] == "input" and a[1] == "swipe":
            self.do(f"down {a[2]} {a[3]}"); self.do(f"move {a[4]} {a[5]}"); self.do(f"up {a[4]} {a[5]}")
            return ""
        if a[0] == "input" and a[1] == "keyevent":
            if a[2] != "82" and self.running():
                self.do("hide" if a[2] == "3" else f"key {a[2]}")
            return ""
        if text == "dumpsys window displays":
            return "  Display: mDisplayId=0\r\n    init=1080x2400 420dpi cur=%dx%d app=1080x2274\r\n" % self.size
        if text == "dumpsys window":
            return "  mCurrentFocus=Window{1 u0 com.sidescreen.client/android.app.NativeActivity}\r\n    mLastSystemUiFlags=0x%x\r\n" % self.bar_flags()
        if text.startswith("cmd statusbar"):
            self.do("focus " + str(int(a[2] == "collapse")))
            return ""
        if text.startswith("service call window"):
            if not self.root:
                return None
            if a[-1] == "0":
                self.do("bars take")
                if self.trouble == "connection error":
                    self.cut_connections()
            return "Result: Parcel(00000000    '....')\n"
        if text == "exec-out screencap -p":
            return self.screenshot()
        if a[0] == "pidof":
            return f"{self.p.pid}\n" if self.running() else None
        if text.startswith("kill -SEGV"):
            self.stop(signal.SIGSEGV)
            self.say("F libc    : Fatal signal 11 (SIGSEGV), code 0 (SI_USER) in tid 4000 (descreen.client)")
            return ""
        sys.exit(f"the stand-in for adb does not know: {text}")


def serve(*arguments):
    phone = Phone(*arguments)
    with socket.socket(socket.AF_UNIX) as s:
        s.bind(SOCKET)
        s.listen()
        while True:
            c, _ = s.accept()
            with c:
                out = phone.adb(json.loads(c.makefile().readline()))
                try:
                    c.sendall(b"\1" if out is None else b"\0" + (out if isinstance(out, bytes) else out.encode()))
                except BrokenPipeError:
                    pass  # `timeout` has ended the caller


if __name__ == "__main__":
    if sys.argv[1] == "serve":
        serve(*sys.argv[2:])
    code, output = ask(sys.argv[1:])
    sys.stdout.buffer.write(output)
    sys.exit(code)
