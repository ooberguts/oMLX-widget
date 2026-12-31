import AppKit
import WebKit
import IOKit
import CryptoKit

// ── Config ───────────────────────────────────────────────────────────────────
let kHome    = FileManager.default.homeDirectoryForCurrentUser.path
/// Root of the AI tree. Override with OMLX_HOME if yours lives elsewhere.
let kRoot    = ProcessInfo.processInfo.environment["OMLX_HOME"] ?? "\(kHome)/AI"
/// This Mac's own server. engine.sh keeps a non-default port in data/port.
var kBase: String {
    if let url = ProcessInfo.processInfo.environment["OMLX_URL"] { return url }
    let saved = (try? String(contentsOfFile: "\(kRoot)/omlx/data/port", encoding: .utf8))?
        .trimmingCharacters(in: .whitespacesAndNewlines)
    return "http://127.0.0.1:\(saved.flatMap { Int($0) } ?? 8000)"
}
let kRepo    = "ooberguts/oMLX-widget"
let kPoll    = 1.5
/// Stable name clients ask for; whichever model holds this alias answers.
let kAlias   = "local"
/// Profile the widget keeps a model's own settings in, so "Model defaults"
/// can be re-applied after switching to another profile.
let kDefaultsProfile = "model-defaults"
/// Settings oMLX keeps out of profiles (EXCLUDED_FROM_PROFILES).
let kNotInProfile: Set<String> = [
    "is_pinned", "is_default", "is_hidden", "is_favorite", "display_name", "description",
    "model_alias", "model_type_override", "active_profile_name", "ttl_seconds",
    "qwen4_ple_ssd_offload", "deepseek_v41_engram_ssd_offload",
    "deepseek_v41_ced_prefill_enabled", "trust_remote_code",
]
/// What a client passes to the page from the host's /api/status.
let kUsageFields: Set<String> = [
    "uptime_seconds", "total_requests", "active_requests", "waiting_requests",
    "total_prompt_tokens", "total_cached_tokens", "total_completion_tokens",
    "avg_prefill_tps", "avg_generation_tps",
]

// ── GPU ──────────────────────────────────────────────────────────────────────
/// Live GPU utilisation from the IOKit accelerator's PerformanceStatistics.
/// This is the same number `ioreg -c AGXAccelerator` prints, read directly so
/// we are not spawning a process on every poll.
func gpuUtilization() -> Double? {
    for cls in ["AGXAccelerator", "IOAccelerator"] {
        var it: io_iterator_t = 0
        guard IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching(cls), &it) == KERN_SUCCESS
        else { continue }
        defer { IOObjectRelease(it) }

        var svc = IOIteratorNext(it)
        while svc != 0 {
            defer { IOObjectRelease(svc); svc = IOIteratorNext(it) }
            var raw: Unmanaged<CFMutableDictionary>?
            guard IORegistryEntryCreateCFProperties(svc, &raw, kCFAllocatorDefault, 0) == KERN_SUCCESS,
                  let props = raw?.takeRetainedValue() as? [String: Any],
                  let perf = props["PerformanceStatistics"] as? [String: Any]
            else { continue }
            if let u = perf["Device Utilization %"] as? Int { return Double(u) }
            if let u = perf["GPU Activity(%)"] as? Int { return Double(u) }
        }
    }
    return nil
}

// ── Networking ───────────────────────────────────────────────────────────────
func getJSON(_ path: String, timeout: TimeInterval = 3, _ done: @escaping (Any?) -> Void) {
    guard let url = URL(string: kBase + path) else { return done(nil) }
    var r = URLRequest(url: url)
    r.timeoutInterval = timeout
    authorize(&r)
    URLSession.shared.dataTask(with: r) { d, _, _ in
        guard let d = d, let j = try? JSONSerialization.jsonObject(with: d) else { return done(nil) }
        done(j)
    }.resume()
}

func sendJSON(_ method: String, _ path: String, body: [String: Any]? = nil,
              timeout: TimeInterval = 120, _ done: @escaping (Any?) -> Void) {
    guard let url = URL(string: kBase + path) else { return done(nil) }
    var r = URLRequest(url: url)
    r.httpMethod = method
    r.timeoutInterval = timeout
    r.setValue("application/json", forHTTPHeaderField: "Content-Type")
    authorize(&r)
    if let b = body { r.httpBody = try? JSONSerialization.data(withJSONObject: b) }
    URLSession.shared.dataTask(with: r) { d, _, _ in
        done(d.flatMap { try? JSONSerialization.jsonObject(with: $0) })
    }.resume()
}

/// The error oMLX reported, or nil on success. FastAPI errors carry `detail`;
/// no response at all (timeout, server down) is an error too.
func errorDetail(_ r: Any?) -> String? {
    guard let d = r as? [String: Any] else { return r == nil ? "no response from server" : nil }
    if let s = d["detail"] as? String { return s }
    if let e = d["error"] as? [String: Any] { return (e["message"] as? String) ?? "\(e)" }
    return nil
}

// ── Limits ───────────────────────────────────────────────────────────────────
/// The parts of a model's config.json that decide how much cache it needs. The
/// full file can be large (per-layer quantisation tables), so only these cross.
private let kGeometryKeys: Set<String> = [
    "model_type", "num_hidden_layers", "num_attention_heads", "num_key_value_heads",
    "head_dim", "hidden_size", "layer_types", "full_attention_interval",
    "max_position_embeddings", "sliding_window", "linear_num_key_heads",
    "linear_key_head_dim", "linear_value_head_dim", "linear_num_value_heads",
    "linear_conv_kernel_dim", "global_head_dim", "num_global_key_value_heads",
    "attention_k_eq_v", "num_kv_shared_layers",
]

func modelGeometry(at path: String) -> [String: Any]? {
    guard let data = FileManager.default.contents(atPath: path + "/config.json"),
          let cfg = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
    let text = (cfg["text_config"] as? [String: Any]) ?? cfg
    var out: [String: Any] = [:]
    for (k, v) in text where kGeometryKeys.contains(k) { out[k] = v }
    if out["model_type"] == nil, let mt = cfg["model_type"] { out["model_type"] = mt }
    return ["model_type": cfg["model_type"] ?? out["model_type"] ?? "", "text_config": out]
}

/// Everything the Limits tab needs in one object. Deliberately forwards only
/// named sections: the settings payload also carries auth material.
func gatherLimits(_ done: @escaping ([String: Any]) -> Void) {
    let g = DispatchGroup()
    var gs: [String: Any]?, act: [String: Any]?, mods: [String: Any]?
    var stats: [String: Any]?, pool: [String: Any]?
    g.enter(); getJSON("/admin/api/global-settings", timeout: 8) { gs = $0 as? [String: Any]; g.leave() }
    g.enter(); getJSON("/admin/api/activity",        timeout: 8) { act = $0 as? [String: Any]; g.leave() }
    g.enter(); getJSON("/admin/api/models",          timeout: 8) { mods = $0 as? [String: Any]; g.leave() }
    g.enter(); getJSON("/admin/api/stats",           timeout: 8) { stats = $0 as? [String: Any]; g.leave() }
    g.enter(); getJSON("/v1/models/status",          timeout: 8) { pool = $0 as? [String: Any]; g.leave() }

    g.notify(queue: .global()) {
        guard let gs = gs, let mods = mods else {
            return done(["error": "oMLX is not answering — start the server to see its limits"])
        }
        var out: [String: Any] = ["t": Date().timeIntervalSince1970]
        out["system"] = gs["system"] ?? NSNull()
        out["memory"] = gs["memory"] ?? NSNull()
        out["cache"] = gs["cache"] ?? NSNull()
        out["scheduler"] = gs["scheduler"] ?? NSNull()
        out["pressure"] = (act?["active_models"] as? [String: Any])?["memory_pressure"] ?? NSNull()
        let rc = (stats?["runtime_cache"] as? [String: Any]) ?? [:]
        out["runtime_cache"] = ["hot_cache_size_bytes": rc["hot_cache_size_bytes"] ?? 0,
                                "hot_cache_max_bytes": rc["hot_cache_max_bytes"] ?? 0,
                                "hot_cache_entries": rc["hot_cache_entries"] ?? 0]
        out["pool"] = [
            "final_ceiling": pool?["final_ceiling"] ?? NSNull(),
            "current_model_memory": pool?["current_model_memory"] ?? NSNull(),
        ]

        let wantedSettings = ["max_context_window", "max_tokens", "turboquant_kv_enabled",
                              "turboquant_kv_bits", "turboquant_skip_last", "mtp_enabled", "model_alias"]
        var models: [[String: Any]] = []
        for m in (mods["models"] as? [[String: Any]]) ?? [] {
            guard m["source_model_id"] == nil, let id = m["id"] as? String else { continue }
            let st = (m["settings"] as? [String: Any]) ?? [:]
            var row: [String: Any] = [
                "id": id,
                "loaded": (m["loaded"] as? Bool) ?? false,
                "pinned": (m["pinned"] as? Bool) ?? false,
                "model_path": m["model_path"] ?? NSNull(),
                "native_context": m["model_context_length"] ?? NSNull(),
                "estimated_size": m["estimated_size"] ?? NSNull(),
                "actual_size": m["actual_size"] ?? NSNull(),
                "settings": Dictionary(uniqueKeysWithValues: wantedSettings.map { ($0, st[$0] ?? NSNull()) }),
            ]
            if let path = m["model_path"] as? String, let geo = modelGeometry(at: path) {
                row["config"] = geo
            }
            models.append(row)
        }
        out["models"] = models
        done(out)
    }
}

/// Run a request against oMLX for the page. Only the admin and model-control
/// APIs are reachable, so the page cannot be used to hit anything else.
func proxyRequest(_ method: String, _ path: String, _ body: Any?,
                  _ done: @escaping (Int, Any?) -> Void) {
    let okMethod = ["GET", "POST", "PUT", "DELETE"].contains(method)
    let okPath = (path.hasPrefix("/admin/api/") || path.hasPrefix("/v1/models/"))
        && !path.contains("..") && !path.contains("://") && !path.contains("\n")
    guard okMethod, okPath, let url = URL(string: kBase + path) else {
        return done(0, ["detail": "request not allowed: \(method) \(path)"])
    }
    var r = URLRequest(url: url)
    r.httpMethod = method
    r.timeoutInterval = 300
    r.setValue("application/json", forHTTPHeaderField: "Content-Type")
    authorize(&r)
    if let b = body, !(b is NSNull) { r.httpBody = try? JSONSerialization.data(withJSONObject: b) }
    URLSession.shared.dataTask(with: r) { d, resp, err in
        let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
        if let err = err { return done(code, ["detail": err.localizedDescription]) }
        done(code, d.flatMap { try? JSONSerialization.jsonObject(with: $0) })
    }.resume()
}

// ── Updater ──────────────────────────────────────────────────────────────────
/// Self-update from GitHub Releases: compare versions, download the zip, check
/// its digest, bundle id and signature, then swap the bundle with rollback.
enum Updater {
    static let asset = "oMLX-Widget.zip"
    static let bundleID = "ai.omlx.widget"

    struct Release {
        let version: String
        let url: URL
        let sha256: String
    }

    static var version: String {
        (Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String) ?? "0"
    }

    static func isNewer(_ a: String, than b: String) -> Bool {
        func parts(_ s: String) -> [Int] {
            let t = s.hasPrefix("v") ? String(s.dropFirst()) : s
            return t.split(separator: ".").map { Int($0.prefix(while: { $0.isNumber })) ?? 0 }
        }
        var x = parts(a), y = parts(b)
        while x.count < y.count { x.append(0) }
        while y.count < x.count { y.append(0) }
        for (i, n) in x.enumerated() where n != y[i] { return n > y[i] }
        return false
    }

    /// The latest published release, or a sentence saying why there is none.
    static func check(_ done: @escaping (Release?, String?) -> Void) {
        guard let url = URL(string: "https://api.github.com/repos/\(kRepo)/releases/latest") else {
            return done(nil, "bad update address")
        }
        var r = URLRequest(url: url)
        r.timeoutInterval = 12
        r.cachePolicy = .reloadIgnoringLocalCacheData
        r.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        URLSession.shared.dataTask(with: r) { d, resp, _ in
            let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
            if code == 404 { return done(nil, "no release has been published yet") }
            guard code == 200, let d = d,
                  let j = try? JSONSerialization.jsonObject(with: d) as? [String: Any],
                  let tag = j["tag_name"] as? String,
                  let assets = j["assets"] as? [[String: Any]] else {
                return done(nil, "could not reach GitHub")
            }
            guard let a = assets.first(where: { ($0["name"] as? String) == asset }),
                  let link = a["browser_download_url"] as? String,
                  let download = URL(string: link), download.scheme == "https",
                  let digest = a["digest"] as? String, digest.hasPrefix("sha256:") else {
                return done(nil, "the latest release has no verifiable download")
            }
            done(Release(version: tag, url: download,
                         sha256: String(digest.dropFirst(7)).lowercased()), nil)
        }.resume()
    }

    /// Download, verify and stage `release`. On success the swap script is
    /// waiting for this process to exit. Callbacks arrive off the main thread.
    static func apply(_ release: Release, log: @escaping (String) -> Void,
                      done: @escaping (Bool, String) -> Void) {
        let fm = FileManager.default
        let installed = Bundle.main.bundleURL.path
        guard installed.hasSuffix(".app"), !installed.contains("/AppTranslocation/"),
              fm.isWritableFile(atPath: (installed as NSString).deletingLastPathComponent) else {
            return done(false, "Move oMLX Widget to your Applications folder, reopen it, then update.")
        }
        let tmp = fm.temporaryDirectory.appendingPathComponent("omlx-widget-update-\(UUID().uuidString)")
        do { try fm.createDirectory(at: tmp, withIntermediateDirectories: true) }
        catch { return done(false, "could not create a temporary folder") }

        func fail(_ message: String) {
            try? fm.removeItem(at: tmp)
            done(false, message)
        }

        log("downloading update…")
        URLSession.shared.downloadTask(with: release.url) { loc, resp, _ in
            guard let loc = loc, (resp as? HTTPURLResponse)?.statusCode == 200 else {
                return fail("download failed")
            }
            let zip = tmp.appendingPathComponent(asset)
            do { try fm.moveItem(at: loc, to: zip) } catch { return fail("could not save the download") }

            log("checking update…")
            guard let data = try? Data(contentsOf: zip, options: .mappedIfSafe) else {
                return fail("could not read the download")
            }
            let sum = SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
            guard sum == release.sha256 else { return fail("update rejected: checksum mismatch") }

            let unpacked = tmp.appendingPathComponent("unpacked")
            guard runProcess("/usr/bin/ditto", ["-x", "-k", zip.path, unpacked.path]).0 == 0,
                  let name = (try? fm.contentsOfDirectory(atPath: unpacked.path))?
                      .first(where: { $0.hasSuffix(".app") }) else {
                return fail("update rejected: unexpected archive")
            }
            let staged = unpacked.appendingPathComponent(name)
            let info = NSDictionary(contentsOf: staged.appendingPathComponent("Contents/Info.plist"))
            guard (info?["CFBundleIdentifier"] as? String) == bundleID else {
                return fail("update rejected: not oMLX Widget")
            }
            guard runProcess("/usr/bin/codesign",
                             ["--verify", "--deep", "--strict", staged.path]).0 == 0 else {
                return fail("update rejected: bad code signature")
            }

            // Swap after we exit: the running bundle cannot replace itself. The
            // old bundle is moved aside so a failed swap can be rolled back.
            let swap = tmp.appendingPathComponent("swap.sh")
            let sh = """
            #!/bin/zsh -f
            pid="$1"; installed="$2"; staged="$3"
            while kill -0 "$pid" 2>/dev/null; do sleep 0.3; done
            backup="$installed.old"
            rm -rf "$backup"
            if mv "$installed" "$backup"; then
              if mv "$staged" "$installed"; then
                rm -rf "$backup"
              else
                rm -rf "$installed"
                mv "$backup" "$installed"
              fi
            fi
            sleep 0.4
            open "$installed"
            """
            do { try sh.write(to: swap, atomically: true, encoding: .utf8) }
            catch { return fail("could not prepare the update") }

            let p = Process()
            p.executableURL = URL(fileURLWithPath: "/bin/zsh")
            p.arguments = ["-f", swap.path, String(ProcessInfo.processInfo.processIdentifier),
                           installed, staged.path]
            do { try p.run() }   // detached; it waits for us to quit
            catch { return fail("could not start the update") }
            done(true, "restarting…")
        }.resume()
    }
}

// ── Main menu ────────────────────────────────────────────────────────────────
/// Without a menu bar, AppKit never matches Cmd-key equivalents, so Cmd+V and
/// Cmd+A silently do nothing in text fields. These items carry the standard
/// selectors; the responder chain delivers them to the focused web view.
func buildMainMenu() {
    let main = NSMenu()

    let appItem = NSMenuItem()
    main.addItem(appItem)
    let appMenu = NSMenu()
    appMenu.addItem(withTitle: "About oMLX Widget", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: "")
    appMenu.addItem(.separator())
    appMenu.addItem(withTitle: "Hide oMLX Widget", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
    appMenu.addItem(withTitle: "Quit oMLX Widget", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
    appItem.submenu = appMenu

    let editItem = NSMenuItem()
    main.addItem(editItem)
    let edit = NSMenu(title: "Edit")
    edit.addItem(withTitle: "Undo",       action: Selector(("undo:")),        keyEquivalent: "z")
    let redo = edit.addItem(withTitle: "Redo", action: Selector(("redo:")),   keyEquivalent: "z")
    redo.keyEquivalentModifierMask = [.command, .shift]
    edit.addItem(.separator())
    edit.addItem(withTitle: "Cut",        action: #selector(NSText.cut(_:)),       keyEquivalent: "x")
    edit.addItem(withTitle: "Copy",       action: #selector(NSText.copy(_:)),      keyEquivalent: "c")
    edit.addItem(withTitle: "Paste",      action: #selector(NSText.paste(_:)),     keyEquivalent: "v")
    edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
    editItem.submenu = edit

    NSApp.mainMenu = main
}

// ── Drag surface ─────────────────────────────────────────────────────────────
/// WKWebView consumes every mouse event, so `isMovableByWindowBackground` never
/// triggers over web content. A transparent view above the web view restores it.
final class DragView: NSView {
    override var mouseDownCanMoveWindow: Bool { true }
    override func mouseDown(with event: NSEvent) { window?.performDrag(with: event) }
    // Double-click the drag strip = the usual titlebar zoom/minimise behaviour.
    override func mouseUp(with event: NSEvent) {
        if event.clickCount == 2 { window?.performZoom(nil) }
    }
    override func resetCursorRects() {
        addCursorRect(bounds, cursor: .openHand)
    }
    // The strips overlap the scrollable page; forward the wheel so scrolling still works.
    override func scrollWheel(with event: NSEvent) {
        (superview?.subviews.first as? WKWebView)?.scrollWheel(with: event)
    }
}

// ── Per-model TPS extremes ───────────────────────────────────────────────────
/// oMLX persists per-model averages but not peak/low, so the widget observes
/// the live decode rate and keeps its own extremes on disk.
struct TpsStat: Codable { var peak: Double = 0; var low: Double = 0; var samples: Int = 0 }

final class StatStore {
    private(set) var stats: [String: TpsStat] = [:]
    private let url = URL(fileURLWithPath: "\(kRoot)/omlx/data/widget-tps.json")
    private var dirty = false

    init() {
        if let d = try? Data(contentsOf: url),
           let s = try? JSONDecoder().decode([String: TpsStat].self, from: d) { stats = s }
    }

    /// Record a live sample. Zero means idle — not a real low.
    func observe(_ model: String, _ tps: Double) {
        guard tps > 0.01 else { return }
        var st = stats[model] ?? TpsStat()
        st.peak = max(st.peak, tps)
        st.low = st.low == 0 ? tps : min(st.low, tps)
        st.samples += 1
        stats[model] = st
        dirty = true
    }

    func reset(_ model: String) { stats[model] = nil; dirty = true; flush() }

    func flush() {
        guard dirty, let d = try? JSONEncoder().encode(stats) else { return }
        try? d.write(to: url, options: .atomic)
        dirty = false
    }
}

// ── Allow prompt ─────────────────────────────────────────────────────────────
/// Non-modal, so the run loop keeps answering the computer that is waiting.
final class PairPanel: NSObject {
    private var panel: NSPanel?
    private var id = ""
    private var answer: ((String, Bool) -> Void)?

    func show(_ p: PairPrompt, _ answer: @escaping (String, Bool) -> Void) {
        close()
        id = p.id
        self.answer = answer

        func label(_ text: String, _ font: NSFont) -> NSTextField {
            let l = NSTextField(wrappingLabelWithString: text)
            l.font = font
            l.alignment = .center
            l.isSelectable = false
            l.widthAnchor.constraint(equalToConstant: 280).isActive = true
            return l
        }
        let deny = NSButton(title: "Don't Allow", target: self, action: #selector(denied))
        deny.keyEquivalent = "\u{1b}"
        // no key equivalent: Return must never allow
        let allow = NSButton(title: "Allow", target: self, action: #selector(allowed))
        let buttons = NSStackView(views: [deny, allow])
        buttons.spacing = 12
        let stack = NSStackView(views: [
            label("\(p.name) wants to use this Mac's models", .boldSystemFont(ofSize: 13)),
            label(PairCrypto.spaced(p.number), .monospacedDigitSystemFont(ofSize: 34, weight: .bold)),
            label("Allow only if \(p.name) shows the same number.", .systemFont(ofSize: 11)),
            buttons,
        ])
        stack.orientation = .vertical
        stack.spacing = 12
        stack.edgeInsets = NSEdgeInsets(top: 16, left: 20, bottom: 16, right: 20)

        let w = NSPanel(contentRect: .zero, styleMask: [.titled], backing: .buffered, defer: false)
        w.title = "oMLX Widget"
        w.isReleasedWhenClosed = false
        w.hidesOnDeactivate = false
        w.level = .floating
        w.contentView = stack
        w.setContentSize(stack.fittingSize)
        w.initialFirstResponder = deny
        w.center()
        panel = w
        NSApp.activate(ignoringOtherApps: true)
        w.makeKeyAndOrderFront(nil)
        w.orderFrontRegardless()
        NSApp.requestUserAttention(.criticalRequest)
    }

    func close() {
        panel?.orderOut(nil)
        panel = nil
        answer = nil
    }

    @objc private func allowed() { answer?(id, true) }
    @objc private func denied() { answer?(id, false) }
}

// ── App ──────────────────────────────────────────────────────────────────────
/// Why a paired host could not be used, in words for the page.
struct RemoteProblem {
    let state: String    // unreachable | rejected | error
    let detail: String
}

final class Controller: NSObject, NSApplicationDelegate, WKScriptMessageHandler, WKNavigationDelegate {
    var window: NSWindow!
    var web: WKWebView!
    var timer: Timer?
    var ready = false
    let store = StatStore()
    let finder = HostFinder()
    var lifetime: [String: [String: Any]] = [:]   // model -> alltime stats
    var loadBase: [String: Int] = [:]             // model -> completion tokens when it loaded
    var profiles: [String: Any] = [:]             // model -> {active, list:[{name,label}]}
    var flags: [String: Any] = [:]                // model -> load-time switches
    var tickN = 0
    var flushN = 0

    // engine (host role)
    var engineBusy = false          // one engine.sh change at a time
    var installing = false
    var firstInstall = false        // the install screen owns the window
    var installError: String?
    var pairingCode: String?        // never sent to the page
    let pairHost = PairHost()
    let liveHost = LiveHost()
    // the client's speedometer
    var gauge = Gauge()
    var gaugeOrigin: String?        // the host `gauge` belongs to
    var liveTimer: Timer?
    var liveBusy = false
    var liveNext: TimeInterval = 0
    var monitorShowing = true
    var pairRelay: PairRelay?
    var pairTimer: Timer?
    let pairPanel = PairPanel()
    var pairListenerError = ""
    var release: Updater.Release?

    // client role
    var remoteKey: String?
    var remoteState: [String: Any] = ["state": "unpaired"]
    var remoteModelRows: [[String: Any]] = []
    var remoteBusy = false
    var remoteRejected = false      // stop polling until the user acts
    var remoteGeneration = 0        // drops answers from an earlier pairing
    var activeOrigin: String?       // the address that last answered
    var pairClient: PairClient?
    var clickState: [String: Any] = ["state": "idle"]
    var clickGeneration = 0

    var role: String? {
        get {
            let r = UserDefaults.standard.string(forKey: "role")
            return (r == "host" || r == "client") ? r : nil
        }
        set { UserDefaults.standard.set(newValue, forKey: "role") }
    }
    var remoteOrigin: String? {
        get { UserDefaults.standard.string(forKey: "remoteOrigin") }
        set { UserDefaults.standard.set(newValue, forKey: "remoteOrigin") }
    }
    /// The IPv4 address that last worked, for when the name does not.
    var remoteAddress: String? {
        get { UserDefaults.standard.string(forKey: "remoteAddress") }
        set { UserDefaults.standard.set(newValue, forKey: "remoteAddress") }
    }
    var remoteName: String {
        remoteOrigin.flatMap { URL(string: $0)?.host } ?? ""
    }
    var hasEngine: Bool {
        ["\(kRoot)/omlx/oMLX.app/Contents/MacOS/omlx-cli", "\(kRoot)/omlx/.venv/bin/omlx"]
            .contains { FileManager.default.isExecutableFile(atPath: $0) }
    }
    /// Which full-window screen is up: "choose", "install" or "" (none).
    var setupScreen: String {
        guard let r = role else { return "choose" }
        if r == "host" && (!hasEngine || (firstInstall && (installing || installError != nil))) {
            return "install"
        }
        return ""
    }

    func applicationDidFinishLaunching(_ n: Notification) {
        buildMainMenu()
        // An existing install means this Mac is already a host.
        if role == nil && hasEngine { role = "host" }

        let cfg = WKWebViewConfiguration()
        let ucc = WKUserContentController()
        ucc.add(self, name: "bridge")
        cfg.userContentController = ucc
        cfg.setValue(true, forKey: "drawsBackground")

        web = WKWebView(frame: .zero, configuration: cfg)
        web.navigationDelegate = self
        web.setValue(false, forKey: "drawsBackground")

        window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 380, height: 700),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.title = "oMLX"
        window.titlebarAppearsTransparent = true
        window.titleVisibility = .hidden
        window.isMovableByWindowBackground = true
        window.backgroundColor = NSColor(calibratedRed: 0.07, green: 0.08, blue: 0.10, alpha: 1)
        window.minSize = NSSize(width: 320, height: 380)
        let container = NSView(frame: NSRect(x: 0, y: 0, width: 380, height: 700))
        web.frame = container.bounds
        web.autoresizingMask = [.width, .height]
        container.addSubview(web)

        // Full-width strip along the very top.
        let topStrip = DragView(frame: NSRect(x: 0, y: 700 - 26, width: 380, height: 26))
        topStrip.autoresizingMask = [.width, .minYMargin]
        container.addSubview(topStrip)

        // The title row, stopping short of the Start/Stop button on the right.
        let titleStrip = DragView(frame: NSRect(x: 0, y: 700 - 26 - 36, width: 380 - 96, height: 36))
        titleStrip.autoresizingMask = [.width, .minYMargin]
        container.addSubview(titleStrip)

        window.contentView = container
        window.setFrameAutosaveName("OMLXWidgetWindow")
        window.center()
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)

        let html = Bundle.main.url(forResource: "index", withExtension: "html")!
        web.loadFileURL(html, allowingReadAccessTo: html.deletingLastPathComponent())
    }

    func webView(_ w: WKWebView, didFinish nav: WKNavigation!) {
        ready = true
        finder.onChange = { [weak self] hosts in self?.call("window.onHosts", hosts) }
        sendState()
        call("window.onVersion", ["version": Updater.version])
        enterRole()
        tick()
        // one quiet check a few seconds in, so startup is not blocked
        DispatchQueue.main.asyncAfter(deadline: .now() + 4) {
            self.checkAppUpdate(quiet: true)
        }
        timer?.invalidate()
        timer = Timer.scheduledTimer(withTimeInterval: kPoll, repeats: true) { [weak self] _ in self?.tick() }
        liveTimer?.invalidate()
        liveTimer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.liveTick() }
    }

    // ── roles ──
    func sendState() {
        call("window.onState", [
            "role": role ?? "",
            "setup": setupScreen,
            "installing": installing,
            "installError": installError ?? "",
            "hasEngine": hasEngine,
            "busy": engineBusy,
            "base": kBase,
            "paired": remoteOrigin != nil,
        ])
    }

    /// Start whatever the current role needs.
    func enterRole() {
        if role == "host" && hasEngine && !installing {
            DispatchQueue.main.asyncAfter(deadline: .now() + 3) { self.checkEngine() }
            share("status")     // starts click-to-connect if sharing is on
        }
        if role == "client" {
            finder.start()
            sendRemote()
            loadRemoteKey()
        }
    }

    func setRole(_ r: String) {
        guard r == "host" || r == "client" else { return }
        guard !engineBusy else { return toast("wait for oMLX to finish first") }
        role = r
        installError = nil
        firstInstall = false
        pairingCode = nil
        stopPairing()
        cancelClickPair()
        activeOrigin = nil
        finder.stop()
        remoteGeneration += 1
        remoteBusy = false
        remoteRejected = false
        remoteModelRows = []
        remoteState = ["state": "unpaired"]
        sendState()
        enterRole()
        tickN = 0
        tick()
    }

    // ── engine ──
    func install(tag: String?) {
        guard !engineBusy else { return toast("oMLX is busy, try again shortly") }
        engineBusy = true
        installing = true
        firstInstall = !hasEngine || (firstInstall && installError != nil)
        installError = nil
        sendState()
        var args = ["install"]
        if let t = tag { args.append(t) }
        runEngine(args, onLine: { line in
            self.call("window.onInstall", line)
        }, done: { r in
            self.engineBusy = false
            self.installing = false
            if r["ok"] as? Bool == true {
                self.installError = nil
                self.firstInstall = false
                self.toast("oMLX is installed and running")
            } else {
                let why = (r["error"] as? String) ?? "The install did not finish."
                self.installError = why
                if !self.firstInstall { self.toast("update failed: \(why)") }
            }
            self.sendState()
            if self.hasEngine { self.checkEngine() }
            self.share("status")
            self.tick()
        })
    }

    func checkEngine() {
        guard role == "host", hasEngine, !installing else { return }
        runEngine(["check"]) { r in
            if r["ok"] as? Bool == true {
                self.call("window.onEngine", r)
                return
            }
            // Offline: still show which version is installed.
            let why = (r["error"] as? String) ?? "version check failed"
            runEngine(["status"]) { s in
                var out = s
                out["checkError"] = why
                self.call("window.onEngine", out)
            }
        }
    }

    func serverControl(_ action: String) {
        guard role == "host" else { return }
        guard !engineBusy else { return toast("oMLX is busy, try again shortly") }
        engineBusy = true
        sendState()
        toast(action == "stop" ? "stopping server…" : "\(action)ing server…")
        runEngine([action]) { r in
            self.engineBusy = false
            self.sendState()
            if r["ok"] as? Bool == true {
                self.toast(action == "stop" ? "server stopped" : "server \(action)ed")
            } else {
                self.toast((r["error"] as? String) ?? "\(action) failed")
            }
            self.tick()
        }
    }

    /// `share status|on|off|newkey`. The pairing code stays on this side.
    func share(_ op: String) {
        guard role == "host", hasEngine else { return }
        let changes = op != "status"
        if changes {
            guard !engineBusy else { return toast("oMLX is busy, try again shortly") }
            engineBusy = true
            stopPairing()       // a pending request was for the old setting or key
            sendState()
            call("window.onShare", ["working": true])
        }
        runEngine(["share", op]) { r in
            if changes {
                self.engineBusy = false
                self.sendState()
            }
            guard self.role == "host" else { return }
            let ok = r["ok"] as? Bool == true
            var out: [String: Any] = ["working": false, "ok": ok]
            if ok {
                let enabled = (r["enabled"] as? Bool) ?? false
                self.pairingCode = enabled ? (r["pairing"] as? String) : nil
                out["enabled"] = enabled
                out["url"] = (r["url"] as? String) ?? ""
                out["canPair"] = self.pairingCode != nil
                // not from a status check that overtook a change still running
                if changes || !self.engineBusy { self.updatePairing() }
                if op == "newkey" { self.toast("client key reset — pair your other Macs again") }
            } else {
                out["error"] = (r["error"] as? String) ?? "could not change sharing"
            }
            self.call("window.onShare", out)
        }
    }

    // ── click-to-connect, host side ──
    /// Listen while this Mac is sharing, and only then.
    func updatePairing() {
        guard role == "host", let code = pairingCode, let p = Pairing.parse(code) else { return stopPairing() }
        pairHost.hostName = Host.current().localizedName ?? p.host
        pairHost.port = p.port
        liveHost.key = p.key
        if pairRelay == nil {
            guard let script = Bundle.main.url(forResource: "pair_relay", withExtension: "py") else {
                return pairListener("part of the app is missing")
            }
            let relay = PairRelay(python: { pairRelayPython(root: kRoot) }, script: script.path) {
                [weak self] path, body, ip in
                guard let self = self else { return (503, [:]) }
                // apart from pairing, so an attempt under way is left alone
                return path == "/live" ? self.liveHost.handle(body) : self.pairHost.handle(path, body, ip: ip)
            }
            relay.onState = { [weak self] why in self?.pairListener(why ?? "") }
            pairHost.onPrompt = { [weak self] prompt in
                self?.pairPanel.show(prompt) { id, allow in self?.answerPairing(id, allow) }
            }
            pairHost.onDismiss = { [weak self] in self?.pairPanel.close() }
            pairRelay = relay
            relay.start()
            pairTimer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
                self?.pairHost.tick()
            }
        }
        pairListener(pairListenerError)
    }

    func answerPairing(_ id: String, _ allow: Bool) {
        if allow, let code = pairingCode {
            if !pairHost.approve(id, pairing: code) { toast("that request is no longer waiting") }
        } else {
            pairHost.deny(id)
        }
    }

    func pairListener(_ error: String) {
        pairListenerError = error
        call("window.onListener", ["error": error])
    }

    func stopPairing() {
        pairTimer?.invalidate()
        pairTimer = nil
        pairRelay?.stop()
        pairRelay = nil
        pairHost.reset()
        liveHost.key = nil
        pairPanel.close()
        pairListener("")
    }

    /// Put a secret on the clipboard, marked so clipboard managers skip it.
    func copySecret(_ s: String) {
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(s, forType: .string)
        pb.setString("", forType: NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType"))
    }

    // ── app update ──
    func checkAppUpdate(quiet: Bool) {
        Updater.check { found, why in
            DispatchQueue.main.async {
                let available = found.map { Updater.isNewer($0.version, than: Updater.version) } ?? false
                self.release = available ? found : nil
                if quiet && !available { return }
                var out: [String: Any] = ["version": Updater.version, "available": available]
                if let f = found { out["latest"] = f.version }
                if found == nil { out["error"] = why ?? "could not check for updates" }
                self.call("window.onUpdate", out)
            }
        }
    }

    func applyAppUpdate() {
        guard !engineBusy else { return toast("wait for oMLX to finish first") }
        guard let r = release else { return checkAppUpdate(quiet: false) }
        engineBusy = true
        sendState()
        call("window.onUpdating", true)
        Updater.apply(r, log: { m in DispatchQueue.main.async { self.toast(m) } },
                      done: { ok, msg in
            DispatchQueue.main.async {
                self.engineBusy = false
                self.toast(msg)
                if ok {
                    self.store.flush()
                    // the swap script is waiting for this process to exit
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { NSApp.terminate(nil) }
                } else {
                    self.sendState()
                    self.call("window.onUpdating", false)
                }
            }
        })
    }

    // ── client ──
    func sendRemote() {
        var out = remoteState
        out["host"] = remoteName
        out["origin"] = remoteOrigin ?? ""
        out["models"] = remoteModelRows
        out["address"] = remoteAddress ?? ""
        call("window.onRemote", out)
    }

    /// Where to try a host, in order: its name, the address Bonjour gives for it,
    /// then one that worked before.
    func origins(_ host: String, _ port: Int, known: String?) -> [String] {
        var out: [String] = []
        for h in [host, finder.address(of: host), known].compactMap({ $0 }) {
            let origin = "http://\(h):\(port)"
            if !out.contains(origin) { out.append(origin) }
        }
        return out
    }

    /// Remember the address behind `origin` if it was used by number.
    func remember(_ origin: String) {
        activeOrigin = origin
        if let h = URL(string: origin)?.host, isIPv4(h) { remoteAddress = h }
    }

    /// Off the main thread: the Keychain may put up a permission prompt.
    func loadRemoteKey() {
        guard let origin = remoteOrigin else { return }
        if remoteKey != nil { return pollRemote() }
        remoteState = ["state": "connecting"]
        sendRemote()
        DispatchQueue.global().async {
            let key = Keychain.load()
            DispatchQueue.main.async {
                // a new pairing or "forget" while we waited wins
                guard self.role == "client", self.remoteOrigin == origin, self.remoteKey == nil else { return }
                if let k = key {
                    self.remoteKey = k
                    self.pollRemote()
                } else {
                    self.remoteState = ["state": "error",
                                        "detail": "The saved key could not be read from the Keychain. Paste a pairing code again."]
                    self.sendRemote()
                }
            }
        }
    }

    /// Turn a reply into the state the page shows. nil means it was fine.
    func remoteProblem(_ r: RemoteReply, host: String) -> RemoteProblem? {
        if let f = r.failure {
            return RemoteProblem(state: "unreachable", detail: "Can't reach \(host). Check that it is awake, on the same network and sharing is on. (\(f))")
        }
        if r.code == 401 || r.code == 403 {
            return RemoteProblem(state: "rejected", detail: "\(host) rejected the key. It may have been reset: click Connect next to it again, or paste a new pairing code.")
        }
        if r.code == 503 { return RemoteProblem(state: "error", detail: "\(host) is still starting up.") }
        if r.code != 200 || r.json?["models"] == nil {
            return RemoteProblem(state: "error", detail: "Unexpected reply from \(host) (HTTP \(r.code)).")
        }
        return nil
    }

    func pollRemote() {
        guard role == "client", !remoteBusy, !remoteRejected,
              let origin = remoteOrigin, let key = remoteKey else { return }
        remoteBusy = true
        let generation = remoteGeneration
        let host = remoteName
        let port = URL(string: origin)?.port ?? 8000
        remoteRequest(any: origins(host, port, known: remoteAddress), key: key,
                      "/v1/models/status") { r, used in
            guard generation == self.remoteGeneration else { return }
            if r.code == 200 { self.remember(used) }
            if let problem = self.remoteProblem(r, host: host) {
                self.remoteBusy = false
                self.remoteRejected = problem.state == "rejected"
                if problem.state == "rejected" { self.remoteModelRows = [] }
                self.remoteState = ["state": problem.state, "detail": problem.detail]
                self.sendRemote()
                return
            }
            self.remoteModelRows = remoteModelList(r.json ?? [:])
            remoteRequest(used, key: key, "/api/status") { s in
                guard generation == self.remoteGeneration else { return }
                self.remoteBusy = false
                var state: [String: Any] = ["state": "ok"]
                if s.code == 200, let j = s.json {
                    state["version"] = (j["version"] as? String) ?? ""
                    // usage.js checks and adds these up
                    state["usage"] = j.filter { kUsageFields.contains($0.key) }
                }
                self.remoteState = state
                self.sendRemote()
            }
        }
    }

    // ── the speedometer ──
    /// Each host keeps its own maximum.
    func syncGauge() {
        guard gaugeOrigin != remoteOrigin else { return }
        if gauge.dueSave(at: uptime, closing: true) { saveMax() }
        gaugeOrigin = remoteOrigin
        let saved = UserDefaults.standard.dictionary(forKey: "maxTps")
        gauge = Gauge(max: gaugeOrigin.flatMap { saved?[$0] as? Double })
        liveNext = 0
    }

    func saveMax() {
        guard let origin = gaugeOrigin else { return }
        var saved = UserDefaults.standard.dictionary(forKey: "maxTps") ?? [:]
        saved[origin] = gauge.max
        UserDefaults.standard.set(saved, forKey: "maxTps")
    }

    private var uptime: TimeInterval { ProcessInfo.processInfo.systemUptime }

    func sendGauge() {
        syncGauge()
        let average = (remoteState["usage"] as? [String: Any])?["avg_generation_tps"] as? Double
        let v = gauge.view(average: average, at: uptime)
        call("window.onGauge", [
            "shows": v.shows, "value": v.value as Any? ?? NSNull(), "full": v.full, "fraction": v.fraction,
            "max": gauge.max as Any? ?? NSNull(), "average": believableSpeed(average) as Any? ?? NSNull(),
            "unavailable": gauge.unavailable,
        ])
    }

    /// Once a second: ask the host how fast it is going, while someone can see it.
    func liveTick() {
        guard role == "client" else { return }
        syncGauge()
        let now = uptime
        if gauge.dueSave(at: now) { saveMax() }
        guard remoteState["state"] as? String == "ok", monitorShowing,
              window.isVisible, !window.isMiniaturized, !NSApp.isHidden else { return }
        sendGauge()
        guard !liveBusy, now >= liveNext, let key = remoteKey,
              let host = (activeOrigin ?? remoteOrigin).flatMap({ URL(string: $0)?.host }) else { return }
        liveBusy = true
        let generation = remoteGeneration
        pairHTTP(host: host, port: kPairPort, timeout: 3)("/live", liveRequest(key: key)) { code, j in
            self.liveBusy = false
            guard generation == self.remoteGeneration else { return }
            self.gauge.sample(code == 200 ? parseLive(j) : nil, at: self.uptime)
            // a little early, so that the timer does not skip a turn
            self.liveNext = now + self.gauge.interval - 0.2
            self.sendGauge()
        }
    }

    /// What was typed or pasted: a pairing code, or the host's bare address.
    func pair(_ text: String) {
        guard role == "client" else { return }
        cancelClickPair()
        if let p = Pairing.parse(text) { return verify(p, address: nil) }
        if !text.hasPrefix("omlx:"), let a = pairAddress(text) {
            // the host shows its models address, with that port
            return clickPair(a.host, port: a.port == 8000 ? nil : a.port)
        }
        call("window.onPaired", ["ok": false, "detail": "That isn't a pairing code or an address. A code starts with omlx:// — use Copy pairing code on the host."])
    }

    /// Verify a pairing string, then remember it. A rejected key is not saved.
    /// `address` is the IPv4 address click-to-connect just used.
    func verify(_ p: Pairing, address: String?) {
        func result(_ ok: Bool, _ detail: String) {
            call("window.onPaired", ["ok": ok, "detail": detail])
        }
        remoteGeneration += 1
        let generation = remoteGeneration
        remoteBusy = true
        remoteRequest(any: origins(p.host, p.port, known: address), key: p.key,
                      "/v1/models/status") { r, used in
            guard generation == self.remoteGeneration else { return }
            self.remoteBusy = false
            let problem = self.remoteProblem(r, host: p.host)
            if let bad = problem, bad.state == "rejected" {
                return result(false, bad.detail)
            }
            // another host's numbers must not be taken for this one's
            self.remoteState["usage"] = nil
            self.remoteOrigin = p.origin
            self.remoteAddress = address
            self.activeOrigin = nil
            if r.code == 200 { self.remember(used) }
            self.remoteKey = p.key
            self.remoteRejected = false
            let saved = Keychain.save(p.key)
            let note = saved ? "" : " The key could not be saved to the Keychain, so paste it again next launch."
            if let bad = problem {
                self.remoteModelRows = []
                self.remoteState = ["state": bad.state, "detail": bad.detail]
                self.sendRemote()
                return result(false, "Saved. " + bad.detail + note)
            }
            result(true, "Paired with \(p.host)." + note)
            self.pollRemote()
        }
    }

    // ── click-to-connect, client side ──
    func clickStatus(_ state: [String: Any]) {
        clickState = state
        call("window.onClickPair", state)
    }

    func cancelClickPair() {
        clickGeneration += 1
        pairClient?.cancel()
        pairClient = nil
        clickStatus(["state": "idle"])
    }

    /// `host` is an IPv4 address or a name; `port` is the pairing listener's.
    func clickPair(_ host: String, port: Int?) {
        guard role == "client" else { return }
        cancelClickPair()
        let generation = clickGeneration
        clickStatus(["state": "connecting", "host": host])
        DispatchQueue.global().async {
            let ip = pairResolve(host)
            DispatchQueue.main.async {
                guard generation == self.clickGeneration else { return }
                guard let ip = ip else {
                    return self.clickStatus(["state": "failed", "detail": "Can't find \(host) on this network."])
                }
                let client = PairClient(name: Host.current().localizedName ?? "A Mac",
                                        send: pairHTTP(host: ip, port: port ?? kPairPort))
                self.pairClient = client
                client.start(onNumber: { number in
                    self.clickStatus(["state": "number", "host": host, "number": PairCrypto.spaced(number)])
                }, onDone: { outcome in
                    self.pairClient = nil
                    switch outcome {
                    case .failed(let why):
                        self.clickStatus(["state": "failed", "detail": why])
                    case .paired(let code):
                        self.clickStatus(["state": "idle"])
                        guard let p = Pairing.parse(code) else {
                            return self.clickStatus(["state": "failed", "detail": "That Mac sent an unusable pairing code."])
                        }
                        self.verify(p, address: ip)
                    }
                })
            }
        }
    }

    func forgetRemote() {
        remoteGeneration += 1
        remoteBusy = false
        remoteRejected = false
        cancelClickPair()
        remoteOrigin = nil
        remoteAddress = nil
        activeOrigin = nil
        remoteKey = nil
        remoteModelRows = []
        remoteState = ["state": "unpaired"]
        Keychain.delete()
        sendRemote()
    }

    func testRemote(_ model: String) {
        guard let origin = activeOrigin ?? remoteOrigin, let key = remoteKey, !model.isEmpty else {
            return toast("pair with a host and pick a model first")
        }
        let body: [String: Any] = [
            "model": model,
            "messages": [["role": "user", "content": "Reply with: ok"]],
            "max_tokens": 900,
        ]
        remoteRequest(origin, key: key, "/v1/chat/completions", body: body, timeout: 300) { r in
            var ok = false
            var detail = r.failure ?? "unexpected reply"
            var tps: Double = 0
            if r.failure == nil, let j = r.json {
                if let e = j["error"] as? [String: Any] {
                    detail = (e["message"] as? String) ?? "\(e)"
                } else if let e = j["detail"] as? String {
                    detail = e
                } else if let ch = j["choices"] as? [[String: Any]], !ch.isEmpty {
                    ok = true
                    detail = "model answered"
                    tps = (j["usage"] as? [String: Any])?["generation_tokens_per_second"] as? Double ?? 0
                    self.gauge.testSpeed(tps, at: self.uptime)
                }
            }
            self.call("window.onRemoteTest", ["ok": ok, "status": r.code, "detail": detail, "model": model, "tps": tps])
        }
    }

    func applyRemote(model: String, home: String) {
        // the address that answers: Hermes has no fallback of its own
        guard let origin = activeOrigin ?? remoteOrigin, let key = remoteKey else { return toast("pair with a host first") }
        guard !model.isEmpty, !home.isEmpty else { return toast("pick a model and a Hermes profile") }
        let row = remoteModelRows.first(where: { ($0["id"] as? String) == model })
        let ctx = (row?["ctx"] as? Int) ?? 0
        runHermes(["apply", "--home", home, "--model", model, "--base-url", "\(origin)/v1",
                   "--ctx", String(ctx)], key: key) { j in
            let ok = (j["ok"] as? Bool) ?? false
            let warning = (j["warning"] as? String) ?? ""
            let detail = ok ? (warning.isEmpty ? "Configured. Restart Hermes to use it." : warning)
                            : "Failed: \((j["error"] as? String) ?? "unknown")"
            self.call("window.onRemoteApplied", ["ok": ok, "detail": detail])
            self.listHermes()
        }
    }

    func listHermes() {
        runHermes(["list"]) { j in self.call("window.onHermes", j) }
    }

    // ── polling ──
    // Collect all endpoints, then push one snapshot to the page.
    func tick() {
        guard ready, setupScreen.isEmpty else { return }
        if role == "client" {
            tickN += 1
            if tickN % 4 == 0 { pollRemote() }
            return
        }
        let group = DispatchGroup()
        var activity: Any?, tasks: Any?, models: Any?, stats: Any?
        let gpu = gpuUtilization()

        group.enter(); getJSON("/admin/api/activity")   { activity = $0; group.leave() }
        group.enter(); getJSON("/admin/api/hf/tasks")   { tasks    = $0; group.leave() }
        group.enter(); getJSON("/v1/models/status")     { models   = $0; group.leave() }
        group.enter(); getJSON("/admin/api/stats")      { stats    = $0; group.leave() }

        group.notify(queue: .main) { [weak self] in
            guard let self = self, self.role == "host" else { return }
            let up = activity != nil || models != nil
            var snap: [String: Any] = ["up": up, "t": Date().timeIntervalSince1970, "alias": kAlias]
            if let g = gpu { snap["gpu"] = g }
            if let a = activity as? [String: Any], let am = a["active_models"] { snap["activity"] = am }
            if let a = activity as? [String: Any] { self.liveHost.record(a) }
            if let t = tasks as? [String: Any], let tt = t["tasks"] { snap["tasks"] = tt }
            if let m = models as? [String: Any] { snap["models"] = m }
            // Observe live decode rate per model for peak/low.
            if let am = (activity as? [String: Any])?["active_models"] as? [String: Any],
               let rows = am["models"] as? [[String: Any]] {
                for r in rows {
                    guard let id = r["id"] as? String else { continue }
                    let gen = (r["generating"] as? [[String: Any]]) ?? []
                    let tps = gen.reduce(0.0) { $0 + (($1["tokens_per_second"] as? Double) ?? 0) }
                    // the first moments of a reply would record an impossible peak
                    if steadyRows(gen) { self.store.observe(id, tps) }
                }
            }

            // Track load baselines so "since loaded" resets on unload.
            if let ms = (models as? [String: Any])?["models"] as? [[String: Any]] {
                for m in ms {
                    guard let id = m["id"] as? String else { continue }
                    let loaded = (m["loaded"] as? Bool) ?? false
                    if !loaded {
                        self.loadBase[id] = nil
                    } else if self.loadBase[id] == nil {
                        let n = (self.lifetime[id]?["completion"] as? Int) ?? 0
                        self.loadBase[id] = n
                    }
                }
            }

            // Attach the cached lifetime numbers plus the widget's own extremes.
            var per: [String: Any] = [:]
            for (id, lt) in self.lifetime {
                var row = lt
                if let st = self.store.stats[id] {
                    row["peak"] = st.peak
                    row["low"] = st.low
                }
                if let base = self.loadBase[id], let now = lt["completion"] as? Int {
                    row["since_load"] = max(0, now - base)
                }
                per[id] = row
            }
            snap["per"] = per
            snap["profiles"] = self.profiles
            snap["flags"] = self.flags

            self.flushN += 1
            if self.flushN % 10 == 0 { self.store.flush() }

            if let st = stats as? [String: Any] {
                // only the counters the graphs need — the full payload is large
                snap["stats"] = [
                    "completion_tokens": st["total_completion_tokens"] ?? 0,
                    "prompt_tokens":     st["total_prompt_tokens"] ?? 0,
                    "requests":          st["total_requests"] ?? 0,
                    "avg_gen_tps":       st["avg_generation_tps"] ?? 0,
                    "avg_prefill_tps":   st["avg_prefill_tps"] ?? 0,
                    "cache_efficiency":  st["cache_efficiency"] ?? 0,
                ]
            }
            self.call("window.render", snap)

            self.tickN += 1
            if self.tickN % 4 == 1,
               let ms = (models as? [String: Any])?["models"] as? [[String: Any]] {
                self.refreshLifetime(ms.compactMap { $0["id"] as? String })
                self.refreshProfiles()
            }
        }
    }

    /// Per-model persisted totals. Cheap but not worth polling at 1.5s, so this
    /// runs every fourth tick.
    func refreshLifetime(_ ids: [String]) {
        for id in ids {
            getJSON("/admin/api/stats?scope=alltime&model=\(enc(id))") { [weak self] r in
                guard let d = r as? [String: Any] else { return }
                DispatchQueue.main.async {
                    self?.lifetime[id] = [
                        "completion": (d["total_completion_tokens"] as? Int) ?? 0,
                        "prompt":     (d["total_prompt_tokens"] as? Int) ?? 0,
                        "requests":   (d["total_requests"] as? Int) ?? 0,
                        "avg":        (d["avg_generation_tps"] as? Double) ?? 0,
                    ]
                }
            }
        }
    }

    /// Each model's saved profiles and which one is applied, plus its load-time
    /// switches. The applied profile is what plain requests (and so the alias) get.
    func refreshProfiles(_ done: (() -> Void)? = nil) {
        getJSON("/admin/api/models") { [weak self] r in
            guard let self = self,
                  let ms = (r as? [String: Any])?["models"] as? [[String: Any]] else { return }
            let group = DispatchGroup()
            var out: [String: Any] = [:]
            var switches: [String: Any] = [:]
            let lock = NSLock()
            for m in ms {
                guard let id = m["id"] as? String else { continue }
                let settings = (m["settings"] as? [String: Any]) ?? [:]
                let active = settings["active_profile_name"] as? String
                switches[id] = [
                    "type": (m["config_model_type"] as? String) ?? "",
                    "trust": (settings["trust_remote_code"] as? Bool) ?? false,
                    "ple": (settings["qwen4_ple_ssd_offload"] as? Bool) ?? false,
                    "pleSupported": (m["qwen4_ple_ssd_offload_supported"] as? Bool) ?? true,
                    "pleForced": (m["qwen4_ple_ssd_offload_forced"] as? Bool) ?? false,
                ]
                group.enter()
                getJSON("/admin/api/models/\(self.enc(id))/profiles") { p in
                    let list = ((p as? [String: Any])?["profiles"] as? [[String: Any]] ?? []).map {
                        ["name": $0["name"] ?? "", "label": $0["display_name"] ?? $0["name"] ?? ""]
                    }
                    lock.lock()
                    out[id] = ["active": active ?? "", "list": list]
                    lock.unlock()
                    group.leave()
                }
            }
            group.notify(queue: .main) {
                self.profiles = out
                self.flags = switches
                done?()
            }
        }
    }

    /// Apply a profile to a model. "" means the model's own settings, which
    /// are kept as a hidden `model-defaults` profile so they can come back.
    func useProfile(_ model: String, _ name: String) {
        let path = "/admin/api/models/\(enc(model))"
        toast("switching \(model) to \(name.isEmpty ? "model defaults" : name)…")
        getJSON("/admin/api/models") { r in
            let ms = (r as? [String: Any])?["models"] as? [[String: Any]] ?? []
            let settings = ms.first { ($0["id"] as? String) == model }?["settings"] as? [String: Any] ?? [:]
            let finish: () -> Void = {
                let target = name.isEmpty ? kDefaultsProfile : self.enc(name)
                sendJSON("POST", "\(path)/profiles/\(target)/apply") { a in
                    DispatchQueue.main.async {
                        if let err = errorDetail(a) { self.toast("switch failed: \(err)") }
                        else { self.toast("\(model): \(name.isEmpty ? "model defaults" : name)") }
                        self.refreshProfiles { self.tick() }
                    }
                }
            }
            // No profile applied: the live settings are the model's own, so
            // snapshot them before a profile overwrites them.
            guard settings["active_profile_name"] as? String == nil else { return finish() }
            let own = settings.filter { !kNotInProfile.contains($0.key) && !($0.value is NSNull) }
            sendJSON("PUT", "\(path)/profiles/\(kDefaultsProfile)", body: ["settings": own]) { u in
                if errorDetail(u) == nil { return finish() }
                sendJSON("POST", "\(path)/profiles", body: [
                    "name": kDefaultsProfile, "display_name": "Model defaults", "settings": own,
                ]) { c in
                    if let err = errorDetail(c) {
                        DispatchQueue.main.async { self.toast("could not save model defaults: \(err)") }
                    } else { finish() }
                }
            }
        }
    }

    /// Percent-encode a single path/query component.
    func enc(_ s: String) -> String {
        s.addingPercentEncoding(withAllowedCharacters: .alphanumerics.union(.init(charactersIn: "-._~"))) ?? s
    }

    /// Invoke a JS function with one JSON argument. JSON is a valid JavaScript
    /// literal, so nothing needs quoting by hand. Main thread only.
    func call(_ fn: String, _ arg: Any) {
        guard web != nil,
              let d = try? JSONSerialization.data(withJSONObject: arg, options: [.fragmentsAllowed]),
              let j = String(data: d, encoding: .utf8) else { return }
        web.evaluateJavaScript("\(fn) && \(fn)(\(j))", completionHandler: nil)
    }

    func toast(_ msg: String) {
        call("window.toast", msg)
    }

    func userContentController(_ u: WKUserContentController, didReceive m: WKScriptMessage) {
        guard let body = m.body as? [String: Any], let action = body["action"] as? String else { return }
        let arg = body["arg"] as? String ?? ""

        switch action {
        // ── roles and setup ──
        case "chooseRole":
            setRole(arg)
            if role == "host" && !hasEngine { install(tag: nil) }
        case "setRole":
            setRole(arg)
        case "install":
            install(tag: nil)
        case "dismissInstallError":
            firstInstall = false
            installError = nil
            sendState()
            tick()

        // ── engine ──
        case "start", "stop", "restart":
            serverControl(action)
        case "engineCheck":
            checkEngine()
        case "engineUpdate":
            guard role == "host", !arg.isEmpty else { return }
            install(tag: arg)

        // ── sharing ──
        case "shareStatus":
            share("status")
        case "share":
            guard ["on", "off", "newkey"].contains(arg) else { return }
            share(arg)
        case "copyPairing":
            guard let code = pairingCode else { return toast("turn sharing on first") }
            copySecret(code)
            toast("pairing code copied — paste it on your other Mac")
        case "copyKey":
            guard let key = localAPIKey() else { return toast("this server has no API key") }
            copySecret(key)
            toast("API key copied")

        // ── client ──
        case "findHosts":
            finder.start()
        case "pair":
            pair(arg)
        case "clickPair":
            guard let h = finder.hosts.first(where: { $0["name"] == arg }) else { return }
            // the address, not the name: not every computer can resolve .local
            let ip = h["ip"] ?? ""
            let name = (h["address"] ?? "").split(separator: ":").first.map { String($0) } ?? ""
            clickPair(ip.isEmpty ? name : ip, port: nil)
        case "cancelPair":
            cancelClickPair()
        case "forgetHost":
            forgetRemote()
        case "retryHost":
            remoteRejected = false
            if remoteKey == nil { loadRemoteKey() } else { pollRemote() }
        case "monitor":
            monitorShowing = arg == "1"
        case "resetMax":
            gauge.reset(at: uptime)
            saveMax()
            sendGauge()
        case "remoteState":
            sendRemote()
            sendGauge()
            call("window.onClickPair", clickState)
        case "remoteTest":
            testRemote(arg)
        case "remoteApply":
            applyRemote(model: (body["model"] as? String) ?? "", home: (body["home"] as? String) ?? "")

        // ── models ──
        case "load", "unload":
            // The page sends the base model id; profile ids are not loadable.
            toast("\(action)ing \(arg)…")
            sendJSON("POST", "/v1/models/\(enc(arg))/\(action)", timeout: 600) { r in
                DispatchQueue.main.async {
                    if let err = errorDetail(r) {
                        self.toast("\(action) failed: \(err)")
                    } else {
                        self.toast(action == "load" ? "loaded \(arg)" : "unloaded \(arg)")
                    }
                    self.tick()
                }
            }
        case "copy":
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.setString(arg, forType: .string)
            let n = arg.split(separator: "\n").count
            toast(n > 1 ? "copied \(n) lines" : "copied")
        case "delete":
            toast("deleting \(arg)…")
            sendJSON("DELETE", "/admin/api/hf/models/\(enc(arg))", timeout: 300) { r in
                DispatchQueue.main.async {
                    let ok = (r as? [String: Any])?["success"] as? Bool ?? true
                    let detail = (r as? [String: Any])?["detail"] as? String
                    self.toast(detail ?? (ok ? "deleted \(arg)" : "delete failed"))
                    self.tick()
                }
            }
        case "download":
            let repo = arg.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !repo.isEmpty else { return toast("enter a repo id") }
            toast("queuing \(repo)…")
            sendJSON("POST", "/admin/api/hf/download", body: ["repo_id": repo]) { r in
                DispatchQueue.main.async {
                    let d = r as? [String: Any]
                    self.toast((d?["detail"] as? String) ?? "queued \(repo)")
                    self.tick()
                }
            }
        case "cancel":
            sendJSON("POST", "/admin/api/hf/cancel/\(enc(arg))") { _ in
                DispatchQueue.main.async { self.toast("cancelled"); self.tick() }
            }
        case "search":
            let q = arg.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !q.isEmpty else { return }
            toast("searching…")
            getJSON("/admin/api/hf/search?limit=25&mlx_only=true&q=\(enc(q))") { r in
                DispatchQueue.main.async {
                    let list = (r as? [String: Any])?["models"] ?? []
                    self.call("window.onSearch", list)
                }
            }
        case "serve":
            let target = arg
            toast("routing '\(kAlias)' to \(target)…")
            // Move the alias: clear it wherever it sits, then set it on the target.
            getJSON("/v1/models/status") { st in
                let models = (st as? [String: Any])?["models"] as? [[String: Any]] ?? []
                let holders = models.compactMap { m -> String? in
                    guard let id = m["id"] as? String,
                          (m["model_alias"] as? String) == kAlias, id != target else { return nil }
                    return id
                }
                let group = DispatchGroup()
                for id in holders {
                    group.enter()
                    sendJSON("PUT", "/admin/api/models/\(self.enc(id))/settings",
                             body: ["model_alias": NSNull()]) { _ in group.leave() }
                }
                group.notify(queue: .main) {
                    sendJSON("PUT", "/admin/api/models/\(self.enc(target))/settings",
                             body: ["model_alias": kAlias]) { r in
                        let err = errorDetail(r)
                        // Don't leave the alias pointing nowhere: give it back.
                        if err != nil, let prev = holders.first {
                            sendJSON("PUT", "/admin/api/models/\(self.enc(prev))/settings",
                                     body: ["model_alias": kAlias]) { _ in }
                        }
                        DispatchQueue.main.async {
                            self.toast(err.map { "serve failed: \($0)" } ?? "'\(kAlias)' → \(target)")
                            self.tick()
                        }
                    }
                }
            }
        case "useProfile":
            guard let model = body["model"] as? String else { return }
            useProfile(model, (body["profile"] as? String) ?? "")
        case "refreshModels":
            refreshProfiles { self.tick() }
        case "resetStats":
            store.reset(arg)
            toast("reset tps extremes for \(arg)")
            tick()

        // ── app update ──
        case "checkUpdate":
            toast("checking for updates…")
            checkAppUpdate(quiet: false)
        case "applyUpdate":
            applyAppUpdate()

        // ── Hermes on this Mac ──
        case "hermesList":
            listHermes()

        case "hermesApply":
            guard let home = body["home"] as? String, let model = body["model"] as? String
            else { return toast("pick a profile and a model") }
            let ctx = (body["ctx"] as? Int) ?? 0
            toast("writing \(home.split(separator: "/").last.map { String($0) } ?? "profile")…")
            runHermes(["apply", "--home", home, "--model", model,
                       "--base-url", "\(kBase)/v1",
                       "--ctx", String(ctx)], key: localAPIKey() ?? "local") { j in
                let ok = (j["ok"] as? Bool) ?? false
                let err = (j["error"] as? String) ?? ""
                let warn = (j["warning"] as? String) ?? ""
                self.toast(ok ? (warn.isEmpty ? "configured — restart Hermes" : warn)
                              : "failed: \(err)")
                self.listHermes()
            }

        case "hermesTest":
            // Exercise the real path a client takes and report oMLX's own words.
            let model = arg
            guard let url = URL(string: kBase + "/v1/chat/completions") else { return }
            toast("testing \(model)…")
            var r = URLRequest(url: url)
            r.httpMethod = "POST"
            r.timeoutInterval = 300
            r.setValue("application/json", forHTTPHeaderField: "Content-Type")
            authorize(&r)
            r.httpBody = try? JSONSerialization.data(withJSONObject: [
                "model": model,
                "messages": [["role": "user", "content": "Reply with: ok"]],
                "max_tokens": 900,
            ])
            URLSession.shared.dataTask(with: r) { d, resp, err in
                let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
                var detail = ""
                var ok = false
                if let err = err {
                    detail = err.localizedDescription
                } else if let d = d,
                          let j = try? JSONSerialization.jsonObject(with: d) as? [String: Any] {
                    if let e = j["error"] as? [String: Any] {
                        detail = (e["message"] as? String) ?? "\(e)"
                    } else if let e = j["detail"] as? String {
                        detail = e
                    } else if let ch = j["choices"] as? [[String: Any]], !ch.isEmpty {
                        ok = true
                        detail = "model answered"
                    } else {
                        detail = String(data: d, encoding: .utf8)?.prefix(300).description ?? "?"
                    }
                }
                let reply: [String: Any] = ["ok": ok, "status": code, "detail": detail, "model": model]
                DispatchQueue.main.async { self.call("window.onHermesTest", reply) }
            }.resume()

        case "limitsGet":
            gatherLimits { payload in
                DispatchQueue.main.async { self.call("window.onLimits", payload) }
            }
        case "api":
            let token = (body["token"] as? String) ?? ""
            proxyRequest((body["method"] as? String) ?? "GET",
                         (body["path"] as? String) ?? "", body["body"]) { status, json in
                DispatchQueue.main.async {
                    self.call("window.onApi", ["token": token, "status": status, "json": json ?? NSNull()])
                }
            }
        case "admin":
            if let url = URL(string: kBase + "/admin") { NSWorkspace.shared.open(url) }
        case "pin":
            self.window.level = arg == "1" ? .floating : .normal
        case "logs":
            NSWorkspace.shared.open(URL(fileURLWithPath: "\(kRoot)/logs"))
        default: break
        }
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard installing else { return .terminateNow }
        let a = NSAlert()
        a.messageText = "oMLX is still installing"
        a.informativeText = "Quitting now interrupts it. You would have to run the install again."
        a.addButton(withTitle: "Keep Installing")
        a.addButton(withTitle: "Quit Anyway")
        return a.runModal() == .alertSecondButtonReturn ? .terminateNow : .terminateCancel
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        window.makeKeyAndOrderFront(nil)
        return true
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ a: NSApplication) -> Bool { true }
    func applicationWillTerminate(_ n: Notification) {
        store.flush()
        if gauge.dueSave(at: uptime, closing: true) { saveMax() }
        stopPairing()
        pairClient?.cancel()
    }
}

// `OMLXWidget --dump-limits` prints what the Limits tab would receive and exits,
// so the data path can be checked against a live server without opening a window.
if CommandLine.arguments.contains("--dump-limits") {
    gatherLimits { payload in
        if let d = try? JSONSerialization.data(withJSONObject: payload, options: [.prettyPrinted, .sortedKeys]) {
            FileHandle.standardOutput.write(d)
            FileHandle.standardOutput.write(Data("\n".utf8))
        }
        exit(0)
    }
    RunLoop.main.run()
}

let app = NSApplication.shared
let c = Controller()
app.delegate = c
app.setActivationPolicy(.regular)
app.run()
