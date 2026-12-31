import CryptoKit
import Foundation

// Compiled with Sources/pairing.swift and live.swift by pairing.test.sh: <repo> <python> <port>

let repo = CommandLine.arguments[1], python = CommandLine.arguments[2]
let port = Int(CommandLine.arguments[3])!
var passed = 0, failed = 0

func check(_ what: String, _ ok: Bool) {
    if ok { passed += 1; print("ok   - \(what)") }
    else { failed += 1; print("FAIL - \(what)") }
}

// ── shared vector ──
let v = try! JSONSerialization.jsonObject(
    with: Data(contentsOf: URL(fileURLWithPath: "\(repo)/tests/pairing-vector.json"))) as! [String: String]
func b(_ k: String) -> Data { Data(base64Encoded: v[k]!)! }
let cSecret = try! Curve25519.KeyAgreement.PrivateKey(rawRepresentation: b("client_secret"))
let hSecret = try! Curve25519.KeyAgreement.PrivateKey(rawRepresentation: b("host_secret"))
check("vector: public keys", cSecret.publicKey.rawRepresentation == b("client_pub")
      && hSecret.publicKey.rawRepresentation == b("host_pub"))
let commit = PairCrypto.commit(clientPub: b("client_pub"), clientNonce: b("client_nonce"), name: v["name"]!)
check("vector: commit", commit == b("commit"))
let t = PairCrypto.transcript(commit: commit, hostPub: b("host_pub"), hostNonce: b("host_nonce"),
                              clientPub: b("client_pub"), clientNonce: b("client_nonce"))
check("vector: transcript", t == b("transcript"))
check("vector: number", PairCrypto.number(t) == v["number"])
let hKey = try! PairCrypto.key(hSecret, peer: b("client_pub"), transcript: t)
let cKey = try! PairCrypto.key(cSecret, peer: b("host_pub"), transcript: t)
check("vector: key, from both sides", hKey.withUnsafeBytes { Data($0) } == b("key")
      && cKey.withUnsafeBytes { Data($0) } == b("key"))
check("vector: box", (try? PairCrypto.seal(Data(v["plaintext"]!.utf8), key: hKey, transcript: t)) == b("box"))
check("vector: open", (try? PairCrypto.open(b("box"), key: cKey, transcript: t)) == Data(v["plaintext"]!.utf8))
var bad = b("box"); bad[0] ^= 1
check("a changed box does not open", (try? PairCrypto.open(bad, key: cKey, transcript: t)) == nil)
check("an all-zero shared secret is refused",
      (try? PairCrypto.key(hSecret, peer: Data(count: 32), transcript: t)) == nil)

// ── names and addresses ──
check("name: control, bidi and format characters go",
      pairCleanName("  Ev\u{202E}il\u{0007}\n P\u{200B}C\u{2028} \u{2066}") == "Evil PC")
check("name: capped at 40", pairCleanName(String(repeating: "a", count: 90)).unicodeScalars.count == 40)
check("name: empty becomes A computer", pairCleanName(" \u{200E}\t") == "A computer")
check("name: accents stay", pairCleanName("Test PC é") == "Test PC é")
check("address: bare forms", pairAddress("10.0.0.5")?.host == "10.0.0.5" && pairAddress("10.0.0.5")?.port == nil
      && pairAddress("mac.local:47113")?.port == 47113)
check("address: junk is refused", pairAddress("omlx://a:1#k") == nil && pairAddress("a b") == nil
      && pairAddress("a:0") == nil && pairAddress("a/b") == nil && pairAddress("") == nil)

// ── host state machine ──
var clock = 0.0
var prompts: [PairPrompt] = []
var dismissed = 0
func newHost() -> PairHost {
    let h = PairHost(now: { clock })
    h.onPrompt = { prompts.append($0) }
    h.onDismiss = { dismissed += 1 }
    return h
}

struct Fake {
    let secret = Curve25519.KeyAgreement.PrivateKey()
    let nonce = PairCrypto.nonce()
    let name: String
    var id = ""
    var pub: String { secret.publicKey.rawRepresentation.base64EncodedString() }
    var startBody: [String: Any] {
        ["v": 1, "name": name,
         "commit": PairCrypto.commit(clientPub: secret.publicKey.rawRepresentation,
                                     clientNonce: nonce, name: name).base64EncodedString()]
    }
    var revealBody: [String: Any] { ["id": id, "pub": pub, "nonce": nonce.base64EncodedString()] }
    mutating func start(_ h: PairHost, ip: String) -> Int {
        let r = h.handle("/pair/start", startBody, ip: ip)
        id = r.body["id"] as? String ?? ""
        return r.status
    }
}
func state(_ h: PairHost, _ f: Fake) -> String {
    h.handle("/pair/poll", ["id": f.id], ip: "").body["state"] as? String ?? "?"
}

var h = newHost()
h.hostName = "Mac mini"
h.port = 8000
let hello = h.handle("/pair/hello", [:], ip: "a")
check("hello", hello.status == 200 && hello.body["v"] as? Int == 1
      && hello.body["name"] as? String == "Mac mini" && hello.body["port"] as? Int == 8000)

var f = Fake(name: "PC")
check("start", f.start(h, ip: "a") == 200 && f.id.count == 32)
var other = Fake(name: "Other")
check("a second request is busy", other.start(h, ip: "b") == 409)
var wrong = f.revealBody
wrong["nonce"] = PairCrypto.nonce().base64EncodedString()
check("a wrong commit is refused without a prompt",
      h.handle("/pair/reveal", wrong, ip: "a").status == 400 && prompts.isEmpty)
check("and ends that attempt", h.handle("/pair/reveal", f.revealBody, ip: "a").status == 404)

h = newHost()
f = Fake(name: "P\u{202E}C")
_ = f.start(h, ip: "a")
check("reveal", h.handle("/pair/reveal", f.revealBody, ip: "a").status == 200 && prompts.count == 1)
check("the prompt has the cleaned name", prompts.last?.name == "PC" && prompts.last?.number.count == 6)
check("reveal twice is refused",
      h.handle("/pair/reveal", f.revealBody, ip: "a").status == 400 && prompts.count == 1)
check("waiting until Allow", state(h, f) == "waiting")
check("busy while the prompt is up", other.start(h, ip: "b") == 409)
check("approving another id does nothing", !h.approve("nope", pairing: "x") && state(h, f) == "waiting")
dismissed = 0
check("approve closes the prompt", h.approve(f.id, pairing: "omlx://Mac.local:8000#k") && dismissed == 1)
check("still busy until the box is collected", other.start(h, ip: "b") == 409)
check("approved", state(h, f) == "approved")
clock += 29
check("the box can be read for 30 s", state(h, f) == "approved")
clock += 2
check("and is then wiped", state(h, f) == "expired")

h = newHost()
_ = f.start(h, ip: "a")
clock += 11
check("an unrevealed attempt expires in 10 s",
      h.handle("/pair/reveal", f.revealBody, ip: "a").status == 404 && state(h, f) == "expired")
_ = f.start(h, ip: "a")
_ = h.handle("/pair/reveal", f.revealBody, ip: "a")
dismissed = 0
clock += 119
h.tick()
check("a revealed one lasts 120 s", state(h, f) == "waiting" && dismissed == 0)
clock += 2
h.tick()
check("then expires and closes the prompt", state(h, f) == "expired" && dismissed == 1)
check("Allow after that does nothing", !h.approve(f.id, pairing: "x"))

_ = f.start(h, ip: "a")
_ = h.handle("/pair/reveal", f.revealBody, ip: "a")
dismissed = 0
h.deny(f.id)
check("Don't Allow", state(h, f) == "denied" && dismissed == 1)
check("that address is refused", f.start(h, ip: "a") == 429)
clock += 59
check("for a whole minute", f.start(h, ip: "a") == 429)
check("another address is not", other.start(h, ip: "b") == 200)
clock += 11
check("and then it may ask again", f.start(h, ip: "a") == 200)

_ = h.handle("/pair/reveal", f.revealBody, ip: "a")
dismissed = 0
check("cancel closes the prompt",
      h.handle("/pair/cancel", ["id": f.id], ip: "a").status == 200 && dismissed == 1 && state(h, f) == "expired")
_ = f.start(h, ip: "a")
_ = h.handle("/pair/reveal", f.revealBody, ip: "a")
dismissed = 0
h.reset()
check("reset drops a pending request", dismissed == 1 && state(h, f) == "expired")
check("a bad start is refused",
      h.handle("/pair/start", ["v": 1, "name": "x", "commit": "AA=="], ip: "a").status == 400
      && h.handle("/pair/start", ["v": 2, "name": "x", "commit": PairCrypto.nonce().base64EncodedString()],
                  ip: "a").status == 400)

// ── client and host together ──
func wait(_ seconds: Double = 10, until done: () -> Bool) {
    let end = Date().addingTimeInterval(seconds)
    while !done() && Date() < end { RunLoop.main.run(until: Date().addingTimeInterval(0.02)) }
}

let secretCode = "omlx://Mac-mini.local:8000#test-key"
var onHostNumber = "", onClientNumber = ""
var outcome: PairClient.Outcome?

/// Run one client against `host`, answering its prompt with `allow`.
func run(_ host: PairHost, _ send: @escaping PairTransport, allow: Bool?) {
    onHostNumber = ""; onClientNumber = ""; outcome = nil
    host.onPrompt = { p in
        onHostNumber = p.number
        guard let allow = allow else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) {
            if allow { host.approve(p.id, pairing: secretCode) } else { host.deny(p.id) }
        }
    }
    let client = PairClient(name: "Test PC é", send: send, interval: 0.05)
    client.start(onNumber: { onClientNumber = $0 }, onDone: { outcome = $0 })
    wait { outcome != nil }
}
func direct(_ host: PairHost) -> PairTransport {
    return { path, body, done in
        DispatchQueue.main.async {
            let r = host.handle(path, body, ip: "c")
            done(r.status, r.body)
        }
    }
}

h = PairHost()
run(h, direct(h), allow: true)
check("full run: the client gets the pairing string", outcome == .paired(secretCode))
check("full run: both show the same number", onHostNumber.count == 6 && onHostNumber == onClientNumber)
h = PairHost()
run(h, direct(h), allow: false)
check("full run: denied", outcome == .failed("The Mac did not allow the connection."))
run(h, direct(h), allow: true)
check("full run: refused after a denial", outcome == .failed("That Mac just refused a request from this computer. Try again in a minute."))
run(PairHost(), pairHTTP(host: "127.0.0.1", port: port + 1), allow: true)
check("full run: no listener", outcome == .failed(PairClient.noListener))

// ── through the real relay ──
h = PairHost()
var listening: String? = "not yet"
var ready = false
let relay = PairRelay(python: { python }, script: "\(repo)/Resources/pair_relay.py", port: port) {
    h.handle($0, $1, ip: $2)
}
relay.onState = { why in listening = why; if why == nil { ready = true } }
relay.start()
wait { ready }
check("relay: listening", ready && listening == nil)
run(h, pairHTTP(host: "127.0.0.1", port: port), allow: true)
check("relay: full run over loopback", outcome == .paired(secretCode) && onHostNumber == onClientNumber)

var prompted = false, closed = false
h.onPrompt = { _ in prompted = true }
h.onDismiss = { closed = true }
let quitter = PairClient(name: "PC", send: pairHTTP(host: "127.0.0.1", port: port), interval: 0.05)
var called = false
quitter.start(onNumber: { _ in }, onDone: { _ in called = true })
wait { prompted }
quitter.cancel()
wait { closed }
check("relay: Cancel closes the host's prompt, with no callback", prompted && closed && !called)

func shell(_ command: String) -> String {
    let p = Process(), out = Pipe()
    p.executableURL = URL(fileURLWithPath: "/bin/sh")
    p.arguments = ["-c", command]
    p.standardOutput = out
    try! p.run()
    let d = out.fileHandleForReading.readDataToEndOfFile()
    p.waitUntilExit()
    return String(data: d, encoding: .utf8)!.trimmingCharacters(in: .whitespacesAndNewlines)
}
let mine = "pgrep -P \(getpid()) -f pair_relay.py"
let first = shell(mine)
ready = false
if let pid = Int32(first) { kill(pid, SIGKILL) }
wait { ready }
check("relay: restarted when it dies", ready && !shell(mine).isEmpty && shell(mine) != first)
relay.stop()
wait(5) { shell(mine).isEmpty }
check("relay: stop ends it", shell(mine).isEmpty)

var why: String?
let none = PairRelay(python: { nil }, script: "x") { h.handle($0, $1, ip: $2) }
none.onState = { why = $0 }
none.start()
check("relay: says when there is no Python", why != nil)
none.stop()

// ── live speed: the host ──
let lv = try! JSONSerialization.jsonObject(
    with: Data(contentsOf: URL(fileURLWithPath: "\(repo)/tests/live-vector.json"))) as! [String: String]
let liveNonce = Data(base64Encoded: lv["nonce"]!)!
check("live vector: proof", liveProof(key: lv["key"]!, nonce: liveNonce).base64EncodedString() == lv["proof"]!)
let proven: [String: Any] = ["v": 1, "nonce": lv["nonce"]!, "proof": lv["proof"]!]

func activity(_ generating: [[String: Any]], prefilling: [[String: Any]] = []) -> [String: Any] {
    ["active_models": ["models": [["id": "m", "generating": generating, "prefilling": prefilling]]]]
}
func row(_ tps: Double, _ seconds: Double = 5, _ tokens: Int = 200) -> [String: Any] {
    ["tokens_per_second": tps, "elapsed_seconds": seconds, "generated_tokens": tokens]
}
check("live: sums the replies being written",
      liveReading(activity([row(50), row(40)])) == LiveReading(state: .writing, tps: 90, steady: true))
check("live: one young reply makes it unsteady",
      !liveReading(activity([row(50), row(900, 1.9)])).steady && !liveReading(activity([row(900, 5, 63)])).steady)
check("live: reading, then idle",
      liveReading(activity([], prefilling: [["processed": 1]])).state == .reading
      && liveReading(activity([])) == LiveReading() && liveReading([:]) == LiveReading())

var liveClock = 100.0
let liveHost = LiveHost(now: { liveClock })
check("live: nothing shared, no answer", liveHost.handle(proven).status == 403)
liveHost.key = lv["key"]!
func answered(_ r: PairHost.Reply) -> LiveReading? { r.status == 200 ? parseLive(r.body) : nil }
check("live: idle before the first sample", answered(liveHost.handle(proven)) == LiveReading())
liveHost.record(activity([row(97)]))
liveClock += 6
check("live: the latest sample", answered(liveHost.handle(proven))?.tps == 97)
liveClock += 0.1
check("live: a stale sample reads as idle", answered(liveHost.handle(proven)) == LiveReading())
for (what, body) in [("no proof", ["v": 1, "nonce": lv["nonce"]!]),
                     ("a wrong proof", ["v": 1, "nonce": lv["nonce"]!,
                                        "proof": liveProof(key: "other", nonce: liveNonce).base64EncodedString()]),
                     ("a short nonce", ["v": 1, "nonce": "AA==", "proof": lv["proof"]!])] as [(String, [String: Any])] {
    let r = liveHost.handle(body)
    check("live: \(what) is refused", r.status == 403 && r.body["error"] as? String == "not paired")
}
check("live: a request never carries the key",
      !String(describing: liveRequest(key: "sk-secret")).contains("sk-secret")
      && answered(liveHost.handle(liveRequest(key: lv["key"]!))) != nil)
check("live: odd replies are refused",
      parseLive([:]) == nil && parseLive(["v": 1, "state": "writing", "tps": -1.0, "steady": true]) == nil
      && parseLive(["v": 1, "state": "writing", "tps": 1e9, "steady": true]) == nil
      && parseLive(["v": 1, "state": "fast", "tps": 1.0, "steady": true]) == nil)

// ── live speed: the gauge ──
func writing(_ tps: Double, steady: Bool = true) -> LiveReading {
    LiveReading(state: .writing, tps: tps, steady: steady)
}
var g = Gauge()
check("gauge: scale is 50 until something is known", g.view(average: nil, at: 0).full == 50)
check("gauge: then the average", g.view(average: 89.6, at: 0).full == 89.6)
g.sample(writing(962, steady: false), at: 0)
check("gauge: an unsteady sample moves the needle, not the maximum",
      g.max == nil && g.view(average: 89.6, at: 0).fraction == 1)
g.sample(writing(112), at: 1)
g.sample(writing(56), at: 2)
var seen = g.view(average: 89.6, at: 2)
check("gauge: the maximum is the far end", g.max == 112 && seen.full == 112 && seen.fraction == 0.5)
check("gauge: saved once it has held 5 s",
      !g.dueSave(at: 5.9) && g.dueSave(at: 6) && !g.dueSave(at: 60))
g.sample(writing(120), at: 61)
check("gauge: saved on closing", g.dueSave(at: 61, closing: true))
g.sample(LiveReading(state: .reading), at: 62)
check("gauge: reading rests the needle",
      g.view(average: 89.6, at: 62) == Gauge.View(shows: "reading", value: 0, full: 120, fraction: 0))
g.reset(at: 63)
check("gauge: reset forgets the maximum, at once", g.max == nil && g.dueSave(at: 63))
check("gauge: bad saved values are ignored",
      [Double.nan, .infinity, -1, 0, 10001].allSatisfy { Gauge(max: $0).max == nil }
      && Gauge(max: 112).max == 112)

g = Gauge(max: 112)
g.sample(nil, at: 0)
g.sample(nil, at: 1)
g.testSpeed(70, at: 1)
check("gauge: two failures change nothing", !g.unavailable && g.interval == 1
      && g.view(average: 89.6, at: 1).shows == "")
g.sample(nil, at: 2)
check("gauge: then the average, asked less often", g.interval == 15
      && g.view(average: 89.6, at: 2) == Gauge.View(shows: "average", value: 89.6, full: 112, fraction: 89.6 / 112))
g.testSpeed(56, at: 3)
check("gauge: a test reply stands in for a while, without raising the maximum",
      g.view(average: 89.6, at: 4).value == 56 && g.view(average: 89.6, at: 14).shows == "average" && g.max == 112)
g.sample(writing(10), at: 20)
check("gauge: live again", !g.unavailable && g.view(average: 89.6, at: 20).shows == "writing")

// ── /live through the real relay ──
let liveRelay = PairRelay(python: { python }, script: "\(repo)/Resources/pair_relay.py", port: port + 1) {
    path, body, _ in path == "/live" ? liveHost.handle(body) : (404, [:])
}
var liveReady = false
liveRelay.onState = { if $0 == nil { liveReady = true } }
liveRelay.start()
wait { liveReady }
liveHost.record(activity([row(97)]))
func ask(_ body: [String: Any]) -> (code: Int, body: [String: Any]) {
    var got: (Int, [String: Any])?
    pairHTTP(host: "127.0.0.1", port: port + 1, timeout: 3)("/live", body) { got = ($0, $1) }
    wait { got != nil }
    return got ?? (0, [:])
}
let through = ask(liveRequest(key: lv["key"]!))
check("relay: live speed over loopback", through.code == 200 && parseLive(through.body) == writing(97))
check("relay: live speed wants the proof", ask(liveRequest(key: "wrong")).code == 403)
liveRelay.stop()

print("pairing: \(passed) passed, \(failed) failed")
exit(failed == 0 ? 0 : 1)
