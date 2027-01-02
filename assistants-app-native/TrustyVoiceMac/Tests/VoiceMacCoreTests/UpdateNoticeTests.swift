import Foundation
import Testing
@testable import VoiceMacCore

/// The notice of a newer build: once, and only when nothing else happens.
@MainActor struct UpdateNoticeTests {
    let store = FakeStore()
    let rig: Rig
    private let build = ReadyBuild(number: 20, place: URL(filePath: "/tmp/build-20"))

    init() { rig = Rig(store: store) }

    private func find(_ build: ReadyBuild) {
        rig.app.learn(.ready(build))
        rig.app.offerUpdateNotice()
    }

    @Test func aNewerBuildIsToldOnceAndPutAway() {
        #expect(!rig.app.isDetailVisible)
        find(build)
        #expect(rig.app.showsUpdateNotice && rig.app.isDetailVisible && rig.app.phase == .idle && !rig.app.isFaceOpen)
        rig.app.putUpdateNoticeAway()
        find(build)
        #expect(!rig.app.showsUpdateNotice && !rig.app.isDetailVisible && rig.app.readyBuild == build, "the menu keeps its line")
        find(ReadyBuild(number: 21, place: build.place))
        #expect(rig.app.showsUpdateNotice)
    }

    @Test func anAnswerToTheUserIsNotToldAgain() {
        rig.app.learn(.ready(build), isAsked: true)
        rig.app.offerUpdateNotice()
        #expect(!rig.app.showsUpdateNotice && rig.app.readyBuild == build)
    }

    /// The app started again without a click on the notice.
    @Test func theNextStartDoesNotTellItAgain() {
        find(build)
        let next = Rig(store: store)
        next.app.learn(.ready(build))
        next.app.offerUpdateNotice()
        #expect(!next.app.showsUpdateNotice && next.app.readyBuild == build)
    }

    @Test func aDictationGoesFirst() async {
        await rig.record()
        find(build)
        #expect(rig.app.updateNotice == nil && store.noticedBuild == 0, "it still has to be told")
        await rig.optionW()
        rig.app.offerUpdateNotice()
        #expect(rig.app.showsUpdateNotice)
        await rig.record()
        #expect(!rig.app.showsUpdateNotice)
        await rig.optionW()
        #expect(rig.app.showsUpdateNotice && rig.mac.presses == 2)
    }

    @Test func aHeldTextGoesFirst() async {
        rig.mac.focused = nil
        await rig.record()
        await rig.optionW()
        find(build)
        #expect(rig.app.phase == .held("secret words", .noField) && rig.app.updateNotice == nil)
        rig.app.dismiss()
        rig.app.offerUpdateNotice()
        #expect(rig.app.showsUpdateNotice)
    }

    @Test(arguments: BetaTester.allCases) func aMeetingOrAConversationGoesFirst(tester: BetaTester) {
        #expect(rig.app.desk.take(tester) { _ in } == true)
        find(build)
        #expect(rig.app.updateNotice == nil)
        rig.app.desk.giveBack(tester)
        rig.app.offerUpdateNotice()
        #expect(rig.app.showsUpdateNotice)
    }

    @Test func aListThatTheUserReadsAndAClosedViewGoFirst() {
        rig.app.openHistory()
        find(build)
        #expect(rig.app.updateNotice == nil)
        rig.app.toggleHistory()
        rig.app.dismiss()
        rig.app.closeView()
        rig.app.offerUpdateNotice()
        #expect(rig.app.updateNotice == nil && store.noticedBuild == 0, "nobody would see it")
        rig.app.switchView(to: .full)
        rig.app.offerUpdateNotice()
        #expect(rig.app.showsUpdateNotice && !rig.app.isDetailVisible, "Full shows it itself")
    }

    @Test(arguments: [UpdateAnswer.failed, .upToDate]) func aFailedLookIsNoNotice(answer: UpdateAnswer) {
        rig.app.learn(answer)
        rig.app.offerUpdateNotice()
        #expect(!rig.app.showsUpdateNotice)
        find(build)
        rig.app.learn(answer)
        #expect(rig.app.updateNotice == nil && rig.app.readyBuild == nil, "damaged or taken back meanwhile")
    }

    @Test func showWhereChecksAgain() {
        var checks = 0
        rig.app.openUpdateDetails = { checks += 1 }
        find(build)
        rig.app.showUpdatePlace()
        #expect(checks == 1 && !rig.app.showsUpdateNotice)
    }

    @Test func theWordsSayWhatARestartDoes() {
        #expect(build.title.contains("build 20") && ReadyBuild.restartLine.contains("empties the list of past texts"))
        #expect(ReadyBuild.restartLine.contains("Nothing happens by itself") && UpdateAnswer.ready(build).line.contains(ReadyBuild.restartLine))
    }

    // MARK: A slow folder

    /// Counts the checks, and holds them until `release`.
    private actor Disk {
        private(set) var checks = 0
        private var waiting: [CheckedContinuation<Void, Never>] = []
        func check() async -> UpdateAnswer {
            checks += 1
            await withCheckedContinuation { waiting.append($0) }
            return .upToDate
        }
        func release() {
            waiting.forEach { $0.resume() }
            waiting = []
        }
    }

    @Test func aFolderThatDoesNotAnswerIsAFailedCheckAndIsNotAskedTwice() async {
        let disk = Disk()
        let watch = UpdateWatch(check: { await disk.check() }, pause: { _ in await eventually { await disk.checks > 0 } })
        #expect(await watch.look() == .failed)
        #expect(await watch.look() == .failed)
        #expect(await disk.checks == 1)
        await disk.release()
    }

    @Test func eachLookChecksAgain() async {
        let answers = [UpdateAnswer.ready(build), .failed]
        let disk = Turns(answers)
        let watch = UpdateWatch(check: { await disk.next() }, pause: { _ in try? await Task.sleep(for: .seconds(60)) })
        #expect(await watch.look() == answers[0])
        #expect(await watch.look() == answers[1], "the signature was good at the first look only")
    }

    private actor Turns {
        private var answers: [UpdateAnswer]
        init(_ answers: [UpdateAnswer]) { self.answers = answers }
        func next() -> UpdateAnswer { answers.removeFirst() }
    }
}
