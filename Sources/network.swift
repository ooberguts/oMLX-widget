import Foundation
import Security

// ── API key (this Mac's own server) ──────────────────────────────────────────
/// Read only: engine.sh is the only thing that edits this file.
let kSettings = "\(kRoot)/omlx/data/settings.json"

func localAPIKey() -> String? {
    guard let d = FileManager.default.contents(atPath: kSettings),
          let j = try? JSONSerialization.jsonObject(with: d) as? [String: Any] else { return nil }
    let key = (j["auth"] as? [String: Any])?["api_key"] as? String
    return (key?.isEmpty ?? true) ? nil : key
}

/// Attach this Mac's key to a request for this Mac's own server.
/// Never use this for a remote host.
func authorize(_ r: inout URLRequest) {
    if let k = localAPIKey() { r.setValue("Bearer \(k)", forHTTPHeaderField: "Authorization") }
}

// ── Processes ────────────────────────────────────────────────────────────────
// Always an argument array, never a shell string: paths may contain spaces.

/// Run a program to completion. `input` is fed to stdin. Call off the main thread.
@discardableResult
func runProcess(_ exe: String, _ args: [String], env: [String: String]? = nil,
                input: Data? = nil, mergeErrors: Bool = true) -> (Int32, String) {
    let p = Process()
    p.executableURL = URL(fileURLWithPath: exe)
    p.arguments = args
    if let e = env { p.environment = e }
    let out = Pipe()
    p.standardOutput = out
    if mergeErrors { p.standardError = out } else { p.standardError = FileHandle.nullDevice }
    if let data = input {
        // Buffered in the pipe before launch, so a child that exits early
        // cannot raise SIGPIPE here. Only used for short secrets.
        let stdin = Pipe()
        stdin.fileHandleForWriting.write(data)
        try? stdin.fileHandleForWriting.close()
        p.standardInput = stdin
    } else {
        p.standardInput = FileHandle.nullDevice
    }
    do { try p.run() } catch { return (-1, error.localizedDescription) }
    let d = out.fileHandleForReading.readDataToEndOfFile()
    p.waitUntilExit()
    return (p.terminationStatus, String(data: d, encoding: .utf8) ?? "")
}

/// Splits a byte stream into JSON lines as it arrives.
final class JSONLines: @unchecked Sendable {
    private let lock = NSLock()
    private var buffer = Data()
    private var last: [String: Any]?
    private let onLine: (([String: Any]) -> Void)?

    init(_ onLine: (([String: Any]) -> Void)?) { self.onLine = onLine }

    func feed(_ d: Data) {
        lock.lock()
        defer { lock.unlock() }
        buffer.append(d)
        while let nl = buffer.firstIndex(of: 0x0A) {
            let line = Data(buffer[buffer.startIndex..<nl])
            buffer = Data(buffer[buffer.index(after: nl)...])
            parse(line)
        }
    }

    /// The final object printed, which is the helper's result.
    func finish() -> [String: Any]? {
        lock.lock()
        defer { lock.unlock() }
        if !buffer.isEmpty { parse(buffer); buffer = Data() }
        return last
    }

    private func parse(_ line: Data) {
        guard let j = try? JSONSerialization.jsonObject(with: line) as? [String: Any] else { return }
        last = j
        if j["ok"] == nil, let cb = onLine {
            DispatchQueue.main.async { cb(j) }
        }
    }
}

/// Run the bundled engine.sh. Progress lines arrive in `onLine` while it runs;
/// `done` always gets an object with a Bool `ok`. Both are called on the main thread.
func runEngine(_ args: [String], onLine: (([String: Any]) -> Void)? = nil,
               done: @escaping ([String: Any]) -> Void) {
    func fail(_ message: String) {
        DispatchQueue.main.async { done(["ok": false, "error": message]) }
    }
    guard let script = Bundle.main.url(forResource: "engine", withExtension: "sh") else {
        return fail("engine.sh is missing from the app. Download oMLX Widget again.")
    }
    let p = Process()
    p.executableURL = URL(fileURLWithPath: "/bin/zsh")
    p.arguments = ["-f", script.path] + args
    var env = ProcessInfo.processInfo.environment
    env["AI_ROOT"] = kRoot
    p.environment = env
    let pipe = Pipe()
    p.standardOutput = pipe
    p.standardError = FileHandle.nullDevice
    p.standardInput = FileHandle.nullDevice

    let lines = JSONLines(onLine)
    let eof = DispatchSemaphore(value: 0)
    pipe.fileHandleForReading.readabilityHandler = { h in
        let d = h.availableData
        if d.isEmpty {
            h.readabilityHandler = nil
            eof.signal()
        } else {
            lines.feed(d)
        }
    }
    p.terminationHandler = { proc in
        // A server started by the script may keep the pipe open, so do not
        // wait for end of file for ever.
        _ = eof.wait(timeout: .now() + 2)
        pipe.fileHandleForReading.readabilityHandler = nil
        var result = lines.finish() ?? [:]
        if result["ok"] as? Bool == nil || (proc.terminationStatus != 0 && result["ok"] as? Bool == true) {
            result = ["ok": false,
                      "error": "The engine helper stopped unexpectedly (exit \(proc.terminationStatus))."]
        }
        DispatchQueue.main.async { done(result) }
    }
    do { try p.run() } catch {
        pipe.fileHandleForReading.readabilityHandler = nil
        fail("Could not run the engine helper: \(error.localizedDescription)")
    }
}

/// Run the bundled hermes.py with the first Python that has PyYAML. The key, if
/// any, goes over stdin. `done` is called on the main thread.
func runHermes(_ args: [String], key: String? = nil, _ done: @escaping ([String: Any]) -> Void) {
    guard let script = Bundle.main.url(forResource: "hermes", withExtension: "py") else {
        return done(["error": "The Hermes helper is missing from the app."])
    }
    DispatchQueue.global().async {
        var plain = ProcessInfo.processInfo.environment
        plain["PYTHONHOME"] = nil
        plain["PYTHONPATH"] = nil
        plain["PYTHONDONTWRITEBYTECODE"] = "1"
        // The Python inside oMLX.app needs the same environment omlx-cli gives it.
        let pyRoot = "\(kRoot)/omlx/oMLX.app/Contents/Resources/Python"
        var bundled = plain
        bundled["PYTHONHOME"] = "\(pyRoot)/cpython-3.11"
        bundled["PYTHONPATH"] = "\(pyRoot)/framework-mlx-base/lib/python3.11/site-packages"
        bundled["PYTHONNOUSERSITE"] = "1"
        // Never /usr/bin/python3: without developer tools it only opens a dialog.
        let candidates: [(String, [String: String])] = [
            ("\(kHome)/.hermes/hermes-agent/venv/bin/python", plain),
            ("\(kHome)/.hermes/hermes-agent/.venv/bin/python", plain),
            ("\(kRoot)/omlx/.venv/bin/python", plain),
            ("\(pyRoot)/cpython-3.11/bin/python3", bundled),
        ]
        let found = candidates.first { c in
            FileManager.default.isExecutableFile(atPath: c.0)
                && runProcess(c.0, ["-c", "import yaml"], env: c.1).0 == 0
        }
        let result: [String: Any]
        if let py = found {
            var all = [script.path] + args
            if key != nil { all.append("--api-key-stdin") }
            let (code, out) = runProcess(py.0, all, env: py.1,
                                         input: key.map { Data(($0 + "\n").utf8) },
                                         mergeErrors: false)
            let line = out.split(separator: "\n").last.map { String($0) } ?? ""
            let j = try? JSONSerialization.jsonObject(with: Data(line.utf8)) as? [String: Any]
            if code != 0 {
                result = ["error": (j?["error"] as? String) ?? "The Hermes helper failed (exit \(code))."]
            } else {
                result = j ?? ["error": "The Hermes helper returned an unreadable answer."]
            }
        } else {
            result = ["error": "Hermes was not found on this Mac. Install Hermes Agent, then refresh."]
        }
        DispatchQueue.main.async { done(result) }
    }
}

// ── Pairing ──────────────────────────────────────────────────────────────────
struct Pairing {
    let host: String
    let port: Int
    let key: String
    var origin: String { "http://\(host):\(port)" }

    /// Strictly `omlx://HOST:PORT#KEY`. Anything else is rejected.
    static func parse(_ text: String) -> Pairing? {
        let s = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let scheme = "omlx://"
        guard s.hasPrefix(scheme) else { return nil }
        let rest = s.dropFirst(scheme.count)
        guard let hash = rest.firstIndex(of: "#") else { return nil }
        let authority = rest[rest.startIndex..<hash]
        let key = String(rest[rest.index(after: hash)...])
        guard let colon = authority.lastIndex(of: ":") else { return nil }
        let host = String(authority[authority.startIndex..<colon])
        let portText = String(authority[authority.index(after: colon)...])

        let letters = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
        let hostChars = CharacterSet(charactersIn: letters + ".-_")
        let digits = CharacterSet(charactersIn: "0123456789")
        guard !host.isEmpty, host.unicodeScalars.allSatisfy({ hostChars.contains($0) }),
              !portText.isEmpty, portText.unicodeScalars.allSatisfy({ digits.contains($0) }),
              let port = Int(portText), port > 0, port < 65536,
              !key.isEmpty, key.unicodeScalars.allSatisfy({ $0.value > 0x20 && $0.value < 0x7F })
        else { return nil }
        return Pairing(host: host, port: port, key: key)
    }
}

/// The paired host's client key. Kept in the Keychain, never in preferences.
enum Keychain {
    private static var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "ai.omlx.widget",
         kSecAttrAccount as String: "remote-client-key"]
    }

    static func save(_ key: String) -> Bool {
        SecItemDelete(query as CFDictionary)
        var q = query
        q[kSecValueData as String] = Data(key.utf8)
        return SecItemAdd(q as CFDictionary, nil) == errSecSuccess
    }

    static func load() -> String? {
        var q = query
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess,
              let d = out as? Data else { return nil }
        return String(data: d, encoding: .utf8)
    }

    static func delete() {
        SecItemDelete(query as CFDictionary)
    }
}

// ── Remote host ──────────────────────────────────────────────────────────────
// Only the inference and status APIs, only ever with the client key.

private let remoteSession = URLSession(configuration: .ephemeral)

struct RemoteReply {
    let code: Int
    let json: [String: Any]?
    let failure: String?     // transport failure: nothing came back
}

func remoteRequest(_ origin: String, key: String, _ path: String, body: [String: Any]? = nil,
                   timeout: TimeInterval = 10, _ done: @escaping (RemoteReply) -> Void) {
    guard let url = URL(string: origin + path) else {
        return done(RemoteReply(code: 0, json: nil, failure: "bad address"))
    }
    var r = URLRequest(url: url)
    r.timeoutInterval = timeout
    r.setValue("Bearer \(key)", forHTTPHeaderField: "Authorization")
    if let b = body {
        r.httpMethod = "POST"
        r.setValue("application/json", forHTTPHeaderField: "Content-Type")
        r.httpBody = try? JSONSerialization.data(withJSONObject: b)
    }
    remoteSession.dataTask(with: r) { d, resp, err in
        let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
        let json = d.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
        let failure = err?.localizedDescription
        DispatchQueue.main.async { done(RemoteReply(code: code, json: json, failure: failure)) }
    }.resume()
}

/// The text models a host offers, alias first.
func remoteModelList(_ json: [String: Any]) -> [[String: Any]] {
    var out: [[String: Any]] = []
    for m in (json["models"] as? [[String: Any]]) ?? [] {
        guard let id = m["id"] as? String, m["source_model_id"] as? String == nil else { continue }
        let type = (m["model_type"] as? String) ?? "llm"
        guard type == "llm" || type == "vlm" else { continue }
        let ctx = (m["max_context_window"] as? Int) ?? 0
        let loaded = (m["loaded"] as? Bool) ?? false
        out.append(["id": id, "ctx": ctx, "loaded": loaded, "alias": false])
        if let alias = m["model_alias"] as? String, !alias.isEmpty {
            out.insert(["id": alias, "ctx": ctx, "loaded": loaded, "alias": true, "target": id], at: 0)
        }
    }
    return out
}

// ── Addresses that work ──
/// Try each origin in turn, moving on only when nothing came back. `done` gets
/// the reply and the origin that gave it, or the first failure.
func remoteRequest(any origins: [String], key: String, _ path: String, first: RemoteReply? = nil,
                   _ done: @escaping (RemoteReply, String) -> Void) {
    remoteRequest(origins[0], key: key, path) { r in
        let rest = Array(origins.dropFirst())
        if r.failure == nil { return done(r, origins[0]) }
        if rest.isEmpty { return done(first ?? r, origins[0]) }
        remoteRequest(any: rest, key: key, path, first: first ?? r, done)
    }
}

// ── Discovery ────────────────────────────────────────────────────────────────
/// Finds hosts that omlxctl advertises over Bonjour as `_omlx._tcp`. This only
/// shows where they are; the key comes from a pairing code or click-to-connect.
final class HostFinder: NSObject, NetServiceBrowserDelegate, NetServiceDelegate {
    private var browser: NetServiceBrowser?
    private var pending: [NetService] = []
    private var found: [String: (address: String, ip: String)] = [:]   // by service name
    var onChange: (([[String: String]]) -> Void)?

    var hosts: [[String: String]] {
        found.sorted { $0.key < $1.key }
            .map { ["name": $0.key, "address": $0.value.address, "ip": $0.value.ip] }
    }

    /// The IPv4 address Bonjour gave for a host name.
    func address(of host: String) -> String? {
        found.values.first {
            !$0.ip.isEmpty && $0.address.lowercased().hasPrefix(host.lowercased() + ":")
        }?.ip
    }

    func start() {
        stop()
        publish()
        let b = NetServiceBrowser()
        b.delegate = self
        b.searchForServices(ofType: "_omlx._tcp.", inDomain: "local.")
        browser = b
    }

    func stop() {
        browser?.stop()
        browser = nil
        pending = []
        found = [:]
    }

    func netServiceBrowser(_ b: NetServiceBrowser, didFind s: NetService, moreComing: Bool) {
        pending.append(s)
        s.delegate = self
        s.resolve(withTimeout: 5)
    }

    func netServiceBrowser(_ b: NetServiceBrowser, didRemove s: NetService, moreComing: Bool) {
        found[s.name] = nil
        publish()
    }

    func netServiceDidResolveAddress(_ s: NetService) {
        guard var host = s.hostName, s.port > 0 else { return }
        if host.hasSuffix(".") { host.removeLast() }
        found[s.name] = ("\(host):\(s.port)", ipv4(s.addresses ?? []))
        publish()
    }

    /// A routable address if there is one; a self-assigned one otherwise.
    private func ipv4(_ addresses: [Data]) -> String {
        let all: [String] = addresses.compactMap { data in
            var out = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            let ok = data.withUnsafeBytes { raw -> Bool in
                guard let a = raw.baseAddress?.assumingMemoryBound(to: sockaddr.self),
                      a.pointee.sa_family == sa_family_t(AF_INET) else { return false }
                return getnameinfo(a, socklen_t(data.count), &out, socklen_t(out.count),
                                   nil, 0, NI_NUMERICHOST) == 0
            }
            return ok ? String(cString: out) : nil
        }
        let usable = all.filter { !$0.hasPrefix("127.") }
        return usable.first { !$0.hasPrefix("169.254.") } ?? usable.first ?? ""
    }

    private func publish() {
        onChange?(hosts)
    }
}
