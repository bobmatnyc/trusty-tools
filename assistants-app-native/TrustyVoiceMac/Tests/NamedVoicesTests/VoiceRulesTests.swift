import Testing
@testable import NamedVoices

/// All numbers here are made up. No sound and no voice of a person is used.
struct VoiceRulesTests {
    @Test func aVoiceIsSuggestedFromTheLimitOn() {
        #expect(VoiceRules.suggestions(for: [1: ["Anna": 0.69]]).isEmpty)
        #expect(VoiceRules.suggestions(for: [1: ["Anna": 0.70]]) == [1: "Anna"])
    }

    @Test func aSecondPersonCloseToTheBestGivesNoQuestion() {
        #expect(VoiceRules.suggestions(for: [1: ["Anna": 0.86, "Ben": 0.72]]).isEmpty)
        #expect(VoiceRules.suggestions(for: [1: ["Anna": 0.86, "Ben": 0.70]]) == [1: "Anna"])
    }

    @Test func twoSpeakersOfOnePersonGiveNoQuestion() {
        let found = VoiceRules.suggestions(for: [1: ["Anna": 0.9], 2: ["Anna": 0.8], 3: ["Ben": 0.9]])
        #expect(found == [3: "Ben"])
    }

    @Test func aNameThatASpeakerAlreadyHasIsNotSuggested() {
        #expect(VoiceRules.suggestions(for: [2: ["Anna": 0.9]], taken: ["anna"]).isEmpty)
    }

    @Test func similarityIsTheAngleBetweenTwoLists() {
        #expect(VoiceRules.similarity([1, 0], [2, 0]) == 1)
        #expect(VoiceRules.similarity([1, 0], [0, 3]) == 0)
        #expect(VoiceRules.similarity([1, 0], [1, 0, 0]) == nil)
        #expect(VoiceRules.similarity([0, 0], [1, 0]) == nil)
    }

    @Test func aMinuteOfOwnSpeechIsNeeded() {
        #expect(!VoiceRules.hasEnoughSpeech([0...30, 40...69]))
        #expect(VoiceRules.hasEnoughSpeech([0...30, 40...70]))
        #expect(!VoiceRules.hasEnoughSpeech((0..<100).map { Double($0)...(Double($0) + 0.9) }), "pieces under a second do not count")
    }

    @Test func theFirstMinuteIsCutIntoPiecesOfUpToTenSeconds() {
        let pieces = VoiceRules.pieces(of: [0...25, 30...30.5, 40...100])
        #expect(pieces == [0...10, 10...20, 20...25, 40...50, 50...60, 60...70, 70...75])
    }

    @Test func eachPieceCountsByItsSeconds() {
        #expect(VoiceRules.mean([[2, 0], [0, 5]], of: [0...3, 3...4]) == [3, 1])
        #expect(VoiceRules.mean([[0, 0]], of: [0...3]) == nil)
    }
}
