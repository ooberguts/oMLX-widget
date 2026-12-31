import CryptoKit
import Foundation

// Click-to-connect pairing. Both screens show the same number, the host's owner
// presses Allow, and the pairing string crosses the network encrypted. Nothing
// here touches the UI, so tests can drive it.

let kPairPort = 47113

enum PairFormat: Error { case bad }

// ── Crypto ───────────────────────────────────────────────────────────────────
enum PairCrypto {
    private static func hash(_ label: String, _ parts: [Data]) -> Data {
        var h = SHA256()
        h.update(data: Data("omlx-pair-v1 \(label)".utf8))
        parts.forEach { h.update(data: $0) }
        return Data(h.finalize())
    }

    static func commit(clientPub: Data, clientNonce: Data, name: String) -> Data {
        hash("commit", [clientPub, clientNonce, Data(name.utf8)])
    }

    static func transcript(commit: Data, hostPub: Data, hostNonce: Data,
                           clientPub: Data, clientNonce: Data) -> Data {
        hash("transcript", [commit, hostPub, hostNonce, clientPub, clientNonce])
    }

    /// Six digits, the same on both screens when nobody is in between.
    static func number(_ transcript: Data) -> String {
        let n = hash("code", [transcript]).prefix(8).reduce(UInt64(0)) { $0 << 8 | UInt64($1) }
        return String(format: "%06d", Int(n % 1_000_000))
    }

    static func spaced(_ number: String) -> String {
        "\(number.prefix(3)) \(number.suffix(3))"
    }

    static func key(_ own: Curve25519.KeyAgreement.PrivateKey, peer: Data,
                    transcript: Data) throws -> SymmetricKey {
        let shared = try own.sharedSecretFromKeyAgreement(
            with: Curve25519.KeyAgreement.PublicKey(rawRepresentation: peer))
        guard shared.withUnsafeBytes({ $0.contains { $0 != 0 } }) else { throw PairFormat.bad }
        return shared.hkdfDerivedSymmetricKey(using: SHA256.self, salt: transcript,
                                              sharedInfo: Data("omlx-pair-v1 key".utf8),
                                              outputByteCount: 32)
    }

    /// The key is used for one box only, so the nonce can be fixed.
    private static func zeroNonce() throws -> ChaChaPoly.Nonce {
        try ChaChaPoly.Nonce(data: Data(count: 12))
    }

    static func seal(_ plaintext: Data, key: SymmetricKey, transcript: Data) throws -> Data {
        let s = try ChaChaPoly.seal(plaintext, using: key, nonce: zeroNonce(), authenticating: transcript)
        return s.ciphertext + s.tag
    }

    static func open(_ box: Data, key: SymmetricKey, transcript: Data) throws -> Data {
        guard box.count >= 16 else { throw PairFormat.bad }
        let s = try ChaChaPoly.SealedBox(nonce: zeroNonce(), ciphertext: box.dropLast(16),
                                         tag: box.suffix(16))
        return try ChaChaPoly.open(s, using: key, authenticating: transcript)
    }

    static func nonce() -> Data {
        SymmetricKey(size: .bits256).withUnsafeBytes { Data($0) }
    }
}

/// A field that must be exactly 32 bytes of base64.
private func bytes32(_ value: Any?) -> Data? {
    guard let s = value as? String, let d = Data(base64Encoded: s), d.count == 32 else { return nil }
    return d
}

/// A client's name, safe to show: it comes from whoever connected.
func pairCleanName(_ raw: String) -> String {
    let hidden: Set<Unicode.GeneralCategory> = [.control, .format, .lineSeparator, .paragraphSeparator]
    var kept = String.UnicodeScalarView()
    kept.append(contentsOf: raw.unicodeScalars.filter { !hidden.contains($0.properties.generalCategory) })
    let trimmed = String(kept).trimmingCharacters(in: .whitespacesAndNewlines)
    var capped = String.UnicodeScalarView()
    capped.append(contentsOf: trimmed.unicodeScalars.prefix(40))
    let name = String(capped).trimmingCharacters(in: .whitespacesAndNewlines)
    return name.isEmpty ? "A computer" : name
}

// ── Host ─────────────────────────────────────────────────────────────────────
struct PairPrompt: Equatable {
    let id: String
    let name: String
    let number: String
}

/// One pairing attempt at a time. Call from one thread only.
final class PairHost {
    typealias Reply = (status: Int, body: [String: Any])

    private enum Stage {
        case started                                          // waiting for reveal
        case revealed(number: String, key: SymmetricKey, transcript: Data)
        case approved(box: Data, delivered: Bool)
        case denied
    }
    private struct Attempt {
        let id: String
        let ip: String
        let name: String            // as sent: the commit covers these bytes
        let commit: Data
        let secret = Curve25519.KeyAgreement.PrivateKey()
        let nonce = PairCrypto.nonce()
        var stage = Stage.started
        var expires: TimeInterval
    }

    private let now: () -> TimeInterval
    private var attempt: Attempt?
    private var refused: [String: TimeInterval] = [:]   // ip -> until

    var hostName = "Mac"
    var port = 8000
    var onPrompt: ((PairPrompt) -> Void)?
    var onDismiss: (() -> Void)?

    init(now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        self.now = now
    }

    func handle(_ path: String, _ body: [String: Any], ip: String) -> Reply {
        tick()
        switch path {
        case "/pair/hello":  return (200, ["v": 1, "name": hostName, "port": port])
        case "/pair/start":  return start(body, ip: ip)
        case "/pair/reveal": return reveal(body)
        case "/pair/poll":   return poll(body)
        case "/pair/cancel": return cancel(body)
        default:             return fail(404, "not found")
        }
    }

    /// Drop whatever has expired. Call about once a second while running.
    func tick() {
        let t = now()
        refused = refused.filter { $0.value > t }
        if let a = attempt, t >= a.expires { drop() }
    }

    /// The owner pressed Allow. False if that request is no longer waiting.
    @discardableResult
    func approve(_ id: String, pairing: String) -> Bool {
        tick()
        guard var a = attempt, a.id == id, case .revealed(_, let key, let t) = a.stage,
              let plain = try? JSONSerialization.data(withJSONObject: ["pairing": pairing],
                                                      options: [.withoutEscapingSlashes]),
              let box = try? PairCrypto.seal(plain, key: key, transcript: t) else { return false }
        a.stage = .approved(box: box, delivered: false)
        a.expires = now() + 30
        attempt = a
        onDismiss?()
        return true
    }

    func deny(_ id: String) {
        tick()
        guard var a = attempt, a.id == id, case .revealed = a.stage else { return }
        a.stage = .denied
        a.expires = now() + 30
        attempt = a
        refused[a.ip] = now() + 60
        onDismiss?()
    }

    /// Sharing off, key reset, role change or quit.
    func reset() {
        drop()
    }

    private func drop() {
        let prompting: Bool
        if case .revealed = attempt?.stage { prompting = true } else { prompting = false }
        attempt = nil
        if prompting { onDismiss?() }
    }

    private func fail(_ status: Int, _ why: String) -> Reply { (status, ["error": why]) }

    private func current(_ body: [String: Any]) -> Attempt? {
        guard let a = attempt, a.id == body["id"] as? String else { return nil }
        return a
    }

    private func start(_ body: [String: Any], ip: String) -> Reply {
        if refused[ip] != nil { return fail(429, "refused, wait a minute") }
        guard (body["v"] as? Int) == 1, let name = body["name"] as? String,
              let commit = bytes32(body["commit"]) else { return fail(400, "bad request") }
        // A finished attempt makes way; an approved one only once it was collected.
        switch attempt?.stage {
        case .started, .revealed, .approved(_, false): return fail(409, "busy")
        default: break
        }
        let id = PairCrypto.nonce().prefix(16).map { String(format: "%02x", $0) }.joined()
        let a = Attempt(id: id, ip: ip, name: name, commit: commit, expires: now() + 10)
        attempt = a
        return (200, ["id": id,
                      "pub": a.secret.publicKey.rawRepresentation.base64EncodedString(),
                      "nonce": a.nonce.base64EncodedString()])
    }

    private func reveal(_ body: [String: Any]) -> Reply {
        guard var a = current(body) else { return fail(404, "no such request") }
        guard case .started = a.stage else { return fail(400, "already revealed") }
        guard let pub = bytes32(body["pub"]), let nonce = bytes32(body["nonce"]),
              PairCrypto.commit(clientPub: pub, clientNonce: nonce, name: a.name) == a.commit else {
            attempt = nil
            return fail(400, "does not match")
        }
        let t = PairCrypto.transcript(commit: a.commit,
                                      hostPub: a.secret.publicKey.rawRepresentation,
                                      hostNonce: a.nonce, clientPub: pub, clientNonce: nonce)
        guard let key = try? PairCrypto.key(a.secret, peer: pub, transcript: t) else {
            attempt = nil
            return fail(400, "bad key")
        }
        let number = PairCrypto.number(t)
        a.stage = .revealed(number: number, key: key, transcript: t)
        a.expires = now() + 120
        attempt = a
        onPrompt?(PairPrompt(id: a.id, name: pairCleanName(a.name), number: number))
        return (200, ["ok": true])
    }

    private func poll(_ body: [String: Any]) -> Reply {
        guard var a = current(body) else { return (200, ["state": "expired"]) }
        switch a.stage {
        case .started, .revealed: return (200, ["state": "waiting"])
        case .denied:             return (200, ["state": "denied"])
        case .approved(let box, _):
            a.stage = .approved(box: box, delivered: true)
            attempt = a
            return (200, ["state": "approved", "box": box.base64EncodedString()])
        }
    }

    private func cancel(_ body: [String: Any]) -> Reply {
        if current(body) != nil { drop() }
        return (200, ["ok": true])
    }
}

// ── Relay process ────────────────────────────────────────────────────────────
/// The engine's Python: signed by its developer, so the firewall lets it listen.
func pairRelayPython(root: String) -> String? {
    let fm = FileManager.default
    let base = "\(root)/omlx/oMLX.app/Contents/Resources/Python"
    var found = ((try? fm.contentsOfDirectory(atPath: base)) ?? [])
        .filter { $0.hasPrefix("cpython-3") }.sorted().reversed()
        .map { "\(base)/\($0)/bin/\($0.replacingOccurrences(of: "cpython-", with: "python"))" }
    found.append("\(root)/omlx/.venv/bin/python")
    return found.first { fm.isExecutableFile(atPath: $0) }
}

/// Keeps pair_relay.py running and passes its requests to `handle`. Use from the
/// main thread; `handle` and `onState` are called there.
final class PairRelay {
    private let python: () -> String?
    private let script: String
    private let port: Int
    private let handle: (String, [String: Any], String) -> PairHost.Reply
    private var process: Process?
    private var input: FileHandle?
    private var buffer = Data()
    private var wanted = false
    private var delay = 1.0
    private var generation = 0

    /// nil once listening, otherwise why it is not.
    var onState: ((String?) -> Void)?

    init(python: @escaping () -> String?, script: String, port: Int = kPairPort,
         handle: @escaping (String, [String: Any], String) -> PairHost.Reply) {
        self.python = python
        self.script = script
        self.port = port
        self.handle = handle
    }

    func start() {
        guard !wanted else { return }
        wanted = true
        delay = 1
        launch()
    }

    func stop() {
        wanted = false
        generation += 1
        try? input?.close()
        input = nil
        process?.terminate()
        process = nil
        buffer = Data()
    }

    private func retry(_ why: String) {
        onState?(why)
        let mine = generation
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) {
            if self.wanted && mine == self.generation { self.launch() }
        }
        delay = min(delay * 2, 60)
    }

    private func launch() {
        generation += 1
        let mine = generation
        buffer = Data()
        guard let exe = python() else { return retry("no Python was found in the oMLX engine") }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: exe)
        // -B: never write bytecode into the signed engine
        p.arguments = ["-I", "-B", script, String(port)]
        let toRelay = Pipe(), fromRelay = Pipe()
        p.standardInput = toRelay
        p.standardOutput = fromRelay
        p.standardError = FileHandle.nullDevice
        // writing to a relay that just died must not kill the app
        _ = fcntl(toRelay.fileHandleForWriting.fileDescriptor, F_SETNOSIGPIPE, 1)
        var why = "the listener stopped"
        fromRelay.fileHandleForReading.readabilityHandler = { h in
            let d = h.availableData
            if d.isEmpty { h.readabilityHandler = nil }
            DispatchQueue.main.async {
                guard mine == self.generation else { return }
                if d.isEmpty {
                    self.input = nil
                    self.process?.terminate()
                    self.process = nil
                    return self.retry(why)
                }
                self.buffer.append(d)
                while let nl = self.buffer.firstIndex(of: 0x0A) {
                    let line = Data(self.buffer[self.buffer.startIndex..<nl])
                    self.buffer = Data(self.buffer[self.buffer.index(after: nl)...])
                    guard let j = try? JSONSerialization.jsonObject(with: line) as? [String: Any] else { continue }
                    if let e = j["error"] as? String {
                        why = "port \(self.port): \(e)"
                    } else if j["ready"] != nil {
                        self.delay = 1
                        self.onState?(nil)
                    } else {
                        self.answer(j)
                    }
                }
            }
        }
        do { try p.run() } catch {
            fromRelay.fileHandleForReading.readabilityHandler = nil
            return retry(error.localizedDescription)
        }
        process = p
        input = toRelay.fileHandleForWriting
    }

    private func answer(_ j: [String: Any]) {
        guard let n = j["n"] as? Int, let ip = j["ip"] as? String, let path = j["path"] as? String,
              let body = j["body"] as? [String: Any] else { return }
        let reply = handle(path, body, ip)
        guard var out = try? JSONSerialization.data(
            withJSONObject: ["n": n, "status": reply.status, "body": reply.body]) else { return }
        out.append(0x0A)
        try? input?.write(contentsOf: out)
    }
}

// ── Client ───────────────────────────────────────────────────────────────────
/// A bare address typed where a pairing code goes: IPv4 or name, optional port.
func pairAddress(_ text: String) -> (host: String, port: Int?)? {
    let s = text.trimmingCharacters(in: .whitespacesAndNewlines)
    let parts = s.split(separator: ":", omittingEmptySubsequences: false).map(String.init)
    guard parts.count <= 2, !parts[0].isEmpty, parts[0].unicodeScalars.allSatisfy({
        $0.isASCII && (CharacterSet.alphanumerics.contains($0) || ".-_".unicodeScalars.contains($0))
    }) else { return nil }
    if parts.count == 1 { return (parts[0], nil) }
    guard let port = Int(parts[1]), port > 0, port < 65536 else { return nil }
    return (parts[0], port)
}

/// Whether `host` is an IPv4 address rather than a name.
func isIPv4(_ host: String) -> Bool {
    var a = in_addr()
    return inet_pton(AF_INET, host, &a) == 1
}

/// The IPv4 address of a name. Blocks: call off the main thread.
func pairResolve(_ host: String) -> String? {
    var hints = addrinfo()
    hints.ai_family = AF_INET
    hints.ai_socktype = SOCK_STREAM
    var list: UnsafeMutablePointer<addrinfo>?
    guard getaddrinfo(host, nil, &hints, &list) == 0, let first = list else { return nil }
    defer { freeaddrinfo(list) }
    var out = [CChar](repeating: 0, count: Int(NI_MAXHOST))
    guard getnameinfo(first.pointee.ai_addr, first.pointee.ai_addrlen, &out, socklen_t(out.count),
                      nil, 0, NI_NUMERICHOST) == 0 else { return nil }
    return String(cString: out)
}

/// status 0 means nothing came back.
typealias PairTransport = (String, [String: Any], @escaping (Int, [String: Any]) -> Void) -> Void

private let pairSession: URLSession = {
    let c = URLSessionConfiguration.ephemeral
    c.connectionProxyDictionary = [:]    // the other computer is on this network
    c.timeoutIntervalForRequest = 8
    return URLSession(configuration: c)
}()

func pairHTTP(host: String, port: Int, timeout: TimeInterval = 8) -> PairTransport {
    return { path, body, done in
        guard let url = URL(string: "http://\(host):\(port)\(path)") else {
            return DispatchQueue.main.async { done(0, [:]) }
        }
        var r = URLRequest(url: url)
        r.httpMethod = "POST"
        r.timeoutInterval = timeout
        r.setValue("application/json", forHTTPHeaderField: "Content-Type")
        r.httpBody = try? JSONSerialization.data(withJSONObject: body)
        pairSession.dataTask(with: r) { d, resp, _ in
            let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
            let json = d.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
            DispatchQueue.main.async { done(code, json ?? [:]) }
        }.resume()
    }
}

/// One attempt: start, reveal, then poll until the host's owner decides.
/// Use from the main thread.
final class PairClient {
    enum Outcome: Equatable {
        case paired(String)       // the pairing string
        case failed(String)       // why, in words for the page
    }

    static let noListener = "Update and open oMLX Widget on that Mac, or paste a pairing code."

    private let name: String
    private let send: PairTransport
    private let interval: TimeInterval
    private var onNumber: ((String) -> Void)?
    private var onDone: ((Outcome) -> Void)?
    private var id = ""
    private var key: SymmetricKey?
    private var transcript = Data()
    private var lost = 0
    private var polls = 0

    init(name: String, send: @escaping PairTransport, interval: TimeInterval = 1) {
        self.name = name
        self.send = send
        self.interval = interval
    }

    func start(onNumber: @escaping (String) -> Void, onDone: @escaping (Outcome) -> Void) {
        self.onNumber = onNumber
        self.onDone = onDone
        let secret = Curve25519.KeyAgreement.PrivateKey()
        let pub = secret.publicKey.rawRepresentation
        let nonce = PairCrypto.nonce()
        let commit = PairCrypto.commit(clientPub: pub, clientNonce: nonce, name: name)
        send("/pair/start", ["v": 1, "name": name, "commit": commit.base64EncodedString()]) { code, j in
            guard code == 200, let id = j["id"] as? String,
                  let hostPub = bytes32(j["pub"]), let hostNonce = bytes32(j["nonce"]) else {
                return self.finish(.failed(self.refusal(code)))
            }
            self.id = id
            if self.onDone == nil { return self.sendCancel() }    // cancelled meanwhile
            self.transcript = PairCrypto.transcript(commit: commit, hostPub: hostPub, hostNonce: hostNonce,
                                                    clientPub: pub, clientNonce: nonce)
            guard let key = try? PairCrypto.key(secret, peer: hostPub, transcript: self.transcript) else {
                return self.finish(.failed("That Mac sent an unusable reply."))
            }
            self.key = key
            self.send("/pair/reveal", ["id": id, "pub": pub.base64EncodedString(),
                                       "nonce": nonce.base64EncodedString()]) { code, _ in
                guard self.onDone != nil else { return }
                guard code == 200 else { return self.finish(.failed(self.refusal(code))) }
                self.onNumber?(PairCrypto.number(self.transcript))
                self.poll()
            }
        }
    }

    /// Stop, and close the prompt on the host. No callback follows.
    func cancel() {
        guard onDone != nil else { return }
        onDone = nil
        onNumber = nil
        sendCancel()
    }

    private func sendCancel() {
        if !id.isEmpty { send("/pair/cancel", ["id": id]) { _, _ in } }
    }

    private func refusal(_ code: Int) -> String {
        switch code {
        case 0, 404:  return Self.noListener
        case 409:     return "That Mac is busy with another request. Try again in a minute."
        case 429:     return "That Mac just refused a request from this computer. Try again in a minute."
        default:      return "That Mac did not accept the request (HTTP \(code))."
        }
    }

    private func finish(_ outcome: Outcome) {
        let done = onDone
        onDone = nil
        onNumber = nil
        done?(outcome)
    }

    private func poll() {
        DispatchQueue.main.asyncAfter(deadline: .now() + interval) {
            guard self.onDone != nil else { return }
            self.polls += 1
            // longer than the host keeps a request
            if self.polls > 150 { return self.finish(.failed("The request expired before it was allowed. Try again.")) }
            self.send("/pair/poll", ["id": self.id]) { code, j in
                guard self.onDone != nil else { return }
                if code == 0 {
                    self.lost += 1
                    if self.lost >= 5 { return self.finish(.failed("Lost contact with that Mac.")) }
                    return self.poll()
                }
                self.lost = 0
                switch j["state"] as? String {
                case "waiting":  self.poll()
                case "denied":   self.finish(.failed("The Mac did not allow the connection."))
                case "expired":  self.finish(.failed("The request expired before it was allowed. Try again."))
                case "approved": self.finish(self.unbox(j["box"] as? String))
                default:         self.finish(.failed(self.refusal(code)))
                }
            }
        }
    }

    private func unbox(_ b64: String?) -> Outcome {
        if let key = key, let box = b64.flatMap({ Data(base64Encoded: $0) }),
           let plain = try? PairCrypto.open(box, key: key, transcript: transcript),
           let j = try? JSONSerialization.jsonObject(with: plain) as? [String: Any],
           let pairing = j["pairing"] as? String {
            return .paired(pairing)
        }
        return .failed("The reply from that Mac could not be read. Try again.")
    }
}
