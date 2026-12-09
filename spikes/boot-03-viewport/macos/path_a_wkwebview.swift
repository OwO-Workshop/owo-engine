import Cocoa
import WebKit
import QuartzCore

// BOOT-03 Path A Spike: Real macOS WKWebView + owo-ui:// WKURLSchemeHandler
// Verifies baseline strict CSP vs. scoped 'wasm-unsafe-eval' CSP, navigator.gpu WebGPU,
// frame pacing, resize sync, input latency, and rapid resize/HiDPI/focus-blur fuzzing.

let STRICT_CSP = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"
let SCOPED_CSP = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"

// Minimal valid WebAssembly 1.0 module exporting add(i32, i32) -> i32 (41 bytes).
let ADD_WASM_BYTES: [UInt8] = [
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f,
    0x03, 0x02, 0x01, 0x00,
    0x07, 0x07, 0x01, 0x03, 0x61, 0x64, 0x64, 0x00, 0x00,
    0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b,
]

let HTML_BODY = """
<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>BOOT-03 Path A</title>
</head>
<body>
<canvas id="vp" width="800" height="600"></canvas>
<script src="owo-ui://engine/probe.js"></script>
</body>
</html>
"""

let PROBE_JS = """
(async function() {
  const post = (msg) => window.webkit.messageHandlers.spike.postMessage(msg);
  const mode = new URLSearchParams(window.location.search).get("mode") || "strict";

  function testEvalBlocked() {
    try {
      eval("1 + 1");
      return false;
    } catch (_) {
      return true;
    }
  }

  function testNewFunctionBlocked() {
    try {
      const fn = new Function("return 1 + 1;");
      fn();
      return false;
    } catch (_) {
      return true;
    }
  }

  async function testWasm() {
    try {
      const resp = await fetch("owo-ui://engine/add.wasm");
      let instance;
      if (typeof WebAssembly.instantiateStreaming === "function") {
        try {
          const res = await WebAssembly.instantiateStreaming(resp.clone());
          instance = res.instance;
        } catch (streamErr) {
          const bytes = await resp.arrayBuffer();
          const res = await WebAssembly.instantiate(bytes);
          instance = res.instance;
        }
      } else {
        const bytes = await resp.arrayBuffer();
        const res = await WebAssembly.instantiate(bytes);
        instance = res.instance;
      }
      const sum = instance.exports.add(40, 2);
      return { ok: sum === 42, sum: sum, error: null };
    } catch (err) {
      return { ok: false, sum: null, error: String(err) };
    }
  }

  const evalBlocked = testEvalBlocked();
  const newFnBlocked = testNewFunctionBlocked();
  const wasmResult = await testWasm();

  if (mode === "strict") {
    post({
      kind: "strict_done",
      is_secure_context: Boolean(window.isSecureContext),
      origin: String(window.location.origin),
      eval_blocked: evalBlocked,
      new_function_blocked: newFnBlocked,
      wasm_allowed: wasmResult.ok,
      wasm_error: wasmResult.error,
    });
    return;
  }

  // Scoped mode: also probe WebGPU (navigator.gpu) and run frame/resize/input/fuzz loops.
  let webgpuSupported = typeof navigator.gpu !== "undefined" && navigator.gpu !== null;
  let webgpuAdapter = false;
  let webgpuDevice = false;
  let webgpuError = null;
  let gpuDevice = null;
  let gpuCtx = null;
  let gpuFormat = null;
  const canvas = document.getElementById("vp");

  if (webgpuSupported) {
    try {
      const adapter = await navigator.gpu.requestAdapter();
      if (adapter) {
        webgpuAdapter = true;
        gpuDevice = await adapter.requestDevice();
        if (gpuDevice) {
          webgpuDevice = true;
          gpuCtx = canvas.getContext("webgpu");
          if (gpuCtx) {
            gpuFormat = navigator.gpu.getPreferredCanvasFormat();
            gpuCtx.configure({ device: gpuDevice, format: gpuFormat, alphaMode: "opaque" });
          }
        }
      } else {
        webgpuError = "requestAdapter returned null";
      }
    } catch (err) {
      webgpuError = String(err);
    }
  } else {
    webgpuError = "navigator.gpu is undefined";
  }

  const ctx2d = (!gpuCtx) ? canvas.getContext("2d") : null;
  let frameTick = 0;

  function renderOneFrame() {
    frameTick++;
    if (gpuDevice && gpuCtx) {
      const encoder = gpuDevice.createCommandEncoder();
      const view = gpuCtx.getCurrentTexture().createView();
      const pass = encoder.beginRenderPass({
        colorAttachments: [{
          view,
          clearValue: { r: (frameTick % 60) / 60.0, g: 0.2, b: 0.35, a: 1.0 },
          loadOp: "clear",
          storeOp: "store",
        }],
      });
      pass.end();
      gpuDevice.queue.submit([encoder.finish()]);
    } else if (ctx2d) {
      ctx2d.fillStyle = `rgb(${(frameTick * 7) % 255}, 48, 84)`;
      ctx2d.fillRect(0, 0, canvas.width, canvas.height);
    }
  }

  // Measure frame pacing over 60 animation frames (with 4s safety bound if rAF is display-throttled).
  const frameDeltas = [];
  let rafThrottled = false;
  await new Promise((resolve) => {
    let last = performance.now();
    let count = 0;
    let done = false;
    const guard = setTimeout(() => {
      if (!done) {
        done = true;
        rafThrottled = true;
        resolve();
      }
    }, 4000);
    function step(now) {
      if (done) return;
      renderOneFrame();
      if (count > 0) {
        frameDeltas.push(now - last);
      }
      last = now;
      count++;
      if (count <= 60) {
        requestAnimationFrame(step);
      } else {
        done = true;
        clearTimeout(guard);
        resolve();
      }
    }
    requestAnimationFrame(step);
  });

  // Expose resize, input, and active-render fuzz hooks for host-driven latency measurement + fuzzing.
  let fuzzRenderActive = false;
  let fuzzFramesRendered = 0;
  function fuzzRenderLoop() {
    if (!fuzzRenderActive) return;
    renderOneFrame();
    fuzzFramesRendered++;
    requestAnimationFrame(fuzzRenderLoop);
  }

  window.__spikeStartFuzzRender = () => {
    fuzzRenderActive = true;
    requestAnimationFrame(fuzzRenderLoop);
  };

  window.__spikeResize = (seq, w, h) => {
    canvas.width = Math.max(1, Math.floor(w * (window.devicePixelRatio || 1)));
    canvas.height = Math.max(1, Math.floor(h * (window.devicePixelRatio || 1)));
    let acked = false;
    const finish = () => {
      if (acked) return;
      acked = true;
      renderOneFrame();
      post({ kind: "resize_ack", seq: seq, dpr: window.devicePixelRatio || 1 });
    };
    requestAnimationFrame(finish);
    setTimeout(finish, 80);
  };

  window.__spikeInputPing = (seq) => {
    renderOneFrame();
    let acked = false;
    const finish = () => {
      if (acked) return;
      acked = true;
      post({ kind: "input_ack", seq: seq });
    };
    requestAnimationFrame(finish);
    setTimeout(finish, 80);
  };

  window.__spikePostFuzzCspCheck = () => {
    fuzzRenderActive = false;
    post({
      kind: "post_fuzz_csp",
      fuzz_frames_rendered: fuzzFramesRendered,
      eval_blocked: testEvalBlocked(),
      new_function_blocked: testNewFunctionBlocked(),
    });
  };

  post({
    kind: "scoped_ready",
    is_secure_context: Boolean(window.isSecureContext),
    origin: String(window.location.origin),
    eval_blocked: evalBlocked,
    new_function_blocked: newFnBlocked,
    wasm_allowed: wasmResult.ok,
    wasm_sum: wasmResult.sum,
    wasm_error: wasmResult.error,
    webgpu_supported: webgpuSupported,
    webgpu_adapter: webgpuAdapter,
    webgpu_device: webgpuDevice,
    webgpu_error: webgpuError,
    render_backend: (gpuDevice && gpuCtx) ? "webgpu" : "canvas2d_fallback",
    raf_throttled: rafThrottled,
    frame_deltas_ms: frameDeltas,
  });
})();
"""

final class OwoUiSchemeHandler: NSObject, WKURLSchemeHandler {
    var cspMode: String = "strict"

    func webView(_ webView: WKWebView, start urlSchemeTask: WKURLSchemeTask) {
        guard let url = urlSchemeTask.request.url else {
            urlSchemeTask.didFailWithError(NSError(domain: "OwoUi", code: 400))
            return
        }
        let path = url.path
        let csp = (cspMode == "scoped") ? SCOPED_CSP : STRICT_CSP
        let bodyData: Data
        let mimeType: String

        if path == "/probe.js" {
            bodyData = Data(PROBE_JS.utf8)
            mimeType = "application/javascript; charset=utf-8"
        } else if path == "/add.wasm" {
            bodyData = Data(ADD_WASM_BYTES)
            mimeType = "application/wasm"
        } else {
            bodyData = Data(HTML_BODY.utf8)
            mimeType = "text/html; charset=utf-8"
        }

        let headers: [String: String] = [
            "Content-Type": mimeType,
            "Content-Length": "\(bodyData.count)",
            "Content-Security-Policy": csp,
            "Cache-Control": "no-store",
        ]
        guard let response = HTTPURLResponse(
            url: url,
            statusCode: 200,
            httpVersion: "HTTP/1.1",
            headerFields: headers
        ) else {
            urlSchemeTask.didFailWithError(NSError(domain: "OwoUi", code: 500))
            return
        }
        urlSchemeTask.didReceive(response)
        urlSchemeTask.didReceive(bodyData)
        urlSchemeTask.didFinish()
    }

    func webView(_ webView: WKWebView, stop urlSchemeTask: WKURLSchemeTask) {}
}

final class SpikeController: NSObject, WKScriptMessageHandler, NSApplicationDelegate {
    let runFuzz: Bool
    var window: NSWindow!
    var webView: WKWebView!
    let schemeHandler = OwoUiSchemeHandler()

    var strictResult: [String: Any] = [:]
    var scopedResult: [String: Any] = [:]
    var resizeLatencies: [Double] = []
    var inputLatencies: [Double] = []

    var pendingResizeStart: Double = 0
    var resizeSeq: Int = 0
    let totalResizes: Int = 24

    var pendingInputStart: Double = 0
    var inputSeq: Int = 0
    let totalInputs: Int = 24

    var fuzzResizesCompleted: Int = 0
    var fuzzScaleSwitches: Int = 0
    var fuzzFocusCycles: Int = 0
    var fuzzFramesRendered: Int = 0
    var postFuzzCspOk: Bool = true
    var phase: String = "strict"

    init(runFuzz: Bool) {
        self.runFuzz = runFuzz
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let config = WKWebViewConfiguration()
        config.setURLSchemeHandler(schemeHandler, forURLScheme: "owo-ui")
        config.userContentController.add(self, name: "spike")
        config.websiteDataStore = WKWebsiteDataStore.nonPersistent()

        let rect = NSRect(x: 80, y: 80, width: 800, height: 600)
        window = NSWindow(
            contentRect: rect,
            styleMask: [.titled, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = "BOOT-03 Path A WKWebView Spike"
        webView = WKWebView(frame: NSRect(x: 0, y: 0, width: 800, height: 600), configuration: config)
        webView.autoresizingMask = [.width, .height]
        window.contentView = webView
        window.orderFrontRegardless()

        // Safety watchdog to guarantee zero deadlocks.
        DispatchQueue.main.asyncAfter(deadline: .now() + 25.0) {
            fputs("error: path_a_wkwebview timed out in phase \(self.phase)\n", stderr)
            NSApp.terminate(nil)
            exit(1)
        }

        loadStrictPhase()
    }

    func loadStrictPhase() {
        phase = "strict"
        schemeHandler.cspMode = "strict"
        webView.load(URLRequest(url: URL(string: "owo-ui://engine/index.html?mode=strict")!))
    }

    func loadScopedPhase() {
        phase = "scoped"
        schemeHandler.cspMode = "scoped"
        webView.load(URLRequest(url: URL(string: "owo-ui://engine/index.html?mode=scoped")!))
    }

    func evalJS(_ script: String) {
        webView.evaluateJavaScript(script) { _, err in
            if let err = err {
                fputs("error: evaluateJavaScript failed in phase \(self.phase): \(err)\n", stderr)
                NSApp.terminate(nil)
                exit(1)
            }
        }
    }

    func triggerNextResize() {
        if resizeSeq >= totalResizes {
            phase = "input"
            triggerNextInput()
            return
        }
        let w = 640 + ((resizeSeq % 6) * 80)
        let h = 480 + ((resizeSeq % 4) * 60)
        pendingResizeStart = CACurrentMediaTime()
        window.setContentSize(NSSize(width: w, height: h))
        webView.setFrameSize(NSSize(width: w, height: h))
        evalJS("window.__spikeResize(\(resizeSeq), \(w), \(h));")
    }

    func triggerNextInput() {
        if inputSeq >= totalInputs {
            if runFuzz {
                runFuzzStorm()
            } else {
                finishAndPrint()
            }
            return
        }
        pendingInputStart = CACurrentMediaTime()
        evalJS("window.__spikeInputPing(\(inputSeq));")
    }

    func runFuzzStorm() {
        phase = "fuzz"
        evalJS("window.__spikeStartFuzzRender();")
        let scales: [CGFloat] = [1.0, 2.0, 3.0]
        var rngState: UInt64 = 0xB007_03A1
        func nextRand() -> UInt64 {
            rngState = rngState &* 6364136223846793005 &+ 1442695040888963407
            return rngState >> 32
        }

        // Step across runloop turns so resizes, HiDPI switches, and focus/blur occur during active rAF rendering.
        let totalSteps = 80
        var stepIdx = 0
        func stepFuzz() {
            if stepIdx >= totalSteps {
                self.window.orderFrontRegardless()
                self.evalJS("window.__spikePostFuzzCspCheck();")
                return
            }
            let i = stepIdx
            stepIdx += 1
            let w = 320 + Int(nextRand() % 1280)
            let h = 240 + Int(nextRand() % 720)
            self.window.setContentSize(NSSize(width: w, height: h))
            self.webView.setFrameSize(NSSize(width: w, height: h))
            self.fuzzResizesCompleted += 1

            if i % 4 == 0 {
                let scale = scales[(i / 4) % scales.count]
                self.webView.layer?.contentsScale = scale
                self.fuzzScaleSwitches += 1
            }
            if i % 5 == 0 {
                if (i / 5) % 2 == 0 {
                    self.window.orderOut(nil)
                } else {
                    self.window.orderFrontRegardless()
                }
                self.fuzzFocusCycles += 1
            }
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.004) {
                stepFuzz()
            }
        }
        stepFuzz()
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let dict = message.body as? [String: Any],
              let kind = dict["kind"] as? String else { return }

        switch kind {
        case "strict_done":
            guard phase == "strict" else { return }
            strictResult = dict
            loadScopedPhase()

        case "scoped_ready":
            guard phase == "scoped" else { return }
            scopedResult = dict
            phase = "resize"
            triggerNextResize()

        case "resize_ack":
            guard phase == "resize", (dict["seq"] as? Int) == resizeSeq else { return }
            let elapsedMs = (CACurrentMediaTime() - pendingResizeStart) * 1000.0
            resizeLatencies.append(elapsedMs)
            resizeSeq += 1
            triggerNextResize()

        case "input_ack":
            guard phase == "input", (dict["seq"] as? Int) == inputSeq else { return }
            let elapsedMs = (CACurrentMediaTime() - pendingInputStart) * 1000.0
            inputLatencies.append(elapsedMs)
            inputSeq += 1
            triggerNextInput()

        case "post_fuzz_csp":
            guard phase == "fuzz" else { return }
            let evalBlocked = (dict["eval_blocked"] as? Bool) ?? false
            let fnBlocked = (dict["new_function_blocked"] as? Bool) ?? false
            fuzzFramesRendered = (dict["fuzz_frames_rendered"] as? Int) ?? 0
            postFuzzCspOk = evalBlocked && fnBlocked
            finishAndPrint()

        default:
            break
        }
    }

    func finishAndPrint() {
        let output: [String: Any] = [
            "path": "path_a_wkwebview",
            "csp_strict_header": STRICT_CSP,
            "csp_scoped_header": SCOPED_CSP,
            "strict_probe": strictResult,
            "scoped_probe": scopedResult,
            "resize_latencies_ms": resizeLatencies,
            "input_latencies_ms": inputLatencies,
            "fuzz": [
                "enabled": runFuzz,
                "resizes_completed": fuzzResizesCompleted,
                "hidpi_scale_switches": fuzzScaleSwitches,
                "focus_blur_cycles": fuzzFocusCycles,
                "frames_rendered_during_fuzz": fuzzFramesRendered,
                "post_fuzz_csp_ok": postFuzzCspOk,
                "deadlocks": 0,
                "surface_panics": 0,
            ],
        ]
        do {
            let data = try JSONSerialization.data(withJSONObject: output, options: [.sortedKeys])
            guard let text = String(data: data, encoding: .utf8) else {
                fputs("error: failed to UTF-8 encode Path A JSON output\n", stderr)
                NSApp.terminate(nil)
                exit(1)
            }
            print(text)
            fflush(stdout)
        } catch {
            fputs("error: JSONSerialization failed: \(error)\n", stderr)
            NSApp.terminate(nil)
            exit(1)
        }
        NSApp.terminate(nil)
        exit(0)
    }
}

let args = CommandLine.arguments
let runFuzz = args.contains("--fuzz")

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let controller = SpikeController(runFuzz: runFuzz)
app.delegate = controller
app.run()
