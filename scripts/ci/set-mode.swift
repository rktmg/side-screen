// Change the main display to another resolution, for this login session.
import CoreGraphics
import Foundation

let id = CGMainDisplayID()
guard let current = CGDisplayCopyDisplayMode(id),
      let modes = CGDisplayCopyAllDisplayModes(id, nil) as? [CGDisplayMode] else {
    print("cannot read display modes")
    exit(2)
}
let other = modes.first {
    $0.isUsableForDesktopGUI() && $0.pixelWidth >= 640
        && ($0.pixelWidth != current.pixelWidth || $0.pixelHeight != current.pixelHeight)
}
guard let mode = other else {
    print("ONLY ONE MODE \(current.pixelWidth)x\(current.pixelHeight)")
    exit(3)
}
print("\(current.pixelWidth)x\(current.pixelHeight) -> \(mode.pixelWidth)x\(mode.pixelHeight)")
let status = CGDisplaySetDisplayMode(id, mode, nil)
// The mode is reset when this program ends, so stay for a while.
if status == .success { sleep(8) }
exit(status == .success ? 0 : 1)
