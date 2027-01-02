import CryptoKit
import Foundation
import LocalAuthentication

/// This Mac's pairing with the production gateway: the fields of the iPhone's `PairedMac` (#14728).
struct ProdPairing: Codable, Equatable, Sendable {
    let origin: URL
    /// The Secure Enclave key's sealed data representation; only this Mac's Secure Enclave opens it.
    let keyBlob: Data
    /// The x9.63 public key, base64, that the gateway knows the device by.
    let publicKey: String
    var identity: String?
    /// The invitation token until the host approves this Mac.
    var pendingToken: String?
}

/// Where the Prod pairing is kept; the Keychain in the app, memory in a test.
struct PairingStore: Sendable {
    let load: @Sendable () throws -> ProdPairing?
    let save: @Sendable (ProdPairing) throws -> Void
    let forget: @Sendable () throws -> Void

    static func keychain(_ slot: KeychainSlot) -> PairingStore {
        PairingStore(load: { try slot.read().map { try JSONDecoder().decode(ProdPairing.self, from: $0) } },
                     save: { try slot.write(JSONEncoder().encode($0)) },
                     forget: { try slot.delete() })
    }

    /// A storage with no pairing slot: Dev. Nothing is saved.
    static let unavailable = PairingStore(load: { nil }, save: { _ in throw ChatError("Only Prod keeps a pairing.") }, forget: {})
}

/// How the Prod device key is made and opened. The app uses the Secure Enclave; a test uses a software key.
@MainActor struct ProdDeviceKeys {
    let create: @MainActor (LAContext) throws -> (blob: Data, publicKey: String)
    let unlock: @MainActor (Data, LAContext) throws -> MacSigningKey

    /// A Secure Enclave P-256 key bound to the current Touch ID set, as on the iPhone (MobilePairing.swift).
    static var secureEnclave: ProdDeviceKeys {
        ProdDeviceKeys(create: { context in
            guard SecureEnclave.isAvailable else { throw ChatError("This Mac has no Secure Enclave for a Prod device key.") }
            guard let access = SecAccessControlCreateWithFlags(nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
                                                               [.privateKeyUsage, .biometryCurrentSet], nil)
            else { throw ChatError("Biometric key protection is unavailable.") }
            let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access, authenticationContext: context)
            return (key.dataRepresentation, key.publicKey.x963Representation.base64EncodedString())
        }, unlock: { blob, context in
            .enclave(try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: blob, authenticationContext: context))
        })
    }
}

/// Why: a Prod failure must name its cause, and must never look like a reason to try Dev (#14728).
/// What: the message for a refused status, a certificate that macOS did not accept, a host that cannot be
/// reached, or any other failure of a request to Prod.
/// Test: `testA502ShowsTheErrorAndNeverReachesDev`, `testATLSFailureShowsTheErrorAndNeverReachesDev`.
struct ProdFailure: LocalizedError, Equatable {
    enum Kind: Equatable { case status(Int), certificate, unreachable, other }
    let kind: Kind
    let errorDescription: String?

    init(status: Int, detail: String?) {
        kind = .status(status)
        switch status {
        case 401, 403:
            errorDescription = "Prod declined this Mac (HTTP \(status)). If its access was revoked, forget the pairing and pair again."
        case 502, 503, 504:
            errorDescription = "Prod answered HTTP \(status): its gateway is not running or not reachable on the host."
        default:
            errorDescription = detail ?? "Prod answered HTTP \(status)."
        }
    }

    init(_ error: any Error) {
        let certificate: [URLError.Code] = [.secureConnectionFailed, .serverCertificateUntrusted, .serverCertificateHasBadDate,
                                               .serverCertificateNotYetValid, .serverCertificateHasUnknownRoot,
                                               .clientCertificateRejected, .clientCertificateRequired]
        let unreachable: [URLError.Code] = [.cannotFindHost, .cannotConnectToHost, .dnsLookupFailed, .notConnectedToInternet,
                                            .timedOut, .networkConnectionLost]
        if let url = error as? URLError, certificate.contains(url.code) {
            kind = .certificate
            errorDescription = "Prod’s TLS connection failed: \(url.localizedDescription)"
        } else if let url = error as? URLError, unreachable.contains(url.code) {
            kind = .unreachable
            errorDescription = "Prod can’t be reached. Check that this Mac is on the private network. (\(url.localizedDescription))"
        } else {
            kind = .other
            errorDescription = error.localizedDescription
        }
    }
}

/// Why: the Mac signs in to Prod as a paired device, with the protocol the iPhone already uses (#14728).
/// What: with no saved pairing, takes an invitation for `origin` only, makes a device key and
/// saves the pairing. While the pairing is pending it polls /mobile/enroll until the host approves it with
/// Touch ID. Then it checks the key, gets a challenge and opens a session with a `ta-mobile-session-v1` proof.
/// Every request goes to `origin` and nowhere else: a failure throws and nothing tries another host.
/// Test: `testPairingEnrollsAgainstProdThenSignsRequests`, `testAPairedMacSignsInWithoutAnInvitation`,
/// `testAnInvitationForAnotherHostIsRefusedBeforeAnyRequest`, `testASavedPairingForAnotherHostIsRefusedBeforeAnyRequest`,
/// `testA502ShowsTheErrorAndNeverReachesDev`,
/// `testATLSFailureShowsTheErrorAndNeverReachesDev`.
@MainActor struct ProdSignIn {
    /// The production gateway from this build's local config (`ServiceTarget.prodOrigin(info:)`).
    let origin: URL
    let store: PairingStore
    /// Prod's unsent message; a new pairing deletes it, and only it.
    let unsentFile: URL
    var keys: ProdDeviceKeys = .secureEnclave
    var configuration: () -> URLSessionConfiguration = { .ephemeral }
    var approvalWait: Duration = .seconds(180)
    var poll: Duration = .seconds(1)

    var isPaired: Bool { (try? store.load()) != nil }

    func open(context: LAContext, authority: SignInAuthority, invite: PairingInvitation?,
              status: (String) -> Void = { _ in }) async throws -> (session: NativeSession, owner: String) {
        let client = SessionTransport(configuration: handshake())
        defer { client.invalidateAndCancel() }
        var record: ProdPairing
        if let saved = try store.load() {
            guard ServiceTarget.isProd(saved.origin, origin: origin) else {
                throw ChatError("The saved Prod pairing names another host. Forget it and pair again.")
            }
            record = saved
        } else {
            guard let invite else { throw ChatError("Paste the pairing link from the production host to pair this Mac.") }
            guard ServiceTarget.isProd(invite.origin, origin: origin) else {
                throw ChatError("This pairing link is not for Prod (\(origin.host ?? "")).")
            }
            try ConversationCache.removeUnsent(at: unsentFile) // #14459: a new pairing gets no text of an earlier one.
            let made = try keys.create(context)
            record = ProdPairing(origin: origin, keyBlob: made.blob, publicKey: made.publicKey, pendingToken: invite.token)
            try store.save(record)
        }
        let key = try keys.unlock(record.keyBlob, context)
        if let token = record.pendingToken {
            status("Approve this Mac at the production host…")
            let deadline = ContinuousClock.now + approvalWait
            while true {
                let (code, reply) = try await post(client, "enroll", ["token": token, "key": record.publicKey])
                if code != 202 {
                    guard let identity = reply["identity"], !identity.isEmpty else { throw ChatError("Incomplete pairing reply from Prod.") }
                    record.identity = identity
                    record.pendingToken = nil
                    try store.save(record)
                    break
                }
                guard ContinuousClock.now < deadline else { throw ChatError("Approval at the production host timed out. Unlock again to retry.") }
                try await Task.sleep(for: poll)
            }
        }
        guard let identity = record.identity, !identity.isEmpty else { throw ChatError("The Prod pairing is incomplete.") }
        // The key must still be the one that the pairing names; this signature also needs Touch ID.
        let probe = Data(("ta-local-unlock-v1/" + UUID().uuidString).utf8)
        let check = try authority.signing { try key.signature(for: probe) }
        guard let bytes = Data(base64Encoded: record.publicKey),
              try P256.Signing.PublicKey(x963Representation: bytes).isValidSignature(check, for: probe)
        else { throw ChatError("This Mac’s signing key no longer matches its Prod pairing.") }
        status("Connecting to Prod…")
        let (_, issued) = try await post(client, "challenge", ["key": record.publicKey])
        guard let challenge = issued["challenge"], PairingWire.isHandle(challenge) else { throw ChatError("Invalid challenge from Prod.") }
        let text = [PairingWire.openDomain, challenge, record.publicKey].joined(separator: "\n")
        let proof = try authority.signing { try key.signature(for: Data(text.utf8)) }.derRepresentation.base64EncodedString()
        let (_, opened) = try await post(client, "session", ["key": record.publicKey, "challenge": challenge, "proof": proof])
        guard let handle = opened["session"], PairingWire.isHandle(handle), opened["identity"] == identity else {
            throw ChatError("Prod’s session identity changed.")
        }
        let session = NativeSession(remote: origin.appending(path: "api"), signer: key, handle: handle,
                                    configuration: configuration(), authority: authority)
        return (session, origin.absoluteString + "/" + identity)
    }

    private func handshake() -> URLSessionConfiguration {
        let config = configuration()
        config.urlCredentialStorage = nil
        config.httpShouldSetCookies = false
        config.timeoutIntervalForRequest = 12
        return config
    }

    /// A transport failure or a status outside 2xx throws a `ProdFailure`.
    private func post(_ client: SessionTransport, _ path: String,
                      _ fields: [String: String]) async throws -> (Int, [String: String]) {
        let answer: (Int, [String: String])
        do { answer = try await PairingWire.post(client, origin: origin, path: path, fields: fields) }
        catch { throw ProdFailure(error) }
        guard (200..<300).contains(answer.0) else { throw ProdFailure(status: answer.0, detail: answer.1["error"]) }
        return answer
    }
}
