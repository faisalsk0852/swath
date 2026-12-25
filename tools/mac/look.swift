// Eyes for desktops.sh.
//   look windows <process id>        the windows of a process that are on the desktop in front: width, height, how solid
//   look dock <process id>           whether a program is in the Dock
//   look cover                       a program that fills the screen, until it is stopped
//   look film <film> <picture.png>   counts what appears for a moment and goes again, in the upper 40 points
import AVFoundation
import AppKit

let arguments = CommandLine.arguments

func windows(_ id: Int) {
    let all = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    for w in all where (w[kCGWindowOwnerPID as String] as? Int) == id {
        let box = w[kCGWindowBounds as String] as? [String: Double] ?? [:]
        let solid = w[kCGWindowAlpha as String] as? Double ?? 0
        print(Int(box["X"] ?? 0), Int(box["Y"] ?? 0), Int(box["Width"] ?? 0), Int(box["Height"] ?? 0), solid)
    }
}

final class Cover: NSObject, NSApplicationDelegate {
    var window: NSWindow?
    func applicationDidFinishLaunching(_: Notification) {
        let w = NSWindow(contentRect: NSRect(x: 100, y: 100, width: 600, height: 400), styleMask: [.titled, .resizable, .closable], backing: .buffered, defer: false)
        w.collectionBehavior = [.fullScreenPrimary]
        w.backgroundColor = .systemTeal
        w.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        window = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { w.toggleFullScreen(nil) }
    }
}

struct Frame {
    var width = 0
    var height = 0
    var light: [UInt8] = []
}

func film(_ path: String, _ picture: String) async throws {
    let asset = AVURLAsset(url: URL(fileURLWithPath: path))
    guard let track = try await asset.loadTracks(withMediaType: .video).first else { return print("no pictures in the film") }
    let reader = try AVAssetReader(asset: asset)
    let output = AVAssetReaderTrackOutput(track: track, outputSettings: [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA])
    reader.add(output)
    reader.startReading()
    var last: [Frame] = []
    var count = 0
    var bad = 0
    while let sample = output.copyNextSampleBuffer() {
        guard let image = CMSampleBufferGetImageBuffer(sample) else { continue }
        CVPixelBufferLockBaseAddress(image, .readOnly)
        let (width, all, row) = (CVPixelBufferGetWidth(image), CVPixelBufferGetHeight(image), CVPixelBufferGetBytesPerRow(image))
        let height = min(all, 80)
        let bytes = CVPixelBufferGetBaseAddress(image)!.assumingMemoryBound(to: UInt8.self)
        var frame = Frame(width: width, height: height, light: [UInt8](repeating: 0, count: width * height))
        for y in 0..<height {
            for x in 0..<width {
                let p = y * row + x * 4
                frame.light[y * width + x] = UInt8((Int(bytes[p]) + Int(bytes[p + 1]) + Int(bytes[p + 2])) / 3)
            }
        }
        CVPixelBufferUnlockBaseAddress(image, .readOnly)
        count += 1
        last.append(frame)
        if last.count > 12 { last.removeFirst() }
        // There now, not there a moment ago, and what was there a moment ago is back a little later.
        guard last.count == 12 else { continue }
        let (before, now) = (last[0], last[1])
        guard let after = last[2...].first(where: { f in difference(f, before).0 < 12 }) else { continue }
        let (pixels, box) = difference(now, before)
        if pixels > 40 {
            bad += 1
            print("frame \(count - 11): \(pixels) pixels for a moment, in \(box)")
            if bad == 1 { save([before, now, after], picture) }
            last.removeFirst(2)
        }
    }
    print("\(count) frames, \(bad) with something that came and went")
}

func difference(_ a: Frame, _ b: Frame) -> (Int, String) {
    guard a.light.count == b.light.count else { return (0, "another size") }
    var (n, left, top, right, bottom) = (0, Int.max, Int.max, 0, 0)
    for i in a.light.indices where abs(Int(a.light[i]) - Int(b.light[i])) > 30 {
        let (x, y) = (i % a.width, i / a.width)
        n += 1
        (left, top, right, bottom) = (min(left, x), min(top, y), max(right, x), max(bottom, y))
    }
    return (n, n == 0 ? "nothing" : "\(left),\(top) to \(right),\(bottom)")
}

func save(_ frames: [Frame], _ path: String) {
    let (width, height) = (frames[0].width, frames[0].height)
    let light = frames.flatMap { $0.light }
    guard let data = CGDataProvider(data: Data(light) as CFData),
          let image = CGImage(width: width, height: height * frames.count, bitsPerComponent: 8, bitsPerPixel: 8, bytesPerRow: width, space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGBitmapInfo(rawValue: 0), provider: data, decode: nil, shouldInterpolate: false, intent: .defaultIntent)
    else { return }
    try? NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: path))
}

switch arguments.dropFirst().first {
case "windows": windows(Int(arguments[2])!)
case "dock": print(NSRunningApplication(processIdentifier: pid_t(arguments[2])!)?.activationPolicy == .regular ? "in the Dock" : "not in the Dock")
case "film": try await film(arguments[2], arguments[3])
case "cover":
    let app = NSApplication.shared
    let cover = Cover()
    app.setActivationPolicy(.regular)
    app.delegate = cover
    app.run()
default: exit(2)
}
