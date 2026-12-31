import CryptoKit
import Foundation

// Live speed. The host answers `/live` on the pairing port from what its widget
// last saw; a client turns the answers into a speedometer. Nothing here touches
// the UI, so tests can drive it.

/// Nothing real is faster than this, in tokens per second.
let kFastest = 10000.0

/// `v` if it is a speed worth scaling a gauge to.
func believableSpeed(_ v: Any?) -> Double? {
    guard let d = v as? Double, d.isFinite, d > 0, d <= kFastest else { return nil }
    return d
}

struct LiveReading: Equatable {
    enum State: String { case writing, reading, idle }
    var state = State.idle
    var tps = 0.0
    /// Past the first moments of a reply, whose rates are nonsense.
    var steady = false
}

private func number(_ v: Any?) -> Double { (v as? NSNumber)?.doubleValue ?? 0 }

func steadyRows(_ generating: [[String: Any]]) -> Bool {
    !generating.isEmpty && generating.allSatisfy {
        number($0["elapsed_seconds"]) >= 2 && number($0["generated_tokens"]) >= 64
    }
}

/// From a reply of /admin/api/activity.
func liveReading(_ activity: [String: Any]) -> LiveReading {
    let models = (activity["active_models"] as? [String: Any])?["models"] as? [[String: Any]] ?? []
    let generating = models.flatMap { $0["generating"] as? [[String: Any]] ?? [] }
    if generating.isEmpty {
        let reading = models.contains { !(($0["prefilling"] as? [Any]) ?? []).isEmpty }
        return LiveReading(state: reading ? .reading : .idle)
    }
    let tps = generating.reduce(0.0) { $0 + number($1["tokens_per_second"]) }
    return LiveReading(state: .writing, tps: tps, steady: steadyRows(generating))
}

// ── Proof ────────────────────────────────────────────────────────────────────
private func liveMessage(_ nonce: Data) -> Data { Data("omlx-live-v1".utf8) + nonce }

/// Shows that a client holds the key without sending it.
func liveProof(key: String, nonce: Data) -> Data {
    Data(HMAC<SHA256>.authenticationCode(for: liveMessage(nonce),
                                         using: SymmetricKey(data: Data(key.utf8))))
}

func liveRequest(key: String) -> [String: Any] {
    let nonce = SymmetricKey(size: .bits128).withUnsafeBytes { Data($0) }
    return ["v": 1, "nonce": nonce.base64EncodedString(),
            "proof": liveProof(key: key, nonce: nonce).base64EncodedString()]
}

func parseLive(_ j: [String: Any]) -> LiveReading? {
    guard (j["v"] as? Int) == 1, let state = (j["state"] as? String).flatMap(LiveReading.State.init),
          let tps = j["tps"] as? Double, tps >= 0, tps <= kFastest,
          let steady = j["steady"] as? Bool else { return nil }
    return LiveReading(state: state, tps: tps, steady: steady)
}

// ── Host ─────────────────────────────────────────────────────────────────────
/// Use from one thread only.
final class LiveHost {
    /// The client key, nil while nothing is shared.
    var key: String?
    private var reading = LiveReading()
    private var seen = -Double.infinity
    private let now: () -> TimeInterval

    init(now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        self.now = now
    }

    func record(_ activity: [String: Any]) {
        reading = liveReading(activity)
        seen = now()
    }

    func handle(_ body: [String: Any]) -> PairHost.Reply {
        guard let key = key, !key.isEmpty,
              let nonce = (body["nonce"] as? String).flatMap({ Data(base64Encoded: $0) }), nonce.count == 16,
              let proof = (body["proof"] as? String).flatMap({ Data(base64Encoded: $0) }),
              HMAC<SHA256>.isValidAuthenticationCode(proof, authenticating: liveMessage(nonce),
                                                     using: SymmetricKey(data: Data(key.utf8)))
        else { return (403, ["error": "not paired"]) }
        guard (body["v"] as? Int) == 1 else { return (400, ["error": "bad request"]) }
        let r = now() - seen > 6 ? LiveReading() : reading
        return (200, ["v": 1, "state": r.state.rawValue, "tps": r.tps.isFinite ? r.tps : 0, "steady": r.steady])
    }
}

// ── Client ───────────────────────────────────────────────────────────────────
/// What the speedometer of one host shows. windows/src/live.rs has the same rules,
/// except that its scale ends at the best 5-second average, not the fastest steady speed.
struct Gauge {
    struct View: Equatable {
        /// writing, reading, idle, average, test, or "" before the first answer
        var shows: String
        var value: Double?
        var full: Double
        var fraction: Double
    }

    /// The fastest steady speed seen: the far end of the scale.
    private(set) var max: Double?
    private var reading: LiveReading?
    private var failures = 0
    private var test: (tps: Double, until: TimeInterval)?
    private var unsaved: TimeInterval?

    init(max: Double? = nil) { self.max = believableSpeed(max) }

    var unavailable: Bool { failures >= 3 }
    /// Seconds between polls.
    var interval: TimeInterval { unavailable ? 15 : 1 }

    /// The outcome of one poll, nil if it failed.
    mutating func sample(_ r: LiveReading?, at now: TimeInterval) {
        guard let r = r else {
            failures += 1
            return
        }
        failures = 0
        test = nil
        reading = r
        if r.state == .writing, r.steady, let v = believableSpeed(r.tps), v > (max ?? 0) {
            max = v
            unsaved = now
        }
    }

    /// The speed of a test reply, used only while there is no live speed. Too
    /// short a reply to count towards the maximum.
    mutating func testSpeed(_ tps: Double, at now: TimeInterval) {
        if unavailable, let v = believableSpeed(tps) { test = (v, now + 10) }
    }

    mutating func reset(at now: TimeInterval) {
        max = nil
        unsaved = now - 5
    }

    /// True once when `max` should be written: it has held for 5 s, or the app is closing.
    mutating func dueSave(at now: TimeInterval, closing: Bool = false) -> Bool {
        guard let since = unsaved, closing || now - since >= 5 else { return false }
        unsaved = nil
        return true
    }

    func view(average: Double?, at now: TimeInterval) -> View {
        let average = believableSpeed(average)
        let full = max ?? average ?? 50
        let shows: String
        let value: Double?
        if unavailable {
            if let t = test, t.until > now {
                (shows, value) = ("test", t.tps)
            } else {
                (shows, value) = ("average", average)
            }
        } else if let r = reading {
            (shows, value) = (r.state.rawValue, r.state == .writing ? r.tps : 0)
        } else {
            (shows, value) = ("", nil)
        }
        return View(shows: shows, value: value, full: full,
                    fraction: Swift.min(1, Swift.max(0, (value ?? 0) / full)))
    }
}
