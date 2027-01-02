import Foundation
import os
#if os(macOS)
import AppKit
import CoreAudio
#endif

/// Why: tests need no other app that records.
/// What: the app that records now besides this one, or nil. It throws when that is unknown and never takes unknown for nobody.
/// Test: `FakeRecorders` stands in for it in `PausingConversationTests`.
protocol RecorderWatch: Sendable {
    func recorder() async throws -> OtherRecorder?
}

/// Why: a process can end between the list and the question, and that is not a failure.
/// What: finds the first process besides `own` that records. `isGone` names the errors of a process that has ended;
/// every other error is passed on.
/// Test: `RecorderRuleTests`
enum RecorderRule {
    struct Process {
        let isRecording: () throws -> Bool
        let pid: () throws -> pid_t
    }

    static func other(than own: pid_t, in processes: [Process], isGone: (any Error) -> Bool) throws -> pid_t? {
        for process in processes {
            do {
                guard try process.isRecording() else { continue }
                let pid = try process.pid()
                if pid != own { return pid }
            } catch where isGone(error) { continue }
        }
        return nil
    }
}

/// Why: a call into a system that hangs must not look like "nobody records".
/// What: the first answer counts, that of `work` or `error` after `limit`.
/// Test: `anAnswerThatDoesNotComeIsAnError`
enum Deadline {
    static func answer<T: Sendable>(within limit: DispatchTimeInterval, or error: any Error, on queue: DispatchQueue,
                                    _ work: @escaping @Sendable () throws -> T) async throws -> T {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<T, any Error>) in
            let waiting = OSAllocatedUnfairLock<CheckedContinuation<T, any Error>?>(initialState: continuation)
            let give: @Sendable (Result<T, any Error>) -> Void = { result in
                let first = waiting.withLock { waiting in
                    defer { waiting = nil }
                    return waiting
                }
                first?.resume(with: result)
            }
            queue.async { give(Result(catching: work)) }
            DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + limit) { give(.failure(error)) }
        }
    }
}

#if os(macOS)
/// Why: the user dictates into another app, or is in a call, while the conversation is on.
/// What: asks CoreAudio which processes take sound in. It knows this app by its process number, because the bundle id of
/// CoreAudio did not match in a trial. It asks for no permission and hears nothing. `AudioHardwareSystem` came with macOS 15.
/// Test: `RecorderRuleTests` for the choice; the system itself by hand on a Mac.
@available(macOS 15, *)
struct MacRecorders: RecorderWatch {
    struct NoAnswer: LocalizedError {
        var errorDescription: String? { "CoreAudio did not answer." }
    }
    private let queue = DispatchQueue(label: "TrustyVoiceKit.recorders", qos: .userInitiated)

    func recorder() async throws -> OtherRecorder? {
        try await Deadline.answer(within: .seconds(1), or: NoAnswer(), on: queue) {
            let processes = try AudioHardwareSystem.shared.processes.map { process in
                RecorderRule.Process(isRecording: { try process.isRunningInput }, pid: { try process.pid })
            }
            let pid = try RecorderRule.other(than: getpid(), in: processes) {
                ($0 as? AudioHardwareError)?.error == kAudioHardwareBadObjectError
            }
            return pid.map { OtherRecorder(name: name(of: $0)) }
        }
    }

    /// The name that the user knows, else that of the program.
    private func name(of pid: pid_t) -> String? {
        if let name = NSRunningApplication(processIdentifier: pid)?.localizedName { return name }
        var name = [UInt8](repeating: 0, count: 256)
        let length = proc_name(pid, &name, UInt32(name.count))
        return length > 0 ? String(decoding: name.prefix(Int(length)), as: UTF8.self) : nil
    }
}
#endif
