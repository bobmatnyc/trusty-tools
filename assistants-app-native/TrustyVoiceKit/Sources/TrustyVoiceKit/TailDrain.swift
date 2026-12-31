import Foundation
import os

/// Why: an audio tap delivers about 100 ms at a time. Removing it at once on stop loses the last
/// partial buffer, which is the end of the last word.
/// What: completes once, with true when audio captured up to `end` has arrived, or with false
/// after `timeout`. One instance serves one engine run.
/// Test: `drainWaitsForAudioPastTheStopPoint`, `drainTimesOut`
final class TailDrain: Sendable {
    private struct Waiting: Sendable {
        let end: UInt64
        let completion: @Sendable (Bool) -> Void
    }
    private let waiting = OSAllocatedUnfairLock<Waiting?>(initialState: nil)

    /// `end` is a host time, comparable with `mach_absolute_time()`.
    func wait(until end: UInt64, timeout: DispatchTimeInterval, _ completion: @escaping @Sendable (Bool) -> Void) {
        waiting.withLock { $0 = Waiting(end: end, completion: completion) }
        DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + timeout) { [self] in
            complete(with: false, reached: .max)
        }
    }

    /// Call after the buffer itself has been handed on.
    func received(until end: UInt64) {
        complete(with: true, reached: end)
    }

    private func complete(with result: Bool, reached: UInt64) {
        let done = waiting.withLock { state -> Waiting? in
            guard let current = state, current.end <= reached else { return nil }
            state = nil
            return current
        }
        done?.completion(result)
    }
}
