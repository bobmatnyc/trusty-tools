import FileTranscript
import NamedVoices
import SwiftUI

/// Why: every question about a voice stands where the voice is, in plain words.
/// What: below the first turn of a speaker the suggestion, or for a named speaker the box "Remember for future
/// meetings"; the list of remembered voices; and the questions before a voice is stored or deleted.
/// Test: by hand on a Mac; the rules in `MeetingVoicesTests`.
struct SpeakerVoiceRow: View {
    let voices: MeetingVoices
    let turn: SpokenTurn

    var body: some View {
        // Speaker 0 is the user.
        if let speaker = turn.speaker, speaker > 0 {
            if let name = voices.suggestion(for: speaker) {
                HStack(spacing: 8) {
                    Text("Sounds like \(name)?")
                    Button("Yes, \(name)") { voices.accept(speaker) }
                    Button("No") { voices.refuse(speaker) }
                }
                .controlSize(.small)
            } else if turn.name != nil {
                remember(speaker)
            }
        }
    }

    @ViewBuilder private func remember(_ speaker: Int) -> some View {
        if let date = voices.rememberedDate(of: speaker) {
            Text("Voice remembered, \(date.formatted(date: .abbreviated, time: .omitted))").foregroundStyle(.secondary)
        } else {
            // The box stays empty; a tick only asks.
            Toggle("Remember for future meetings", isOn: Binding(get: { false }, set: { if $0 { voices.askToRemember(speaker) } }))
                .toggleStyle(.checkbox)
                .disabled(!voices.canRemember(speaker) || voices.isBusy)
            if !voices.canRemember(speaker) {
                Text("Too little speech to remember this voice. It needs 1 minute.").foregroundStyle(.secondary)
            }
        }
    }
}

struct RememberedVoicesView: View {
    let voices: MeetingVoices
    let people: [StoredVoice]
    private enum Deletion: Equatable { case person(String), all }
    @State private var deletion: Deletion?

    // Without it the private state would make the initializer private.
    init(voices: MeetingVoices, people: [StoredVoice]) {
        self.voices = voices
        self.people = people
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Button("Done") { voices.hideList() }
            if let message = voices.message { Text(message).foregroundStyle(.orange) }
            if people.isEmpty, voices.message == nil { Text("No voice is remembered.") }
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 10) {
                    ForEach(people, id: \.name) { row($0) }
                }
            }
            if voices.hasVoices { Button("Delete All Voices…", role: .destructive) { deletion = .all } }
        }
        .confirmationDialog(title, isPresented: Binding(get: { deletion != nil }, set: { if !$0 { deletion = nil } }),
                            presenting: deletion) { what in
            switch what {
            case .person(let name): Button("Delete", role: .destructive) { voices.delete(name) }
            case .all: Button("Delete All", role: .destructive) { voices.deleteAll() }
            }
            Button("Keep", role: .cancel) {}
        } message: { what in
            switch what {
            case .person(let name): Text(whatDeletingRemoves(name))
            case .all: Text(whatDeletingRemoves(nil))
            }
        }
    }

    private var title: String {
        if case .person(let name)? = deletion { "Delete \(name)?" } else { "Delete all voices?" }
    }

    private func row(_ person: StoredVoice) -> some View {
        HStack {
            VStack(alignment: .leading) {
                Text(person.name)
                Text("Confirmed " + person.dates.map { $0.formatted(date: .abbreviated, time: .omitted) }.joined(separator: ", "))
                    .font(.callout).foregroundStyle(.secondary)
                if person.numbers == nil {
                    Text("Ask again: the speaker model changed").font(.callout).foregroundStyle(.orange)
                }
            }
            Spacer()
            Button("Delete This Person…", role: .destructive) { deletion = .person(person.name) }
        }
    }
}

@MainActor extension View {
    /// The question before a voice is stored. It is asked each time, also when one is replaced.
    func asksBeforeAVoiceIsStored(_ voices: MeetingVoices) -> some View {
        let name = voices.question?.name ?? ""
        let replaces = voices.question?.replaces == true
        return confirmationDialog(replaces ? "Replace \(name)\u{2019}s voice?" : "Remember \(name)\u{2019}s voice?",
                                  isPresented: Binding(get: { voices.question != nil }, set: { if !$0 { voices.question = nil } }),
                                  presenting: voices.question) { asked in
            Button("\(asked.name) Said Yes: \(asked.replaces ? "Replace" : "Remember")") { Task { await voices.remember(asked) } }
            Button("Cancel", role: .cancel) {}
        } message: { asked in
            Text(consent(asked))
        }
    }
}

/// What the user confirms. It is shown before each storing.
/// Test: `theQuestionSaysWhenVoicesAreCompared`
func consent(_ asked: MeetingVoices.Question) -> String {
    let name = asked.name
    var text = asked.replaces ? "A voice for \(name) is already saved. Replace it? For another person, use another name. " : ""
    text += "Do this only after you asked \(name) and \(name) said yes. "
    text += "Numbers made from \(name)\u{2019}s voice are saved on this Mac, encrypted, with the name and today\u{2019}s date. "
    text += "They are not sent anywhere or backed up. You can delete them at any time. "
    text += "Once a voice is remembered, the app compares the voices in each meeting text with the remembered voices by itself. "
    text += "It asks you before it uses a name."
    return text
}

/// What the user reads before a remembered voice is deleted; nil for all of them.
/// Test: `theQuestionBeforeADeleteSaysThatNamesStay`
func whatDeletingRemoves(_ name: String?) -> String {
    let kept = " A text goes when you delete its recording. Text that you copied stays."
    guard let name else {
        return "All remembered voices are removed, with their names and dates. The names stay in your meeting texts, also in older "
            + "ones." + kept
    }
    return "\(name)\u{2019}s voice numbers and dates are removed, and \(name) leaves this list. The name \(name) stays in your "
        + "meeting texts, also in older ones." + kept
}
