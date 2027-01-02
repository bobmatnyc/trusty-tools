import CryptoKit
import Foundation
import NamedVoices
import Testing
@testable import FileTranscript
@testable import MeetingTester

/// Speaker 1 is "Anna" by her made-up numbers, speaker 2 is "Ben".
@MainActor struct MeetingVoicesTests {
    private let anna = person("Anna", [1, 0, 0]), ben = person("Ben", [0, 1, 0])

    @Test func withNoStoredVoiceNothingIsComparedAndNoKeyIsAsked() async throws {
        let rig = try await VoiceRig()
        #expect(rig.labels == ["Speaker 1", "Speaker 2", "Speaker 3"])
        rig.name(1, "Anna")
        let before = rig.keys.touched
        #expect(rig.voices.dueText == nil)
        await rig.voices.compareIfDue()
        #expect(rig.embedder.calls.isEmpty && rig.voices.message == nil && rig.keys.touched == before)
        #expect(!rig.voices.hasVoices && !rig.store.hasVoices && rig.keys.keys.isEmpty)
    }

    /// With a second voice the app compares already, so "from then on" would be wrong.
    @Test func theQuestionSaysWhenVoicesAreCompared() async throws {
        let rig = try await VoiceRig()
        rig.name(1, "Anna")
        rig.voices.askToRemember(1)
        let text = consent(try #require(rig.voices.question))
        #expect(text.contains("Once a voice is remembered, the app compares the voices in each meeting text"))
        #expect(!text.contains("From then on"))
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

    @Test func aReadyTextIsComparedByItselfAndNamesNothing() async throws {
        let rig = try await VoiceRig(stored: [anna, ben])
        #expect(rig.voices.dueText != nil)
        await rig.voices.compareIfDue()
        #expect(rig.voices.suggestion(for: 1) == "Anna" && rig.voices.suggestion(for: 2) == "Ben")
        #expect(rig.voices.suggestion(for: 3) == nil)
        #expect(rig.labels == ["Speaker 1", "Speaker 2", "Speaker 3"])
        #expect(rig.transcript?.copyText.contains("Anna") == false)
    }

    @Test func yesNamesThisTextAndStoresNothing() async throws {
        let rig = try await VoiceRig(stored: [anna])
        await rig.voices.compareIfDue()
        #expect(rig.voices.suggestion(for: 1) == "Anna")
        let before = try Data(contentsOf: rig.store.directory.appending(path: "voices.sealed"))
        rig.voices.accept(1)
        #expect(rig.labels == ["Anna", "Speaker 2", "Speaker 3"])
        #expect(rig.voices.suggestion(for: 1) == nil)
        #expect(try Data(contentsOf: rig.store.directory.appending(path: "voices.sealed")) == before)
    }

    @Test func noTakesTheQuestionAway() async throws {
        let rig = try await VoiceRig(stored: [anna])
        await rig.voices.compareIfDue()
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
        await rig.voices.compareIfDue()
        #expect(rig.voices.suggestion(for: 3) == nil)
        #expect(rig.embedder.calls.flatMap { $0 }.allSatisfy { $0.lowerBound < 155 })
    }

    @Test func numbersOfAnotherModelAreNotComparedAndAreDeleted() async throws {
        let rig = try await VoiceRig(stored: [person("Anna", [1, 0, 0], mark: "old")])
        await rig.voices.compareIfDue()
        #expect(rig.voices.suggestion(for: 1) == nil && rig.embedder.calls.isEmpty)
        #expect(rig.saved.map(\.name) == ["Anna"] && rig.saved.first?.numbers == nil)
        #expect(rig.saved.first?.dates.count == 1)
        #expect(rig.voices.message == nil)
    }

    @Test func deletingAPersonRemovesTheVoiceAndKeepsTheLabels() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.name(1, "Anna")
        await rig.remember(1)
        rig.name(2, "anna")
        rig.voices.delete("Anna")
        #expect(rig.saved == [ben])
        #expect(rig.labels == ["Anna", "anna", "Speaker 3"])
        #expect(rig.voices.rememberedDate(of: 1) == nil)
    }

    @Test func deleteAllRemovesFileAndKeyAndKeepsTheLabels() async throws {
        let rig = try await VoiceRig(stored: [anna, ben])
        await rig.voices.compareIfDue()
        rig.voices.accept(1)
        rig.voices.deleteAll()
        #expect(!rig.store.hasVoices && rig.keys.keys.isEmpty && !rig.voices.hasVoices)
        #expect(rig.labels == ["Anna", "Speaker 2", "Speaker 3"])
        #expect(rig.voices.suggestion(for: 2) == nil)
    }

    @Test func theQuestionBeforeADeleteSaysThatNamesStay() {
        #expect(whatDeletingRemoves("Quill").contains("The name Quill stays in your meeting texts, also in older ones."))
        #expect(whatDeletingRemoves(nil).contains("The names stay in your meeting texts, also in older ones."))
    }

    @Test func anUnreadableFileIsNotOverwritten() async throws {
        let rig = try await VoiceRig(stored: [ben])
        let file = rig.store.directory.appending(path: "voices.sealed")
        let before = try Data(contentsOf: file)
        rig.name(1, "Anna")
        rig.keys.refuses = true
        rig.voices.askToRemember(1)
        #expect(rig.voices.question == nil && rig.voices.message == MeetingVoices.unreadable)
        await rig.voices.compareIfDue()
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

    @Test func eachTextIsComparedOnceAndANewOneAgain() async throws {
        let rig = try await VoiceRig(stored: [anna])
        await rig.voices.compareIfDue()
        rig.voices.refuse(1)
        #expect(rig.voices.dueText == nil)
        await rig.voices.compareIfDue()
        #expect(rig.voices.suggestion(for: 1) == nil && rig.embedder.calls.count == 1)
        await rig.open()
        await rig.voices.compareIfDue()
        #expect(rig.voices.suggestion(for: 1) == "Anna")
    }

    @Test func aTextOpenedWhileAVoiceIsRememberedWaitsAndIsComparedAfter() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.name(1, "Anna")
        rig.embedder.during = {
            rig.startOpening()
            #expect(rig.voices.dueText == nil && rig.voices.isBusy)
        }
        await rig.remember(1)
        await rig.waitForText()
        #expect(rig.voices.dueText != nil)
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
        await rig.voices.compareIfDue()
        #expect(rig.voices.suggestion(for: 1) == "Anna")
        await rig.open()
        #expect(rig.voices.suggestion(for: 1) == nil)
    }

    @Test func aFailedFirstRememberIsSaidWithNoVoiceStored() async throws {
        let rig = try await VoiceRig()
        rig.name(1, "Anna")
        rig.keys.refuses = true
        await rig.remember(1)
        #expect(rig.voices.textLines == MeetingVoices.TextLines(offersList: false, message: MeetingVoices.notSaved))
    }

    @Test func withoutAModelMarkRememberSaysIt() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.name(1, "Anna")
        rig.embedder.mark = nil
        await rig.remember(1)
        #expect(rig.voices.message == MeetingVoices.noModel && rig.saved == [ben])
    }

    @Test func withoutAModelMarkComparingSaysItForThatText() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.embedder.mark = nil
        await rig.voices.compareIfDue()
        #expect(rig.voices.message == MeetingVoices.noModel && rig.embedder.calls.isEmpty)
        await rig.open()
        #expect(rig.voices.message == nil)
    }

    @Test func aFailureOfTheModelIsNotBlamedOnTheStore() async throws {
        let rig = try await VoiceRig()
        rig.name(1, "Anna")
        rig.embedder.fails = true
        await rig.remember(1)
        #expect(rig.voices.message == MeetingVoices.notMade && !rig.store.hasVoices)
    }

    @Test func aMissingSuggestionSaysNothing() async throws {
        let rig = try await VoiceRig(stored: [person("Dana", [0.5, 0.5, 0.5])])
        await rig.voices.compareIfDue()
        #expect(rig.embedder.calls.count == 1 && rig.voices.message == nil)
        #expect(rig.voices.suggestion(for: 1) == nil)
    }

    @Test func anErrorThatComesAfterAnotherTextOpenedIsNotSaidThere() async throws {
        let rig = try await VoiceRig(stored: [anna])
        rig.embedder.fails = true
        rig.embedder.during = { rig.startOpening() }
        await rig.voices.compareIfDue()
        #expect(rig.embedder.calls.count == 1 && rig.voices.message == nil)
    }

    @Test func aFailureOfRememberIsSeenAlthoughAnotherTextOpened() async throws {
        let rig = try await VoiceRig()
        rig.name(1, "Anna")
        rig.keys.refuses = true
        rig.embedder.during = { rig.startOpening() }
        await rig.remember(1)
        // And the text of that recording is made.
        await rig.open()
        #expect(rig.voices.message == MeetingVoices.notSaved)
    }

    @Test func afterDeleteAllTheStartAsksNoKey() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.voices.deleteAll()
        let before = rig.keys.touched
        _ = MeetingVoices(text: rig.text, store: rig.store, embedder: rig.embedder)
        #expect(rig.keys.touched == before)
    }

    @Test func theStartOfTheTesterRemovesALeftKey() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.keys.keys["left"] = SymmetricKey(size: .bits256)
        _ = MeetingVoices(text: rig.text, store: rig.store, embedder: rig.embedder)
        #expect(rig.keys.keys.count == 1 && rig.saved == [ben])
    }

    @Test func anOlderFailureOfRememberDoesNotHideAnUnreadableStore() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.name(1, "Anna")
        rig.embedder.fails = true
        await rig.remember(1)
        #expect(rig.voices.message != nil)
        rig.keys.refuses = true
        rig.voices.showList()
        #expect(rig.voices.message == MeetingVoices.unreadable)
    }

    @Test func anOlderFailureOfRememberDoesNotHideAFailedDelete() async throws {
        let rig = try await VoiceRig(stored: [ben])
        rig.name(1, "Anna")
        rig.embedder.fails = true
        await rig.remember(1)
        #expect(rig.voices.message != nil)
        rig.keys.refuses = true
        rig.voices.delete("Ben")
        #expect(rig.voices.message == MeetingVoices.notDeleted)
    }

    @Test func theTextOfTheFirstRememberedVoiceIsNotCompared() async throws {
        let rig = try await VoiceRig()
        rig.name(1, "Anna")
        await rig.remember(1)
        #expect(rig.voices.hasVoices && rig.voices.dueText == nil)
        await rig.open()
        #expect(rig.voices.dueText != nil)
    }

    @Test func afterAFailedOpeningNoTextIsComparedUntilTheUserOpens() async throws {
        let rig = try await VoiceRig(stored: [anna])
        rig.keys.refuses = true
        await rig.voices.compareIfDue()
        #expect(rig.voices.message == MeetingVoices.unreadable)
        await rig.open()
        let before = rig.keys.touched
        #expect(rig.voices.dueText == nil)
        await rig.voices.compareIfDue()
        #expect(rig.keys.touched == before && rig.voices.message == nil)
        rig.keys.refuses = false
        rig.voices.showList()
        #expect(rig.voices.dueText != nil)
        await rig.voices.compareIfDue()
        #expect(rig.voices.suggestion(for: 1) == "Anna")
    }
}
