import Foundation
import Testing
@testable import VoiceMacCore

@MainActor final class VocabularyFileTests {
    private let folder = URL.temporaryDirectory.appending(path: "vocabulary-\(UUID().uuidString)", directoryHint: .isDirectory)
    private var file: URL { folder.appending(path: "Words.json") }
    private var names: [String] {
        ((try? FileManager.default.contentsOfDirectory(atPath: folder.path(percentEncoded: false))) ?? []).sorted()
    }
    deinit { try? FileManager.default.removeItem(at: folder) }

    private func write(_ text: String) throws {
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try Data(text.utf8).write(to: file)
    }

    @Test func theListSurvivesARestart() throws {
        let first = VocabularyModel(VocabularyFile(file))
        #expect(first.words.isEmpty && !first.isDamaged && names.isEmpty)
        first.add()
        first.draft?.spelling = "Müller & Söhne"
        first.draft?.spoken[0].text = "miller and sons"
        first.addLine()
        first.draft?.spoken[1].text = "mueller"
        first.save()
        #expect(first.draft == nil && first.message == nil)
        let second = VocabularyModel(VocabularyFile(file))
        #expect(second.vocabulary == first.vocabulary && second.words.first?.spoken == ["miller and sons", "mueller"])
        #expect(second.vocabulary.applied(to: "Miller and Sons") == "Müller & Söhne")
        let mode = try FileManager.default.attributesOfItem(atPath: file.path(percentEncoded: false))[.posixPermissions] as? Int
        #expect(mode == 0o600)
        second.remove(second.words[0].id)
        #expect(VocabularyModel(VocabularyFile(file)).words.isEmpty)
    }

    @Test(arguments: [
        "", "{\"version\":1,\"wor", "[]", "{\"version\":2,\"words\":[]}",
        // One form for two words, written by another program.
        """
        {"version":1,"words":[{"id":"5E9BD6E6-3B8D-4E4F-9B65-0D7B6A0C1A01","spelling":"A","spoken":["x"]},
        {"id":"5E9BD6E6-3B8D-4E4F-9B65-0D7B6A0C1A02","spelling":"B","spoken":["X"]}]}
        """
    ]) func aDamagedFileIsKeptAndNamed(text: String) throws {
        try write(text)
        let model = VocabularyModel(VocabularyFile(file))
        #expect(model.isDamaged && model.words.isEmpty)
        #expect(model.vocabulary.applied(to: "x cat") == "x cat")
        // Nothing can write over it.
        model.add()
        model.save()
        model.remove(UUID())
        #expect(model.draft == nil)
        #expect(try Data(contentsOf: file) == Data(text.utf8) && names == ["Words.json"])

        try Data("older".utf8).write(to: folder.appending(path: "Words damaged 1.json"))
        model.startNewList()
        #expect(!model.isDamaged && model.message?.contains("Words damaged 2.json") == true)
        #expect(try Data(contentsOf: folder.appending(path: "Words damaged 2.json")) == Data(text.utf8))
        #expect(names == ["Words damaged 1.json", "Words damaged 2.json"])
        #expect(!VocabularyModel(VocabularyFile(file)).isDamaged)
    }
}

@MainActor final class FakeVocabularyStore: VocabularyStore {
    var saved = Vocabulary()
    var isDamaged = false, refusesSave = false
    func load() throws -> Vocabulary {
        if isDamaged { throw FakeError() }
        return saved
    }
    func save(_ vocabulary: Vocabulary) throws {
        if refusesSave { throw FakeError() }
        saved = vocabulary
    }
    func setAside() throws -> String { throw FakeError() }
}

@MainActor struct VocabularyModelTests {
    let store = FakeVocabularyStore()

    @Test func aRefusedWordStaysInTheEditorWithItsReason() throws {
        store.saved = try vocabulary([("Claude", ["cloud"])])
        let model = VocabularyModel(store)
        model.add()
        #expect(model.draft?.isNew == true)
        model.draft?.spelling = "Wolke"
        model.draft?.spoken[0].text = "Cloud"
        model.save()
        #expect(model.message == VocabularyProblem.usedBy("Claude", form: "Cloud").line)
        #expect(model.draft != nil && store.saved.words.count == 1)
        model.draft?.spoken[0].text = "volker"
        #expect(model.message == nil, "it is about the text before")
        model.save()
        #expect(model.draft == nil && model.words.map(\.spelling) == ["Claude", "Wolke"])
        #expect(store.saved == model.vocabulary)
    }

    @Test func aWordIsChangedCancelledAndRemoved() throws {
        store.saved = try vocabulary([("Kat", ["cat", "cad"]), ("Ada", ["ate a"])])
        let model = VocabularyModel(store)
        let id = model.words[1].id
        model.change(id)
        #expect(model.draft?.isNew == false && model.draft?.spoken.map(\.text) == ["cat", "cad"])
        model.draft?.spelling = "Cat"
        model.cancel()
        #expect(model.words[1].spelling == "Kat")
        model.change(id)
        model.removeLine(try #require(model.draft?.spoken.first?.id))
        model.save()
        #expect(model.words[1].spoken == ["cad"] && model.words.count == 2)
        model.change(id)
        model.remove(id)
        #expect(model.words.map(\.spelling) == ["Ada"] && model.draft == nil && store.saved.words.count == 1)
    }

    @Test func whatCannotBeSavedIsSaidAndNotUsed() throws {
        store.saved = try vocabulary([("Ada", ["ate a"])])
        let model = VocabularyModel(store)
        store.refusesSave = true
        model.add()
        model.draft?.spelling = "Kat"
        model.draft?.spoken[0].text = "cat"
        model.save()
        #expect(model.message == VocabularyModel.notSavedLine && model.draft != nil)
        model.remove(model.words[0].id)
        #expect(model.message == VocabularyModel.notSavedLine)
        #expect(model.vocabulary.applied(to: "cat ate a") == "cat Ada")
    }

    @Test func theMenuSaysThatTheListCannotBeRead() {
        #expect(VocabularyModel(store).menuTitle == "Words…")
        store.isDamaged = true
        #expect(VocabularyModel(store).menuTitle == "Words… (list cannot be read)")
    }

    @Test func aDamagedListThatCannotBeMovedStaysLocked() {
        store.isDamaged = true
        let model = VocabularyModel(store)
        model.startNewList()
        #expect(model.isDamaged && model.message != nil)
        model.add()
        #expect(model.draft == nil)
    }
}
