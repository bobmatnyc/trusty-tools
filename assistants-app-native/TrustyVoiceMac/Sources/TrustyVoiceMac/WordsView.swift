import Accessibility
import SwiftUI
import VoiceMacCore

/// Why: the recognition writes the user's names and special words wrongly, and they can say how they are written.
/// What: the list of their words with their spoken forms, and an editor for one word. Only in Full, because the pane beside
/// Mini does not take the keyboard. A word is removed in its editor, so that one wrong click removes nothing.
/// Test: physical, checks W1 and W2 of the checks page; its rules in `VocabularyModelTests`.
struct WordsView: View {
    let words: VocabularyModel

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Write a word as you want to see it, and what appears in the text instead of it. Trusty Voice then puts your spelling there. It replaces only what you write here, and only whole words. Texts of opened sound files stay as they are.")
                .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            if words.isDamaged {
                line(VocabularyModel.damagedLine)
                Button("Start a New List") { words.startNewList() }
            }
            if let message = words.message { line(message) }
            if words.draft != nil {
                editor
            } else if !words.isDamaged {
                Button("Add a Word") { words.add() }
                list
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Color(nsColor: .textBackgroundColor))
        .onChange(of: words.message) { _, message in
            if let message { AccessibilityNotification.Announcement(message).post() }
        }
    }

    @ViewBuilder private var list: some View {
        if words.words.isEmpty {
            Text("No words yet.").foregroundStyle(.secondary)
        } else {
            ScrollView { LazyVStack(alignment: .leading, spacing: 10) { ForEach(words.words) { row($0) } } }
        }
    }

    private func row(_ word: VocabularyWord) -> some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: 2) {
                Text(word.spelling).font(.body.weight(.semibold))
                Text(word.spoken.isEmpty ? "Replaces nothing yet: it has no \"sounds like\"."
                                         : "Sounds like: \(word.spoken.joined(separator: "; "))")
                    .font(.callout).foregroundStyle(.secondary)
            }
            .accessibilityElement(children: .combine)
            Spacer()
            Button("Change") { words.change(word.id) }.accessibilityLabel("Change \(word.spelling)")
        }
    }

    private var editor: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                Text("The word").font(.headline)
                TextField("As you want to see it", text: spelling).accessibilityLabel("The word, as you want to see it")
                Text("Sounds like").font(.headline)
                ForEach(words.draft?.spoken ?? []) { spoken in
                    HStack {
                        TextField("What appears instead", text: text(of: spoken))
                            .accessibilityLabel("Sounds like, what appears in the text instead")
                        Button("Remove Line") { words.removeLine(spoken.id) }
                            .accessibilityLabel(spoken.text.isEmpty ? "Remove the empty line" : "Remove the line \(spoken.text)")
                    }
                }
                Button("Add a Line") { words.addLine() }.accessibilityLabel("Add a line for what it sounds like")
                HStack {
                    Button("Save") { words.save() }.buttonStyle(.borderedProminent)
                    Button("Cancel") { words.cancel() }
                    Spacer()
                    if let draft = words.draft, !draft.isNew {
                        Button("Remove This Word", role: .destructive) { words.remove(draft.id) }
                    }
                }
            }
            .textFieldStyle(.roundedBorder)
            .onSubmit { words.save() }
        }
    }

    private var spelling: Binding<String> {
        Binding(get: { words.draft?.spelling ?? "" }, set: { words.draft?.spelling = $0 })
    }

    /// The line can be gone when macOS still ends the typing in its field.
    private func text(of spoken: SpokenLine) -> Binding<String> {
        Binding(get: { spoken.text }, set: { new in
            guard let index = words.draft?.spoken.firstIndex(where: { $0.id == spoken.id }) else { return }
            words.draft?.spoken[index].text = new
        })
    }

    private func line(_ text: String) -> some View {
        Text(text).foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true)
    }
}
