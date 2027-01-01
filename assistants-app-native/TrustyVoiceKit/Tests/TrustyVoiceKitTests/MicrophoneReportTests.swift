import Foundation
import Testing
@testable import TrustyVoiceKit

extension DictationEvent {
    var microphone: Bool? { if case .microphone(let isOpen) = self { isOpen } else { nil } }
}

extension ConversationEvent {
    var microphone: Bool? { if case .microphone(let isOpen) = self { isOpen } else { nil } }
}

extension AsyncStream where Element == DictationEvent {
    /// For tests of everything but the microphone reports.
    var withoutMicrophone: AsyncFilterSequence<AsyncStream<DictationEvent>> { filter { $0.microphone == nil } }
}

struct MicrophoneReportTests {
    /// The microphone did not start, and its audio session could not be released.
    private let failedStart = DictationError.capture(.startFailed(.init(Refusal()), sessionRelease: .init(Refusal())))

    @Test func anOpenMicrophoneIsReportedUntilItIsKnownToBeClosed() {
        func run(_ work: (DictationCore) -> Void) -> [DictationEvent] {
            let core = DictationCore(now: .zero, recognizer: FakeRecognizer()) { _, _ in }
            work(core)
            core.released(nil)
            return core.takeEvents()
        }
        func open(_ core: DictationCore) {
            core.authorized(at: .zero)
            core.opened(at: .zero)
        }
        let normal = run { open($0); $0.heard(.samples(sound(1)), at: .zero); $0.fail(.interrupted, at: .zero) }
        #expect(normal.prefix(3) == [.microphone(isOpen: true), .listening, .microphone(isOpen: false)])
        #expect(normal.count == 4, "the outcome is last")

        let ends: [(String, [Bool], Bool, (DictationCore) -> Void)] = [
            ("permission question", [], false, { $0.tick(at: .seconds(60)) }),
            ("microphone does not open", [], false, { $0.authorized(at: .zero); $0.tick(at: .seconds(8)) }),
            ("no sound", [true, false], false, { open($0); $0.tick(at: .seconds(3)) }),
            ("stop before a sound", [true, false], false, { open($0); _ = $0.stop(at: .zero) }),
            ("stop while it opens", [true, false], false, { $0.authorized(at: .zero); _ = $0.stop(at: .zero); $0.opened(at: .zero) }),
            ("lost device", [true, false], false, { open($0); $0.heard(.failed(DictationError.audioDeviceDisconnected), at: .zero) }),
            ("closing hangs", [true], true, { open($0); _ = $0.stop(at: .zero); $0.tick(at: .seconds(2)) }),
            ("closing fails", [true], true, { open($0); _ = $0.stop(at: .zero); $0.released(Refusal()) }),
            ("failed start with a release error", [], true, { $0.authorized(at: .zero); $0.fail(failedStart, at: .zero) })
        ]
        for (name, expected, hasReleaseError, work) in ends {
            let events = run(work)
            #expect(events.compactMap(\.microphone) == expected, "\(name)")
            guard case .ended(let outcome) = events.last else { Issue.record("\(name): no outcome"); continue }
            #expect((outcome.releaseError != nil) == hasReleaseError, "\(name): an unknown state has its error")
        }
    }

    @Test func theConversationReportsAnOpenMicrophoneUntilItIsKnownToBeClosed() {
        func run(_ work: (ConversationCore) -> Void) -> [ConversationEvent] {
            let core = ConversationCore(now: .zero, sampleRate: 10, recognizer: FakeRecognizer(),
                                        latency: { VoiceLatency() }) { _, _ in }
            work(core)
            core.released(nil)
            return core.takeEvents()
        }
        func open(_ core: ConversationCore) {
            core.authorized(at: .zero)
            core.opened(at: .zero)
        }
        let normal = run { open($0); $0.heard(.samples(sound(1)), at: .zero); $0.stop(at: .zero) }
        #expect(normal == [.microphone(isOpen: true), .listening, .microphone(isOpen: false),
                           .ended(.init(error: nil, releaseError: nil))])

        let ends: [(String, [Bool], Bool, (ConversationCore) -> Void)] = [
            ("permission question", [], false, { $0.tick(at: .seconds(60)) }),
            ("microphone does not open", [], false, { $0.authorized(at: .zero); $0.tick(at: .seconds(8)) }),
            ("no sound", [true, false], false, { open($0); $0.tick(at: .seconds(3)) }),
            ("stop while it opens", [true, false], false, { $0.authorized(at: .zero); $0.stop(at: .zero); $0.opened(at: .zero) }),
            ("interruption", [true, false], false, { open($0); $0.heard(.failed(DictationError.interrupted), at: .zero) }),
            ("lost device", [true, false], false, { open($0); $0.heard(.failed(DictationError.audioDeviceDisconnected), at: .zero) }),
            ("closing hangs", [true], true, { open($0); $0.stop(at: .zero); $0.tick(at: .seconds(2)) }),
            ("closing fails", [true], true, { open($0); $0.stop(at: .zero); $0.released(Refusal()) }),
            ("failed start with a release error", [], true,
             { $0.authorized(at: .zero); $0.fail(.listening(failedStart), at: .zero) })
        ]
        for (name, expected, hasReleaseError, work) in ends {
            let events = run(work)
            #expect(events.compactMap(\.microphone) == expected, "\(name)")
            guard case .ended(let outcome) = events.last else { Issue.record("\(name): no outcome"); continue }
            #expect((outcome.releaseError != nil) == hasReleaseError, "\(name): an unknown state has its error")
        }
    }

    @Test func aQuickRestartReportsOnlyItsOwnMicrophone() {
        func dictation(_ work: (DictationCore) -> Void) -> [DictationEvent] {
            let core = DictationCore(now: .zero, recognizer: FakeRecognizer(), earlierAudioIsOpen: true) { _, _ in }
            work(core)
            return core.takeEvents()
        }
        func conversation(_ work: (ConversationCore) -> Void) -> [ConversationEvent] {
            let core = ConversationCore(now: .zero, sampleRate: 10, recognizer: FakeRecognizer(), earlierAudioIsOpen: true,
                                        latency: { VoiceLatency() }) { _, _ in }
            work(core)
            return core.takeEvents()
        }
        // The earlier microphone may still be open: no closed report, but an error.
        #expect(dictation { _ = $0.stop(at: .zero); $0.tick(at: .seconds(2)) }
            == [.ended(.init(text: "", isComplete: false, releaseError: .microphoneDidNotStop))])
        #expect(conversation { $0.stop(at: .zero); $0.tick(at: .seconds(2)) }
            == [.ended(.init(releaseError: .listening(.microphoneDidNotStop)))])
        // It closed, and the new run opened its own.
        #expect(dictation {
            $0.earlierAudioClosed(nil)
            $0.authorized(at: .zero)
            $0.opened(at: .zero)
            _ = $0.stop(at: .zero)
            $0.released(nil)
        } == [.microphone(isOpen: true), .microphone(isOpen: false), .ended(.init(text: "", isComplete: false))])
        #expect(conversation {
            $0.earlierAudioClosed()
            $0.authorized(at: .zero)
            $0.opened(at: .zero)
            $0.stop(at: .zero)
            $0.released(nil)
        } == [.microphone(isOpen: true), .microphone(isOpen: false), .ended(.init())])
    }
}
