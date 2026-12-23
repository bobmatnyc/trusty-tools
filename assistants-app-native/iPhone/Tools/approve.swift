import Foundation
import LocalAuthentication
import CryptoKit

// The local gateway supplies the public key and the challenge being approved.
let key = CommandLine.arguments[1]
let challenge = CommandLine.arguments[2]
let auth = LAContext()
auth.localizedFallbackTitle = ""
let reason = CommandLine.arguments.dropFirst(3).first == "--pair-device"
    ? "Pair this iPhone with Trusty Assistants until you revoke it in Paired Devices."
    : "Authorize this iPhone’s Trusty Assistants session."
var problem: NSError?
guard auth.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: &problem), auth.biometryType == .touchID,
      try await auth.evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, localizedReason: reason) else { exit(1) }
defer { auth.invalidate() }
let blob = URL.applicationSupportDirectory.appending(path: "Trusty Native Session/identity.sealed")
let identity = try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: Data(contentsOf: blob), authenticationContext: auth)
let bytes = Data(["ta-session-v1", challenge, String(getuid()), key].joined(separator: "\n").utf8)
let proof = try identity.signature(for: bytes).derRepresentation.base64EncodedString()
FileHandle.standardOutput.write(try JSONEncoder().encode(["key": key, "proof": proof]))
