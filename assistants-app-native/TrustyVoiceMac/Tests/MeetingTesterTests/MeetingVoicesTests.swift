import CryptoKit
import Foundation
import NamedVoices
import Testing
@testable import FileTranscript
@testable import MeetingTester

/// Speaker 1 is "Anna" by her made-up numbers, speaker 2 is "Ben".
@MainActor struct MeetingVoicesTests {
    private let anna = person("Anna", [1, 0, 0]), ben = person("Ben", [0, 1, 0])

    @Test func nothingIsComparedOrStoredBeforeTheFirstConfirm() async throws {
        let rig = try await VoiceRig()
        #expect(rig.labels == ["Speaker 1", "Speaker 2", "Speaker 3"])
        rig.name(1, "Anna")
        await rig.voices.textIsReady()
        await rig.voices.look()
        #expect(rig.embedder.calls.isEmpty && rig.voices.message == nil)
        #expect(!rig.voices.hasVoices && !rig.store.hasVoices && rig.keys.keys.isEmpty)
    }

    @Test func aTickAloneStoresNothing() async throws {
        let rig = try await VoiceRig()
        rig.name(1, "Anna")
        rig.voices.askToRemember(1)
        #expect(rig.voices.question?.name == "Anna" && rig.voices.question?.replaces == false)
        rig.voices.question = nil
        #expect(!rig.store.hasVoices && rig.embedder.calls.isEmpty)
    }

    @Test func theConfirmStoresNameNumbersAndDate() async throws {
        let rig = try await VoiceRig()
        rig.name(1, "Anna")
        await rig.remember(1)
        #expect(rig.saved == [StoredVoice(name: "Anna", numbers: [60, 0, 0], mark: "m1", dates: [VoiceRig.day])])
        #expect(rig.voices.rememberedDate(of: 1) == VoiceRig.day && rig.voices.hasVoices)
        rig.voices.askToRemember(1)
        #expect(rig.voices.question?.replaces == true, "storing again is asked again")
    }

    @Test func lookingSuggestsAndNamesNothing() async throws {
        let rig = try await VoiceRig(stored: [anna, ben])
        await rig.voices.look()
        #expect(rig.voices.suggestion(for: 1) == "Anna" && rig.voices.suggestion(for: 2) == "Ben")
        #expect(rig.voices.suggestion(for: 3) == nil)
        #expect(rig.labels == ["Speaker 1", "Speaker 2", "Speaker 3"])
        #expect(rig.transcript?.copyText.contains("Anna") == false)
    }

    @Test func yesNamesThisTextAndStoresNothing() async throws {
        let rig = try await VoiceRig(stored: [anna])
        await rig.voices.look()
        #expect(rig.voices.suggestion(for: 1) == "Anna")
        let before = try Data(contentsOf: rig.store.directory.appending(path: "voices.sealed"))
        rig.voices.accept(1)
        #expect(rig.labels == ["Anna", "Speaker 2", "Speaker 3"])
        #expect(rig.voices.suggestion(for: 1) == nil)
        #expect(try Data(contentsOf: rig.store.directory.appending(path: "voices.sealed")) == before)
    }

    @Test func noTakesTheQuestionAway() async throws {
        let rig = try await VoiceRig(stored: [anna])
        await rig.voices.look()
        #expect(rig.voices.suggestion(for: 1) == "Anna")
        rig.voices.refuse(1)
        #expect(rig.voices.suggestion(for: 1) == nil)
        #expect(rig.labels == ["Speaker 1", "Speaker 2", "Speaker 3"])
    }

    @Test func underAMinuteNothingIsAskedOrCompared() async throws {
        let rig = try await VoiceRig(stored: [person("Cleo", [0, 0, 1])])
        rig.name(3, "Cleo")
        #expect(!rig.voices.canRemember(3) && rig.voices.canRemember(1))
        rig.voices.askToRemember(3)
        #expect(rig.voices.question == nil)
        await rig.open()
        await rig.voices.look()
        #expect(rig.voices.suggestion(for: 3) == nil)
        #expect(rig.embedder.calls.flatMap { $0 }.allSatisfy { $0.lowerBound < 155 })
    }

    @Test func numbersOfAnotherModelAreNotComparedAndAreDeleted() async throws {
        let rig = try await VoiceRig(stored: [person("Anna", [1, 0, 0], mark: "old")])
        await rig.voices.look()
        #expect(rig.voices.suggestion(for: 1) == nil && rig.embedder.calls.isEmpty)
        #expect(rig.saved.map(\.name) == ["Anna"] && rig.saved.first?.numbers == nil)
        #expect(rig.saved.first?.dates.count == 1)
        #expect(rig.voices.message == MeetingVoices.nothingFound)
    }

    @Test func deletingAPersonRemovesNameNumbersAndLabel() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.name(1, "Anna")
        await rig.remember(1)
        rig.name(2, "anna")
        rig.voices.delete("Anna")
        #expect(rig.saved == [ben])
        #expect(rig.labels == ["Speaker 1", "Speaker 2", "Speaker 3"])
        #expect(rig.voices.rememberedDate(of: 1) == nil)
    }

    @Test func deleteAllRemovesFileKeyAndNames() async throws {
        let rig = try await VoiceRig(stored: [anna, ben])
        await rig.voices.look()
        rig.voices.accept(1)
        rig.voices.deleteAll()
        #expect(!rig.store.hasVoices && rig.keys.keys.isEmpty && !rig.voices.hasVoices)
        #expect(rig.labels == ["Speaker 1", "Speaker 2", "Speaker 3"])
        #expect(rig.voices.suggestion(for: 2) == nil)
    }

    @Test func anUnreadableFileIsNotOverwritten() async throws {
        let rig = try await VoiceRig(stored: [ben])
        let file = rig.store.directory.appending(path: "voices.sealed")
        let before = try Data(contentsOf: file)
        rig.name(1, "Anna")
        rig.keys.refuses = true
        rig.voices.askToRemember(1)
        #expect(rig.voices.question == nil && rig.voices.message == MeetingVoices.unreadable)
        await rig.voices.look()
        #expect(rig.voices.message == MeetingVoices.unreadable && rig.embedder.calls.isEmpty)
        #expect(try Data(contentsOf: file) == before)
    }

    @Test func aKeyThatCannotBeMadeStoresNothing() async throws {
        let rig = try await VoiceRig()
        rig.name(1, "Anna")
        rig.keys.refuses = true
        await rig.remember(1)
        #expect(!rig.store.hasVoices && rig.voices.message == MeetingVoices.notSaved)
        #expect(rig.voices.rememberedDate(of: 1) == nil)
    }

    @Test func onlyAClickLooksUnlessTheSwitchSaysOtherwise() async throws {
        #expect(VoiceRules.looksOnlyAfterClick)
        let waiting = try await VoiceRig(stored: [anna])
        await waiting.voices.textIsReady()
        #expect(waiting.embedder.calls.isEmpty && waiting.voices.suggestion(for: 1) == nil)
        let looking = try await VoiceRig(stored: [anna], looksOnlyAfterClick: false)
        await looking.voices.textIsReady()
        #expect(looking.voices.suggestion(for: 1) == "Anna")
    }

    @Test func aDeleteWhileTheNumbersAreMadeWins() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.name(1, "Anna")
        rig.embedder.during = { rig.voices.deleteAll() }
        await rig.remember(1)
        #expect(!rig.store.hasVoices && rig.keys.keys.isEmpty)
    }

    @Test func aNewTextHasNoQuestionFromTheOldOne() async throws {
        let rig = try await VoiceRig(stored: [anna])
        await rig.voices.look()
        #expect(rig.voices.suggestion(for: 1) == "Anna")
        await rig.open()
        #expect(rig.voices.suggestion(for: 1) == nil)
    }

    @Test func aFailedFirstRememberIsSaidWithNoVoiceStored() async throws {
        let rig = try await VoiceRig()
        rig.name(1, "Anna")
        rig.keys.refuses = true
        await rig.remember(1)
        #expect(rig.voices.textLines == MeetingVoices.TextLines(offersLook: false, message: MeetingVoices.notSaved))
    }

    @Test func withoutAModelMarkRememberAndLookSayIt() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.name(1, "Anna")
        rig.embedder.mark = nil
        await rig.remember(1)
        #expect(rig.voices.message == MeetingVoices.noModel && rig.saved == [ben])
        await rig.open()
        #expect(rig.voices.message == nil)
        await rig.voices.look()
        #expect(rig.voices.message == MeetingVoices.noModel && rig.embedder.calls.isEmpty)
    }

    @Test func aFailureOfTheModelIsNotBlamedOnTheStore() async throws {
        let rig = try await VoiceRig()
        rig.name(1, "Anna")
        rig.embedder.fails = true
        await rig.remember(1)
        #expect(rig.voices.message == MeetingVoices.notMade && !rig.store.hasVoices)
    }

    @Test func nothingFoundDoesNotStayForAnotherText() async throws {
        let rig = try await VoiceRig(stored: [person("Dana", [0.5, 0.5, 0.5])])
        await rig.voices.look()
        #expect(rig.voices.message == MeetingVoices.nothingFound)
        await rig.open()
        #expect(rig.voices.message == nil)
    }

    @Test func theStartOfTheTesterRemovesALeftKey() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.keys.keys["left"] = SymmetricKey(size: .bits256)
        _ = MeetingVoices(text: rig.text, store: rig.store, embedder: rig.embedder)
        #expect(rig.keys.keys.count == 1 && rig.saved == [ben])
    }
}
