// A window over the whole main screen that prints every mouse and keyboard
// event it receives. Used to check what SideScreen really injects.
import AppKit

setvbuf(stdout, nil, _IOLBF, 0)

final class Logger: NSView {
    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    func mouse(_ name: String, _ e: NSEvent) {
        let p = e.locationInWindow
        let x = p.x / bounds.width, y = 1 - p.y / bounds.height
        print(String(format: "%@ %.3f %.3f clicks=%d", name, x, y, e.clickCount))
    }
    override func mouseDown(with e: NSEvent) { mouse("DOWN", e) }
    override func mouseUp(with e: NSEvent) { mouse("UP", e) }
    override func mouseDragged(with e: NSEvent) { mouse("DRAG", e) }
    override func scrollWheel(with e: NSEvent) { print(String(format: "SCROLL %.1f", e.scrollingDeltaY)) }

    func key(_ name: String, _ e: NSEvent) {
        let m = e.modifierFlags
        print("\(name) code=\(e.keyCode) shift=\(m.contains(.shift)) command=\(m.contains(.command)) characters=\(e.characters?.debugDescription ?? "")")
    }
    override func keyDown(with e: NSEvent) { key("KEYDOWN", e) }
    override func keyUp(with e: NSEvent) { key("KEYUP", e) }
    // Command combinations arrive here instead of keyDown. AppKit also asks
    // here about arrow keys, which then continue to keyDown.
    override func performKeyEquivalent(with e: NSEvent) -> Bool {
        guard e.modifierFlags.contains(.command) else { return false }
        key("SHORTCUT", e)
        return true
    }
}

final class Window: NSWindow {
    override var canBecomeKey: Bool { true }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let screen = NSScreen.screens[0].frame
let window = Window(contentRect: screen, styleMask: .borderless, backing: .buffered, defer: false)
let view = Logger(frame: screen)
window.contentView = view
window.level = .screenSaver
window.backgroundColor = .darkGray
window.makeKeyAndOrderFront(nil)
window.makeFirstResponder(view)
app.activate(ignoringOtherApps: true)
print("READY")
app.run()
