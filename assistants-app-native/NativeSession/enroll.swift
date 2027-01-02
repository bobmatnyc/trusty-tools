// Run once on the target Mac when building the prototype. Ship only the public enrollment.
import CryptoKit
import Foundation
import Security

let fm = FileManager.default
let folder = try fm.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
    .appendingPathComponent("Trusty Native Session", isDirectory: true)
try fm.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
// The original identity still approves mobile devices. Its public key also
// identifies existing chat caches, so changing its access policy would break continuity.
let macUnlock = Array(CommandLine.arguments.dropFirst()) == ["--mac-unlock"]
let blob = folder.appendingPathComponent(macUnlock ? "mac-unlock.sealed" : "identity.sealed")
let key: SecureEnclave.P256.Signing.PrivateKey
if fm.fileExists(atPath: blob.path) {
    key = try .init(dataRepresentation: Data(contentsOf: blob))
} else {
    var error: Unmanaged<CFError>?
    let presence: SecAccessControlCreateFlags = macUnlock ? .userPresence : .biometryCurrentSet
    guard let access = SecAccessControlCreateWithFlags(nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        [presence, .privateKeyUsage], &error) else { throw error!.takeRetainedValue() }
    key = try .init(accessControl: access)
    try key.dataRepresentation.write(to: blob, options: .withoutOverwriting)
    try fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: blob.path)
}
let enrollment = ["user": NSUserName(), "uid": String(getuid()), "publicKey": key.publicKey.x963Representation.base64EncodedString()]
// #14939: sorted keys, so the same enrollment is the same bytes on every run.
let encoder = JSONEncoder()
encoder.outputFormatting = .sortedKeys
let data = try encoder.encode(enrollment)
FileHandle.standardOutput.write(data)
