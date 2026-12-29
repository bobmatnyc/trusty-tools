import AVFAudio
import Foundation
import os
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

/// Notes each request. While `isHeld`, none ends before it is cancelled.
private final class FakeVoice: Sendable {
    private struct State { var asked: [MarinControls] = []; var texts: Set<String> = []; var isHeld = false; var cancelled = 0; var problem: MarinProblem?; var isEndless = false; var seconds = 0 }
    private let state = OSAllocatedUnfairLock(initialState: State())
    var asked: [MarinControls] { state.withLock { $0.asked } }
    var texts: Set<String> { state.withLock { $0.texts } }
    var cancelled: Int { state.withLock { $0.cancelled } }
    func hold(_ isHeld: Bool) { state.withLock { $0.isHeld = isHeld } }
    /// Seconds of sound that were sent while `runOn` was set.
    var seconds: Int { state.withLock { $0.seconds } }
    func runOn() { state.withLock { $0.isEndless = true } }
    func fail(_ problem: MarinProblem?) { state.withLock { $0.problem = problem } }

    func speak(_ text: String, _ controls: MarinControls, _ receive: MarinClient.Receive) async throws {
        state.withLock {
            $0.asked.append(controls)
            $0.texts.insert(text)
        }
        while state.withLock({ $0.isHeld }) {
            do { try await Task.sleep(for: .milliseconds(5)) } catch {
                state.withLock { $0.cancelled += 1 }
                throw error
            }
        }
        if let problem = state.withLock({ $0.problem }) { throw problem }
        // Bounded, so that a missing limit fails and does not hang.
        while state.withLock({ $0.isEndless && $0.seconds < 90 }) {
            try Task.checkCancellation()
            state.withLock { $0.seconds += 1 }
            receive([Float](repeating: 0.1, count: 24_000))
        }
        receive([0.5, -0.5])
    }
}

/// The comparison alone and in the app. The waits are short, so that a missing rule fails and does not hang.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct MarinComparisonTests {
    private let voice = FakeVoice(), player = FakePlayer(), changed = MarinControls(pace: 90, tone: .calm)
    private let folder = URL.temporaryDirectory.appending(path: "comparison-" + UUID().uuidString, directoryHint: .isDirectory)
    private let comparison: MarinComparison

    init() {
        comparison = MarinComparison(speak: { [voice] in try await voice.speak($0, $1, $3) }, player: player, folder: folder)
        comparison.isAllowed = { true }
    }

    private func soon(_ ready: @MainActor () -> Bool) async -> Bool {
        let end = ContinuousClock.now + .seconds(10)
        while !ready(), ContinuousClock.now < end { await Task.yield() }
        return ready()
    }
    private func settle() async { for _ in 0..<50 { await Task.yield() } }
    private func exists(_ file: URL) -> Bool { FileManager.default.fileExists(atPath: file.path()) }

    @Test func onePhraseAsTodayThenWithTheUsersSettings() async throws {
        let stopped = Box(0)
        comparison.beforePlaying = { stopped.value += 1 }
        comparison.start(changed)
        comparison.start(changed)
        #expect(comparison.step == .loading)
        try #require(await soon { comparison.step == .playing(.today) })
        #expect(voice.asked == [.today, changed], "both are loaded before the first one plays")
        #expect(voice.texts == [MarinComparison.phrase])
        #expect(stopped.value == 1)
        let first = try #require(player.files.first)
        #expect(exists(first))
        player.ended?(nil)
        #expect(comparison.step == .playing(.yours))
        let second = try #require(player.files.first)
        #expect(second != first && exists(second))
        player.ended?(nil)
        #expect(comparison.step == .idle && comparison.problem == nil)
        #expect(!exists(first) && !exists(second))
        #expect(voice.asked.count == 2)
    }

    @Test func aStopWhileLoadingClosesTheRequest() async throws {
        voice.hold(true)
        comparison.start(changed)
        try #require(await soon { voice.asked.count == 1 })
        comparison.stop()
        #expect(comparison.step == .idle)
        #expect(await soon { voice.cancelled == 1 })
        voice.hold(false)
        await settle()
        #expect(voice.asked.count == 1 && player.files.isEmpty && comparison.problem == nil)
        comparison.start(changed)
        #expect(await soon { comparison.step == .playing(.today) }, "a new one can follow at once")
        comparison.stop()
    }

    @Test func aStopWhilePlayingIsTheEnd() async throws {
        comparison.start(changed)
        try #require(await soon { comparison.step == .playing(.today) })
        let ended = player.ended, file = try #require(player.files.first)
        comparison.stop()
        #expect(comparison.step == .idle && player.ended == nil && !exists(file))
        ended?(nil)
        #expect(comparison.step == .idle, "a late end starts nothing")
    }

    @Test(arguments: [MarinProblem.refused, .busy, .sessionEnded]) func aFailureSaysWhyAndNothingPlays(problem: MarinProblem) async throws {
        voice.fail(problem)
        comparison.start(changed)
        #expect(await soon { comparison.problem != nil })
        #expect(comparison.problem == (problem == .sessionEnded ? "The session with your Mac has ended. Unlock it, then compare again." : problem.localizedDescription))
        #expect(comparison.step == .idle && player.files.isEmpty && voice.asked.count == 1)
        voice.fail(nil)
        player.refusal = Refusal()
        comparison.start(changed)
        #expect(comparison.problem == nil)
        #expect(await soon { comparison.problem == "Refused" })
        #expect(comparison.step == .idle)
    }

    /// A refusal is made at once: a start that is not refused is `loading` when it returns.
    @Test func withoutADifferenceNothingIsSent() async {
        comparison.start(.today)
        #expect(comparison.step == .idle)
        await settle()
        #expect(voice.asked.isEmpty)
    }

    @Test func withoutTheYesNothingIsSent() async {
        comparison.isAllowed = { false }
        comparison.start(changed)
        #expect(comparison.step == .idle)
        await settle()
        #expect(voice.asked.isEmpty)
    }

    @Test func aYesTakenBackStopsTheSecondRequest() async throws {
        let isOn = Box(true)
        comparison.isAllowed = { isOn.value }
        voice.hold(true)
        comparison.start(changed)
        try #require(await soon { voice.asked.count == 1 })
        isOn.value = false
        voice.hold(false)
        #expect(await soon { comparison.step == .idle })
        #expect(voice.asked.count == 1 && player.files.isEmpty)
    }

    // MARK: The sounds

    @Test func aFailedWriteLeavesNothing() async throws {
        let written = Box(false)
        let comparison = MarinComparison(speak: { [voice] in try await voice.speak($0, $1, $3) }, player: player, folder: folder) { _, url in
            try Data([1]).write(to: url)
            written.value = true
            throw Refusal()
        }
        comparison.isAllowed = { true }
        comparison.start(changed)
        #expect(await soon { comparison.problem == "Refused" })
        #expect(written.value && !exists(folder) && player.files.isEmpty)
    }

    @Test func whatACrashLeftIsDeletedAtTheNextStart() throws {
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try Data([1]).write(to: folder.appending(path: "old.caf"))
        _ = MarinComparison(player: player, folder: folder)
        #expect(!exists(folder))
    }

    @Test func aSoundOverAMinuteEndsTheRequest() async throws {
        voice.runOn()
        comparison.start(changed)
        #expect(await soon { comparison.problem == MarinProblem.broken.localizedDescription })
        #expect(voice.seconds == 61)
        #expect(comparison.step == .idle && voice.asked.count == 1 && player.files.isEmpty)
    }

    // MARK: In the app

    private func app(_ service: FakeConversation, _ replies: FakeReplies, _ defaults: UserDefaults) -> AppModel {
        AppModel(dictation: FakeDictation(), conversation: service, replies: replies,
                 meeting: MeetingModel(service: FakeMeeting(), store: temporaryStore(), player: FakePlayer()),
                 route: AudioRoute(center: NotificationCenter(), read: { "Input: A. Output: B." }), language: "German",
                 comparison: comparison, defaults: defaults)
    }

    @Test func itIsNoTurnAndOpensNoMicrophone() async throws {
        let suite = "comparison-" + UUID().uuidString, defaults = try #require(UserDefaults(suiteName: suite))
        let service = FakeConversation(), replies = FakeReplies(), app = self.app(service, replies, defaults)
        comparison.start(changed)
        #expect(comparison.step == .idle, "no yes to Marin yet")
        app.conversation.marin.isOn = true
        comparison.start(changed)
        try #require(await soon { comparison.step == .playing(.today) })
        #expect(app.microphone == .closed && service.stream.starts == 0)
        #expect(replies.sent.isEmpty && app.conversation.messages.isEmpty && service.spoken.isEmpty)
        // The microphone comes first.
        app.conversation.start()
        #expect(await soon { service.stream.starts == 1 })
        #expect(comparison.step == .idle && player.ended == nil)
        comparison.start(changed)
        #expect(comparison.step == .idle, "not while the microphone is open")
        await app.conversation.stop()
        comparison.start(changed)
        try #require(await soon { comparison.step == .playing(.today) })
        await app.leaveScreen()
        #expect(comparison.step == .idle)
        UserDefaults().removePersistentDomain(forName: suite)
    }

    /// Over the real link: the voice requests, the question for the settings and nothing else. A lock ends it.
    @Test func overTheLinkItMakesTwoVoiceRequestsAndNoTurn() async throws {
        let rig = try await Rig.paired(), link = rig.link, before = rig.mac.requests.count
        let comparison = MarinComparison(speak: { try await link.speak($0, with: $1, receive: $3, isAllowed: $2) }, player: player,
                                         folder: folder)
        comparison.isAllowed = { true }
        rig.mac["/api/speech/controls"] = .json(200, #"{"pace":[0.8,1.2],"tone":["today","calm"]}"#)
        rig.mac["/api/speech"] = .pieces("application/x-ndjson", [Data("{\"audio\":\"AEA=\"}\n{\"done\":true}\n".utf8)], ends: true)
        comparison.start(changed)
        try #require(await soon { comparison.step == .playing(.today) })
        let requests = rig.mac.requests.dropFirst(before)
        #expect(requests.map(\.path) == ["/api/speech", "/api/speech/controls", "/api/speech"])
        let first = try #require(requests.first)
        let today = try MarinClient.body(for: MarinComparison.phrase)
        #expect(first.body == today)
        #expect(requests.last?.body.range(of: Data("0.9".utf8)) != nil)
        comparison.stop()
        rig.mac["/api/speech"] = .pieces("application/x-ndjson", [], ends: false)
        comparison.start(changed)
        try #require(await soon { rig.mac.count("/api/speech") == 3 })
        link.lock()
        #expect(await soon { comparison.step == .idle })
        #expect(comparison.problem == nil)
        comparison.start(changed)
        #expect(await soon { comparison.problem == MarinProblem.notConnected.localizedDescription })
        #expect(rig.mac.count("/api/speech") == 3)
    }

    /// As in the app, over the real link: the Mac names the settings only after a second.
    @Test func aYesTakenBackDuringTheQuestionSendsNoSettings() async throws {
        let rig = try await Rig.paired(), link = rig.link, isOn = Box(true)
        let comparison = MarinComparison(speak: { try await link.speak($0, with: $1, receive: $3, isAllowed: $2) }, player: player,
                                         folder: folder)
        comparison.isAllowed = { isOn.value }
        rig.mac["/api/speech/controls"] = .late(200, #"{"pace":[0.8,1.2]}"#)
        rig.mac["/api/speech"] = .pieces("application/x-ndjson", [Data("{\"audio\":\"AEA=\"}\n{\"done\":true}\n".utf8)], ends: true)
        comparison.start(changed)
        #expect(await soon { rig.mac.count("/api/speech/controls") == 1 })
        isOn.value = false
        #expect(await soon { comparison.step == .idle })
        #expect(comparison.problem == MarinProblem.turnedOff.localizedDescription)
        #expect(rig.mac.count("/api/speech") == 1, "only the phrase as today")
    }
}
