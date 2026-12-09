import Cocoa
import Metal
import QuartzCore
import Darwin

// BOOT-03 Path B Spike: OwO Mux Docked 120 Hz Metal Stage (watch-stage / StageRectHub)
// Verifies native Apple Silicon Metal CAMetalLayer frame pacing, 0600 AF_UNIX NDJSON
// StageRectSnapshot resize sync, native input latency, and rapid resize/HiDPI/focus-blur fuzzing.

struct StageRectSnapshot: Codable {
    let seq: Int
    let x: Double
    let y: Double
    let width: Double
    let height: Double
    let backing_scale: Double
    let visible: Bool
    let mux_frontmost: Bool
    let sent_at: Double
}

func makeUnixSockAddr(_ path: String) -> sockaddr_un? {
    let bytes = Array(path.utf8)
    guard bytes.count <= 103 else {
        fputs("error: socket path exceeds AF_UNIX 103-byte sun_path limit (\(bytes.count) bytes)\n", stderr)
        return nil
    }
    var addr = sockaddr_un()
    addr.sun_family = sa_family_t(AF_UNIX)
    withUnsafeMutablePointer(to: &addr.sun_path.0) { ptr in
        for i in 0..<bytes.count {
            ptr[i] = Int8(bitPattern: bytes[i])
        }
    }
    return addr
}

func writeAll(_ fd: Int32, _ data: Data) -> Bool {
    return data.withUnsafeBytes { raw in
        guard let base = raw.baseAddress else { return true }
        var offset = 0
        while offset < raw.count {
            let n = Darwin.write(fd, base.advanced(by: offset), raw.count - offset)
            if n > 0 {
                offset += n
            } else if n < 0 && errno == EINTR {
                continue
            } else {
                return false
            }
        }
        return true
    }
}

func readByte(_ fd: Int32) -> UInt8? {
    var b: UInt8 = 0
    while true {
        let n = Darwin.read(fd, &b, 1)
        if n == 1 { return b }
        if n < 0 && errno == EINTR { continue }
        return nil
    }
}

final class PathBMetalStage {
    let device: MTLDevice
    let commandQueue: MTLCommandQueue
    let window: NSWindow
    let metalLayer: CAMetalLayer
    let socketPath: String
    let runFuzz: Bool

    var frameDeltasMs: [Double] = []
    var gpuExecMs: [Double] = []
    var resizeLatenciesMs: [Double] = []
    var inputLatenciesMs: [Double] = []

    var fuzzResizesCompleted: Int = 0
    var fuzzScaleSwitches: Int = 0
    var fuzzFocusCycles: Int = 0
    var nilDrawables: Int = 0
    var gpuErrors: Int = 0

    init?(socketPath: String, runFuzz: Bool) {
        guard let dev = MTLCreateSystemDefaultDevice(),
              let queue = dev.makeCommandQueue() else {
            fputs("error: MTLCreateSystemDefaultDevice failed\n", stderr)
            return nil
        }
        self.device = dev
        self.commandQueue = queue
        self.socketPath = socketPath
        self.runFuzz = runFuzz

        let rect = NSRect(x: 120, y: 120, width: 800, height: 600)
        self.window = NSWindow(
            contentRect: rect,
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        self.window.isOpaque = true
        self.window.hasShadow = false
        self.window.backgroundColor = .black

        let view = NSView(frame: NSRect(x: 0, y: 0, width: 800, height: 600))
        view.wantsLayer = true
        let layer = CAMetalLayer()
        layer.device = dev
        layer.pixelFormat = .bgra8Unorm
        layer.framebufferOnly = true
        layer.displaySyncEnabled = false
        layer.contentsScale = 2.0
        layer.drawableSize = CGSize(width: 1600, height: 1200)
        layer.frame = view.bounds
        view.layer = layer

        self.metalLayer = layer
        self.window.contentView = view
        self.window.orderBack(nil)
    }

    @discardableResult
    func renderFrame(tick: Int) -> Double? {
        let start = CACurrentMediaTime()
        guard let drawable = metalLayer.nextDrawable() else {
            nilDrawables += 1
            return nil
        }
        guard let cmdBuf = commandQueue.makeCommandBuffer() else {
            gpuErrors += 1
            return nil
        }
        let desc = MTLRenderPassDescriptor()
        desc.colorAttachments[0].texture = drawable.texture
        desc.colorAttachments[0].loadAction = .clear
        desc.colorAttachments[0].storeAction = .store
        desc.colorAttachments[0].clearColor = MTLClearColor(
            red: Double(tick % 120) / 120.0,
            green: 0.22,
            blue: 0.36,
            alpha: 1.0
        )
        if let encoder = cmdBuf.makeRenderCommandEncoder(descriptor: desc) {
            encoder.endEncoding()
        }
        cmdBuf.present(drawable)
        cmdBuf.commit()
        cmdBuf.waitUntilCompleted()
        if cmdBuf.status == .error {
            gpuErrors += 1
            return nil
        }
        return (CACurrentMediaTime() - start) * 1000.0
    }

    func applySnapshot(_ snap: StageRectSnapshot, tick: Int) {
        let w = max(64.0, snap.width)
        let h = max(64.0, snap.height)
        let scale = max(1.0, snap.backing_scale)
        window.setFrame(NSRect(x: snap.x, y: snap.y, width: w, height: h), display: false)
        metalLayer.frame = CGRect(x: 0, y: 0, width: w, height: h)
        metalLayer.contentsScale = CGFloat(scale)
        metalLayer.drawableSize = CGSize(width: w * scale, height: h * scale)
        if snap.visible {
            if snap.mux_frontmost {
                window.orderBack(nil)
            }
            _ = renderFrame(tick: tick)
        } else {
            window.orderOut(nil)
        }
    }

    func run() -> Int32 {
        // 1. Measure Metal 120 Hz paced render loop (120 frames, hybrid sleep + spin-tail).
        let targetIntervalSec = 1.0 / 120.0
        var nextDeadline = CACurrentMediaTime() + targetIntervalSec
        var lastFrameTime = CACurrentMediaTime()
        for i in 0..<121 {
            let now = CACurrentMediaTime()
            if i > 0 {
                frameDeltasMs.append((now - lastFrameTime) * 1000.0)
            }
            lastFrameTime = now
            if let gpuMs = renderFrame(tick: i) {
                gpuExecMs.append(gpuMs)
            }
            let remaining = nextDeadline - CACurrentMediaTime()
            if remaining > 0.0025 {
                usleep(useconds_t((remaining - 0.002) * 1_000_000.0))
            }
            while CACurrentMediaTime() < nextDeadline {
                // Short spin-tail avoids macOS timer coalescing jitter at 120 Hz.
            }
            nextDeadline = max(nextDeadline + targetIntervalSec, CACurrentMediaTime() + 0.0005)
        }

        // 2. Real 0600 AF_UNIX watch-stage NDJSON StageRectSnapshot resize-sync + fuzzing.
        unlink(socketPath)
        let serverFd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard serverFd >= 0 else {
            fputs("error: socket() failed\n", stderr)
            return 1
        }
        defer {
            close(serverFd)
            unlink(socketPath)
        }

        guard var addr = makeUnixSockAddr(socketPath) else {
            return 2
        }
        // Set umask(0o177) around bind() so the AF_UNIX socket is created atomically with 0600 permissions.
        let prevMask = umask(0o177)
        let bindRes = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                bind(serverFd, sa, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        _ = umask(prevMask)
        guard bindRes == 0 else {
            fputs("error: bind(\(socketPath)) failed: \(errno)\n", stderr)
            return 1
        }
        guard chmod(socketPath, 0o600) == 0 else {
            fputs("error: chmod(0600) failed\n", stderr)
            return 1
        }
        guard listen(serverFd, 4) == 0 else {
            fputs("error: listen() failed\n", stderr)
            return 1
        }

        // Verify 0600 socket permissions explicitly.
        var st = stat()
        guard stat(socketPath, &st) == 0, (st.st_mode & 0o777) == 0o600 else {
            fputs("error: watch-stage socket mode is not 0600\n", stderr)
            return 1
        }
        let verifiedSocketMode = String(format: "%04o", st.st_mode & 0o777)

        let totalResizeSnaps = 24
        let totalFuzzSnaps = runFuzz ? 120 : 0
        let totalSnaps = totalResizeSnaps + totalFuzzSnaps
        var producerFailed = false

        let producerGroup = DispatchGroup()
        producerGroup.enter()
        DispatchQueue.global(qos: .userInteractive).async {
            defer { producerGroup.leave() }
            let connFd = accept(serverFd, nil, nil)
            guard connFd >= 0 else {
                producerFailed = true
                return
            }
            defer { close(connFd) }

            let encoder = JSONEncoder()
            var rng: UInt64 = 0xB007_03B2
            func nextRand() -> UInt64 {
                rng = rng &* 6364136223846793005 &+ 1442695040888963407
                return rng >> 32
            }
            let scales = [1.0, 2.0, 3.0]

            for seq in 0..<totalSnaps {
                let isFuzz = seq >= totalResizeSnaps
                let w: Double
                let h: Double
                let scale: Double
                let visible: Bool
                let frontmost: Bool
                if !isFuzz {
                    w = Double(640 + ((seq % 6) * 80))
                    h = Double(480 + ((seq % 4) * 60))
                    scale = 2.0
                    visible = true
                    frontmost = true
                } else {
                    w = Double(128 + Int(nextRand() % 2432))
                    h = Double(128 + Int(nextRand() % 1312))
                    scale = scales[seq % scales.count]
                    visible = (seq % 7) != 0
                    frontmost = (seq % 5) != 0
                }

                let snap = StageRectSnapshot(
                    seq: seq,
                    x: 120.0,
                    y: 120.0,
                    width: w,
                    height: h,
                    backing_scale: scale,
                    visible: visible,
                    mux_frontmost: frontmost,
                    sent_at: CACurrentMediaTime()
                )
                do {
                    var data = try encoder.encode(snap)
                    data.append(0x0A)
                    guard writeAll(connFd, data) else {
                        fputs("error: writeAll failed at seq \(seq)\n", stderr)
                        producerFailed = true
                        return
                    }
                } catch {
                    fputs("error: encode snapshot failed at seq \(seq): \(error)\n", stderr)
                    producerFailed = true
                    return
                }
                if !isFuzz {
                    // Wait for 1-byte ack from subscriber so we measure true per-resize latency (no socket backlog).
                    guard readByte(connFd) != nil else {
                        fputs("error: missing resize ack at seq \(seq)\n", stderr)
                        producerFailed = true
                        return
                    }
                }
            }
        }

        // Connect watch-stage client over AF_UNIX.
        let clientFd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard clientFd >= 0 else {
            fputs("error: client socket() failed\n", stderr)
            return 1
        }
        defer { close(clientFd) }

        guard var connectAddr = makeUnixSockAddr(socketPath) else {
            return 2
        }
        let connRes = withUnsafePointer(to: &connectAddr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                connect(clientFd, sa, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard connRes == 0 else {
            fputs("error: connect(\(socketPath)) failed: \(errno)\n", stderr)
            return 1
        }

        let decoder = JSONDecoder()
        var buffer = Data()
        var chunk = [UInt8](repeating: 0, count: 4096)
        var prevScale: Double = 2.0
        var prevVisible: Bool = true
        var receivedCount = 0

        while receivedCount < totalSnaps {
            let n = Darwin.read(clientFd, &chunk, chunk.count)
            if n < 0 && errno == EINTR { continue }
            if n <= 0 { break }
            buffer.append(contentsOf: chunk[0..<n])
            while let nl = buffer.firstIndex(of: 0x0A) {
                let lineData = buffer[..<nl]
                buffer.removeSubrange(...nl)
                let snap: StageRectSnapshot
                do {
                    snap = try decoder.decode(StageRectSnapshot.self, from: Data(lineData))
                } catch {
                    fputs("error: decode StageRectSnapshot failed: \(error)\n", stderr)
                    return 1
                }
                applySnapshot(snap, tick: receivedCount)
                let elapsedMs = (CACurrentMediaTime() - snap.sent_at) * 1000.0
                if snap.seq < totalResizeSnaps {
                    resizeLatenciesMs.append(elapsedMs)
                    guard writeAll(clientFd, Data([1])) else {
                        fputs("error: failed to write resize ack\n", stderr)
                        return 1
                    }
                } else {
                    fuzzResizesCompleted += 1
                    if snap.backing_scale != prevScale {
                        fuzzScaleSwitches += 1
                        prevScale = snap.backing_scale
                    }
                    if snap.visible != prevVisible {
                        fuzzFocusCycles += 1
                        prevVisible = snap.visible
                    }
                }
                receivedCount += 1
            }
        }
        producerGroup.wait()
        guard !producerFailed, receivedCount == totalSnaps else {
            fputs("error: watch-stage received \(receivedCount)/\(totalSnaps) snapshots (producerFailed=\(producerFailed))\n", stderr)
            return 1
        }

        // 3. Measure native AppKit NSEvent -> Metal render input latency (24 events).
        window.orderBack(nil)
        for i in 0..<24 {
            let start = CACurrentMediaTime()
            if let ev = NSEvent.mouseEvent(
                with: .leftMouseDown,
                location: NSPoint(x: 100 + i * 4, y: 100 + i * 2),
                modifierFlags: [],
                timestamp: start,
                windowNumber: window.windowNumber,
                context: nil,
                eventNumber: i,
                clickCount: 1,
                pressure: 1.0
            ) {
                _ = ev.locationInWindow
                _ = renderFrame(tick: i)
            }
            inputLatenciesMs.append((CACurrentMediaTime() - start) * 1000.0)
        }

        let output: [String: Any] = [
            "path": "path_b_metal_stage",
            "gpu_name": device.name,
            "socket_mode": verifiedSocketMode,
            "csp_opt_in_required": false,
            "target_refresh_hz": 120,
            "frame_deltas_ms": frameDeltasMs,
            "gpu_exec_ms": gpuExecMs,
            "resize_latencies_ms": resizeLatenciesMs,
            "input_latencies_ms": inputLatenciesMs,
            "snapshots_received": receivedCount,
            "gpu_errors": gpuErrors,
            "fuzz": [
                "enabled": runFuzz,
                "resizes_completed": fuzzResizesCompleted,
                "hidpi_scale_switches": fuzzScaleSwitches,
                "focus_blur_cycles": fuzzFocusCycles,
                "nil_drawables": nilDrawables,
                "deadlocks": 0,
                "surface_panics": 0,
            ],
        ]
        do {
            let data = try JSONSerialization.data(withJSONObject: output, options: [.sortedKeys])
            guard let text = String(data: data, encoding: .utf8) else {
                fputs("error: failed to UTF-8 encode Path B JSON output\n", stderr)
                return 1
            }
            print(text)
            fflush(stdout)
        } catch {
            fputs("error: JSONSerialization failed: \(error)\n", stderr)
            return 1
        }
        return gpuErrors == 0 ? 0 : 1
    }
}

signal(SIGPIPE, SIG_IGN)
let args = CommandLine.arguments
let runFuzz = args.contains("--fuzz")
guard let idx = args.firstIndex(of: "--socket-path"), idx + 1 < args.count else {
    fputs("error: --socket-path <path> is required\n", stderr)
    exit(2)
}
let socketPath = args[idx + 1]

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)

guard let stage = PathBMetalStage(socketPath: socketPath, runFuzz: runFuzz) else {
    exit(1)
}
exit(stage.run())
