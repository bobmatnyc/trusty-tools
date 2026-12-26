import AVFAudio
import Foundation

/// AVAudioSession activation can wait on the hardware. Serialize it away from
/// the UI, and let a cancelled capture release only its own activation.
final class PhoneAudioRoute: @unchecked Sendable {
    static let shared = PhoneAudioRoute()
    private let queue = DispatchQueue(label: LocalIdentifiers.service("phone-audio-route"), qos: .userInitiated)
    private var owner: UUID? // accessed only on queue

    @MainActor func activate(for id: UUID) async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, any Error>) in
            queue.async { [self] in
                let session = AVAudioSession.sharedInstance()
                do {
                    try session.setCategory(.playAndRecord, mode: .voiceChat, options: [.defaultToSpeaker, .allowBluetoothHFP])
                    try? session.setAllowHapticsAndSystemSoundsDuringRecording(false)
                    try session.setActive(true)
                    owner = id
                    continuation.resume()
                } catch {
                    if owner == id {
                        try? session.setActive(false, options: .notifyOthersOnDeactivation)
                        owner = nil
                    }
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    /// Waits a second first (#14218): a new start in that time takes the active session over instead of
    /// opening it again. The engine is stopped by then, so nothing records in the meantime.
    func release(_ id: UUID) {
        queue.asyncAfter(deadline: .now() + 1) { [self] in
            guard owner == id else { return }
            try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
            owner = nil
        }
    }
}
