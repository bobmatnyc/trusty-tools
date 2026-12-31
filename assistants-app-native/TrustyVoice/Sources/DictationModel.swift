import Observation
import TrustyVoiceKit

/// Why: the rules of the dictation screen can be tested without a view or a microphone.
/// What: dictated words follow the text that is already there. The user edits the text while the
/// microphone is closed. A failure keeps the words so far.
/// Test: `DictationModelTests`
@MainActor @Observable
final class DictationModel {
    var text = ""
    private(set) var notices: [Notice] = []
    /// Audio arrives, so words count from now on. The microphone opens a moment earlier.
    private(set) var isListening = false
    let microphone = MicrophoneRun()
    @ObservationIgnored private let service: any DictationService
    /// The text before the running dictation.
    @ObservationIgnored private var before = ""

    init(service: any DictationService) { self.service = service }

    var canEdit: Bool { !microphone.state.isRunning }

    func start() {
        guard canEdit else { return }
        notices = []
        before = text
        isListening = false
        microphone.start(open: { [service] in try await service.start() },
                         stop: { [service] in _ = await service.stop() },
                         handle: { [weak self] in self?.handle($0) },
                         failed: { [weak self] in self?.notices.append(Notice($0)) })
    }

    func stop(because cause: String = "Stop was tapped") async { await microphone.stop(because: cause) }

    func dismiss(_ notice: Notice) { notices.removeAll { $0.id == notice.id } }

    private func handle(_ event: DictationEvent) {
        switch event {
        case .microphone(let isOpen):
            // `ended` tells whether it was closed.
            if isOpen { microphone.opened() }
        case .listening:
            isListening = true
        case .text(let words):
            show(words)
        case .ended(let outcome):
            show(outcome.text)
            if let error = outcome.error {
                notices.append(Notice(error))
            } else if !outcome.isComplete, !outcome.text.isEmpty {
                notices.append(Notice("The last words may be missing."))
            }
            if let error = outcome.releaseError { notices.append(Notice(error)) }
            microphone.closed(isReleased: outcome.releaseError == nil, cause: outcome.error)
        }
    }

    private func show(_ words: String) {
        text = before.isEmpty || words.isEmpty ? before + words : before + " " + words
    }
}
