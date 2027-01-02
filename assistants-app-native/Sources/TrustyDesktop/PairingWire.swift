import Foundation

/// Why: the iPhone and the Mac pair with the same mobile gateway, so both must read the same pairing link
/// and speak the same /mobile routes (#13125, #14728).
/// What: the parts of the pairing protocol that do not depend on the device: the `trustypair://` link, the
/// proof domains, the handle format, and one POST to a /mobile route.
/// Test: `testPairingEnrollsAgainstProdThenSignsRequests` (Mac), `OfflineUnlockTests` (iPhone).
struct PairingInvitation: Identifiable {
    let origin: URL
    let token: String
    var id: String { token }

    init(_ link: URL) throws {
        guard let parts = URLComponents(url: link, resolvingAgainstBaseURL: false),
              parts.scheme == "trustypair", parts.host == "pair", parts.path.isEmpty,
              parts.user == nil, parts.password == nil, parts.port == nil, parts.fragment == nil,
              let items = parts.queryItems, items.count == 2,
              let address = items.first(where: { $0.name == "origin" })?.value,
              let url = URLComponents(string: address), url.scheme == "https",
              let host = url.host, !host.isEmpty, url.user == nil, url.password == nil,
              url.query == nil, url.fragment == nil, ["", "/"].contains(url.path),
              let origin = url.url,
              let token = items.first(where: { $0.name == "token" })?.value,
              (22...256).contains(token.utf8.count),
              token.utf8.allSatisfy({ (65...90).contains($0) || (97...122).contains($0) || (48...57).contains($0) || $0 == 45 || $0 == 95 })
        else { throw ChatError("Open a pairing link from Trusty on your Mac.") }
        self.origin = origin
        self.token = token
    }
}

enum PairingWire {
    /// The proof that opens a session: `openDomain`, the challenge and the device key, one per line.
    static let openDomain = "ta-mobile-session-v1"
    /// The proof that renews a handle: `renewDomain`, the old handle, the challenge and the device key.
    static let renewDomain = "ta-mobile-renew-v1"

    /// One POST to the gateway's /mobile routes; the status is returned, not thrown.
    static func post(_ client: SessionTransport, origin: URL, path: String,
                     fields: [String: String]) async throws -> (Int, [String: String]) {
        var request = URLRequest(url: origin.appending(path: "mobile/" + path), timeoutInterval: 12)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONEncoder().encode(fields)
        let (data, response) = try await client.data(for: request)
        guard let http = response as? HTTPURLResponse else { throw ChatError("Unexpected reply from the Mac.") }
        return (http.statusCode, (try? JSONDecoder().decode([String: String].self, from: data)) ?? [:])
    }

    /// A gateway handle or challenge: 64 lowercase hex digits.
    static func isHandle(_ value: String) -> Bool {
        value.utf8.count == 64 && value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }
}
