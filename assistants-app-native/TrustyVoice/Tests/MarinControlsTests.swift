import Foundation
import os
import Testing
@testable import TrustyVoice

private let path = "/api/speech", offerPath = "/api/speech/controls"
private let all = #"{"pace":[0.8,1.2],"pause_ms":[0,1000],"tone":["today","warm","calm","cheerful","serious"]}"#

/// A body of a request in a form that can be compared. The order of the keys does not count.
private func object(_ data: Data) throws -> NSDictionary { try #require(try JSONSerialization.jsonObject(with: data) as? NSDictionary) }

/// The settings and the Mac's yes to them. The Mac is `FakeMac`: no key, no real Mac and no OpenAI.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct MarinControlsTests {
    private let changed = MarinControls(pace: 110, pauseMs: 500, tone: .warm)
    private let suite = "controls-" + UUID().uuidString

    private func rig(offer: FakeMac.Reply?) async throws -> Rig {
        let rig = try await Rig.paired()
        rig.mac[offerPath] = offer
        rig.mac["/api/speech/prepare"] = .json(204, "")
        rig.mac[path] = .pieces("application/x-ndjson", [Data(#"{"audio":"AEA="}"#.utf8), Data("\n{\"done\":true}\n".utf8)], ends: true)
        return rig
    }
    private func soon(_ ready: @MainActor () -> Bool) async -> Bool {
        let end = ContinuousClock.now + .seconds(10)
        while !ready(), ContinuousClock.now < end { await Task.yield() }
        return ready()
    }
    private func bodies(_ rig: Rig) -> [Data] { rig.mac.requests.filter { $0.path == path }.map(\.body) }
    private static func decoded(_ json: String) throws -> MarinOffer { try JSONDecoder().decode(MarinOffer.self, from: Data(json.utf8)) }

    // MARK: The request

    /// Also after a change and a reset.
    @Test func withNothingChangedNothingIsAsked() async throws {
        let rig = try await self.rig(offer: .json(200, all)), defaults = try #require(UserDefaults(suiteName: suite))
        let setting = MarinSetting(defaults: defaults)
        setting.controls = changed
        setting.controls = .today
        let voice = AnswerVoice(apple: FakeApple(), link: rig.link, controls: { [saved = setting.controls] in saved })
        voice.warm()
        #expect(await soon { rig.mac.count("/api/speech/prepare") == 1 })
        try await rig.link.speak("Ann/Ben: 5.") { _ in }
        try await rig.link.speak("Ann/Ben: 5.", with: setting.controls) { _ in }
        #expect(bodies(rig) == Array(repeating: Data(#"{"text":"Ann/Ben: 5."}"#.utf8), count: 2), "byte for byte as before")
        #expect(rig.mac.count(offerPath) == 0)
        UserDefaults().removePersistentDomain(forName: suite)
    }

    @Test(arguments: [
        (MarinControls(pace: 115), #"{"pace":1.15}"#), (MarinControls(pace: 80), #"{"pace":0.8}"#),
        (MarinControls(pauseMs: 250), #"{"pause_ms":250}"#), (MarinControls(tone: .serious), #"{"tone":"serious"}"#),
        (MarinControls(pace: 110, pauseMs: 500, tone: .warm), #"{"pace":1.1,"pause_ms":500,"tone":"warm"}"#)
    ]) func onlyWhatDiffersIsInTheRequest(controls: MarinControls, json: String) throws {
        let body = try object(MarinClient.body(for: "Hello.", controls: controls))
        let expected = try object(Data(#"{"text":"Hello.","controls":\#(json)}"#.utf8))
        #expect(body == expected)
    }

    @Test(arguments: [
        (all, #"{"text":"Hello.","controls":{"pace":1.1,"pause_ms":500,"tone":"warm"}}"#),
        (#"{"pause_ms":[0,1000],"tone":["today","warm"]}"#, #"{"text":"Hello.","controls":{"pause_ms":500,"tone":"warm"}}"#),
        (#"{"pace":[0.9,1.05],"pause_ms":[0,1000]}"#, #"{"text":"Hello.","controls":{"pause_ms":500}}"#),
        (#"{"tone":["today","calm"]}"#, #"{"text":"Hello."}"#), ("{}", #"{"text":"Hello."}"#)
    ]) func onlyWhatTheMacNamedIsSent(offer: String, json: String) async throws {
        let rig = try await self.rig(offer: .json(200, offer))
        try await rig.link.speak("Hello.", with: changed) { _ in }
        let body = try #require(bodies(rig).first)
        #expect(try object(body) == object(Data(json.utf8)))
        let asked = try #require(rig.mac.requests.first { $0.path == offerPath })
        #expect(asked.method == "GET" && asked.body.isEmpty)
        #expect(asked.headers["X-TA-Session"] == FakeMac.handle && asked.headers["X-TA-Signature"] != nil)
    }

    enum Mac: CaseIterable { case old, lost, broken, unusable }

    /// The sound comes as before, and the values stay for later.
    @Test(arguments: Mac.allCases) func withoutAYesOfTheMacNothingIsSent(mac: Mac) async throws {
        let offer: FakeMac.Reply? = switch mac {
        case .old: nil
        case .lost: .fail(.cannotConnectToHost)
        case .broken: .json(503, "")
        case .unusable: .json(200, #"{"pace":"fast"}"#)
        }
        let rig = try await self.rig(offer: offer)
        let heard = OSAllocatedUnfairLock(initialState: [Float]())
        try await rig.link.speak("Hello.", with: changed) { new in heard.withLock { $0 += new } }
        #expect(bodies(rig) == [Data(#"{"text":"Hello."}"#.utf8)])
        #expect(heard.withLock { $0 } == [0.5])
        #expect(rig.link.voiceOffer == (mac == .old ? .tooOld : .silent))
        #expect(rig.link.phase == .ready)
    }

    @Test func theMacIsAskedOnceInASession() async throws {
        let rig = try await self.rig(offer: .json(200, all))
        #expect(rig.link.voiceOffer == .unknown)
        for _ in 0..<2 { try await rig.link.speak("Hello.", with: changed) { _ in } }
        rig.link.askVoiceOffer()
        #expect(rig.mac.count(offerPath) == 1)
        rig.link.lock()
        #expect(rig.link.voiceOffer == .unknown, "an update of the service ends the session")
        rig.link.askVoiceOffer()
        await rig.link.unlock()
        rig.mac[offerPath] = nil
        try await rig.link.speak("Hello.", with: changed) { _ in }
        #expect(rig.mac.count(offerPath) == 2)
        #expect(rig.link.voiceOffer == .tooOld)
        #expect(bodies(rig).last == Data(#"{"text":"Hello."}"#.utf8))
    }

    @Test func onlyThePageAsksAgainAfterNoAnswer() async throws {
        let rig = try await self.rig(offer: .json(503, ""))
        for _ in 0..<2 { try await rig.link.speak("Hello.", with: changed) { _ in } }
        #expect(rig.mac.count(offerPath) == 1)
        rig.mac[offerPath] = .json(200, all)
        rig.link.askVoiceOffer(again: true)
        let known = VoiceOffer.known(try Self.decoded(all))
        #expect(await soon { rig.link.voiceOffer == known })
    }

    /// The limit for the first sound counts from before the question to the Mac, and a cancel ends the wait.
    @Test func theLimitForTheFirstSoundCoversTheQuestion() async throws {
        let rig = try await self.rig(offer: .silence), link = rig.link, controls = changed, apple = FakeApple()
        let voice = AnswerVoice(apple: apple, marin: { try await link.speak($0, with: controls, receive: $2) }, patience: .milliseconds(200))
        _ = try voice.takes("Hello.", isAllowed: true, stillAllowed: { true })
        let start = ContinuousClock.now
        await #expect(throws: MarinProblem.late) { for try await _ in voice.audio(for: "Hello.") {} }
        #expect(ContinuousClock.now - start < .milliseconds(2_500), "it did not wait for the Mac's answer")
        #expect(rig.mac.count(offerPath) == 1 && rig.mac.count(path) == 0)
        #expect(apple.spoken.isEmpty)
    }

    /// The Mac names the settings only after a second. The text may not leave when the switch goes off meanwhile.
    @Test func nothingIsSentWhenTheSwitchGoesOffDuringTheQuestion() async throws {
        let rig = try await self.rig(offer: .late(200, all)), isOn = OSAllocatedUnfairLock(initialState: true), controls = changed
        let voice = AnswerVoice(apple: FakeApple(), link: rig.link, controls: { controls })
        _ = try voice.takes("Hello.", isAllowed: true, stillAllowed: { isOn.withLock { $0 } })
        let reading = Task { for try await _ in voice.audio(for: "Hello.") {} }
        #expect(await soon { rig.mac.count(offerPath) == 1 })
        isOn.withLock { $0 = false }
        let result = await reading.result
        #expect(throws: MarinProblem.turnedOff) { try result.get() }
        #expect(rig.mac.count(path) == 0)
    }

    /// The question is sent with the turn, before there is an answer.
    @Test func theVoiceTakesTheSettingsOfTheMoment() async throws {
        let rig = try await self.rig(offer: .json(200, all)), values = OSAllocatedUnfairLock(initialState: changed)
        let voice = AnswerVoice(apple: FakeApple(), link: rig.link, controls: { values.withLock { $0 } })
        voice.warm()
        #expect(await soon { rig.link.voiceOffer != .unknown })
        for text in ["One.", "Two."] {
            _ = try voice.takes(text, isAllowed: true, stillAllowed: { true })
            for try await _ in voice.audio(for: text) {}
            values.withLock { $0 = MarinControls(tone: .calm) }
        }
        let sent = try bodies(rig).map { try object($0) }
        let expected = try [#"{"text":"One.","controls":{"pace":1.1,"pause_ms":500,"tone":"warm"}}"#, #"{"text":"Two.","controls":{"tone":"calm"}}"#]
            .map { try object(Data($0.utf8)) }
        #expect(sent == expected)
    }

    @Test func aRefusedSettingSaysWhatToDo() async throws {
        let rig = try await self.rig(offer: .json(200, all))
        rig.mac[path] = .json(400, #"{"error":"Unknown or invalid voice setting."}"#)
        await #expect(throws: MarinProblem.badSettings) { try await rig.link.speak("Hello.", with: changed) { _ in } }
        await #expect(throws: MarinProblem.refused) { try await rig.link.speak("Hello.") { _ in } }
        #expect(MarinProblem.badSettings.localizedDescription == "Your Mac did not accept the voice settings. Reset them under Your Mac.")
        #expect(rig.mac.count(path) == 2, "nothing repeats by itself")
    }

    // MARK: What the Mac says

    @Test func theAppReadsWhatTheMacNames() throws {
        let offer = try Self.decoded(#"{"pace":[0.5,1.15],"pause_ms":[0,600],"tone":["today","warm","loud"],"later":1}"#)
        #expect(offer.pace == 80...115, "not more than the app knows")
        #expect(offer.pauseMs == 0...600)
        #expect(offer.tones == [.today, .warm])
        let less = try Self.decoded(#"{"pace":[2,1e300]}"#)
        #expect(less.pace == nil && less.pauseMs == nil && less.tones.isEmpty)
    }

    @Test(arguments: [#"{"pace":[1.2,0.8]}"#, #"{"pace":[1]}"#, #"{"pace":true}"#, #"{"pause_ms":["0","1"]}"#, #"{"tone":"warm"}"#, "[]", ""])
    func anAnswerThatIsNotUsableIsNoYes(json: String) {
        #expect(throws: (any Error).self) { try Self.decoded(json) }
    }

    // MARK: The app's settings

    @Test func theValuesSurviveARestart() throws {
        let defaults = try #require(UserDefaults(suiteName: suite))
        #expect(MarinSetting(defaults: defaults).controls == .today)
        MarinSetting(defaults: defaults).controls = changed
        let next = MarinSetting(defaults: defaults)
        #expect(next.controls == changed)
        #expect(next.mustAsk, "they are no yes to Marin")
        next.controls = .today
        #expect(MarinSetting(defaults: defaults).controls == .today)
        defaults.set(300, forKey: "marinPace")
        defaults.set(-1, forKey: "marinPauseMs")
        defaults.set("loud", forKey: "marinTone")
        #expect(MarinControls.saved(in: defaults) == .today, "a value that this version does not know")
        UserDefaults().removePersistentDomain(forName: suite)
    }

    @Test func eachStateOfTheMacHasItsLine() throws {
        let known = VoiceOffer.known(try Self.decoded(all))
        #expect(MarinControlsSections.line(isUnlocked: true, offer: .tooOld) == "Your Mac's voice service is too old for these settings. Marin speaks as before.")
        #expect(MarinControlsSections.line(isUnlocked: true, offer: .silent) == "Your Mac did not say which settings it knows. Marin speaks as before.")
        #expect(MarinControlsSections.line(isUnlocked: true, offer: .unknown) == "Asking your Mac which settings it knows.")
        #expect(MarinControlsSections.line(isUnlocked: true, offer: known) == nil)
        #expect(MarinControlsSections.line(isUnlocked: false, offer: known) == "Unlock your Mac to change the voice settings.")
    }

    @Test func aSavedValueThatTheMacDoesNotOfferIsNamed() {
        #expect(MarinControlsSections.note("120 %", isNamed: true, isSent: false) == "Your Mac does not offer your saved value, 120 %, so it is not used.")
        #expect(MarinControlsSections.note("120 %", isNamed: false, isSent: false) == "Your Mac does not offer this setting.")
        #expect(MarinControlsSections.note("110 %", isNamed: true, isSent: true) == nil)
    }

    @Test func theLabelsAreExact() {
        #expect(MarinControlsSections.exactly == "Set exactly")
        #expect(MarinControlsSections.asked == "Asked of Marin, not certain")
        #expect(MarinControlsSections.paceText.contains("Faster or slower playback of the finished sound"))
        #expect(MarinComparison.Part.allCases.map(\.title) == ["As today", "Your settings"])
    }
}
