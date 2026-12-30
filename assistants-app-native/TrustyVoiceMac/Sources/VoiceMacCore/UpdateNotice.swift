/// Why: the user should hear once that a newer build is there, and never in the middle of the work.
/// What: `learn` takes the answer of each look, `offerUpdateNotice` shows the notice at the first quiet moment. Its number is saved then,
/// so it never comes twice; later only the menu has a line. A failed look takes both away.
/// Test: `UpdateNoticeTests`
extension DictationController {
    /// `isAsked`: the user hears this answer from "Check for Updates", so no notice says it again.
    public func learn(_ answer: UpdateAnswer, isAsked: Bool = false) {
        let build: ReadyBuild? = if case .ready(let build) = answer { build } else { nil }
        if readyBuild != build { readyBuild = build }
        if isAsked, let build { ports.store.noticedBuild = max(ports.store.noticedBuild, build.number) }
        if let updateNotice, isAsked || updateNotice != build { self.updateNotice = nil }
    }

    /// Called every second. It reads only what the app has in memory.
    public func offerUpdateNotice() {
        guard let build = readyBuild, build.number > ports.store.noticedBuild, isQuiet, !isPaneOpen, !isHistoryOpen,
              isMiniVisible || (isFullVisible && !isFullCovered) else { return }
        ports.store.noticedBuild = build.number
        updateNotice = build
    }

    /// It goes away while the user dictates and is there again afterwards, until it is put away.
    public var showsUpdateNotice: Bool { updateNotice != nil && isQuiet }

    private var isQuiet: Bool { phase == .idle && pasteRoll == nil && draft == nil && desk.holder == nil }

    public func putUpdateNoticeAway() { updateNotice = nil }

    /// The Show Where button. The build is checked again before the answer.
    public func showUpdatePlace() {
        putUpdateNoticeAway()
        openUpdateDetails()
    }
}

extension ReadyBuild {
    public var title: String { "A newer build is ready: build \(number)." }
    public static let restartLine = "Nothing happens by itself. A restart empties the list of past texts."
}

/// Why: a folder can be on a disk that does not answer, and neither the app nor the user may wait for that.
/// What: one check at a time, and at most 20 seconds of waiting for it; then it has failed. A check that hangs is not started again.
/// Test: `UpdateNoticeTests`
@MainActor public final class UpdateWatch {
    static let limit = Duration.seconds(20)
    private let check: @Sendable () async -> UpdateAnswer
    private let pause: @MainActor (Duration) async -> Void
    private var running: Task<UpdateAnswer, Never>?

    public init(check: @escaping @Sendable () async -> UpdateAnswer, pause: @escaping @MainActor (Duration) async -> Void) {
        self.check = check
        self.pause = pause
    }

    public func look() async -> UpdateAnswer {
        let work = running ?? begin()
        let (answers, answer) = AsyncStream<UpdateAnswer>.makeStream()
        Task { answer.yield(await work.value) }
        let end = Task {
            await pause(Self.limit)
            answer.yield(.failed)
        }
        defer { end.cancel() }
        // Not `first(where:)`: it runs outside the main actor, and Swift 6 lets no closure of the main actor go there.
        for await answer in answers { return answer }
        return .failed
    }

    private func begin() -> Task<UpdateAnswer, Never> {
        let work = Task {
            let answer = await check()
            running = nil
            return answer
        }
        running = work
        return work
    }
}
