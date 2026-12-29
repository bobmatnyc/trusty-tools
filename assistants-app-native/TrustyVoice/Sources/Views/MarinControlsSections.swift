import SwiftUI

/// Why: some settings are set exactly and others only asked for, and the user must see which is which.
/// What: the settings of the Marin voice, the comparison and the reset, as sections of the page "Your Mac". A setting that
/// the Mac did not name is off, and a line says why.
/// Test: `eachStateOfTheMacHasItsLine`, `theLabelsAreExact`; the look and VoiceOver need a device.
struct MarinControlsSections: View {
    static let exactly = "Set exactly", asked = "Asked of Marin, not certain"
    static let paceText = "Faster or slower playback of the finished sound. It does not change how Marin composes a sentence."

    let link: AssistantLink
    @Bindable var marin: MarinSetting
    let comparison: MarinComparison

    private var offer: MarinOffer? {
        guard link.phase == .ready, case .known(let offer) = link.voiceOffer else { return nil }
        return offer
    }
    private var isIdle: Bool { comparison.step == .idle }
    /// What the Mac would get now.
    private var sent: MarinControls { offer.map(marin.controls.limited) ?? .today }

    /// Why the settings are off. Nil when the Mac has named what it knows.
    static func line(isUnlocked: Bool, offer: VoiceOffer) -> String? {
        guard isUnlocked else { return "Unlock your Mac to change the voice settings." }
        return switch offer {
        case .unknown: "Asking your Mac which settings it knows."
        case .tooOld: "Your Mac's voice service is too old for these settings. Marin speaks as before."
        case .silent: "Your Mac did not say which settings it knows. Marin speaks as before."
        case .known: nil
        }
    }

    var body: some View {
        Section {
            if let line = Self.line(isUnlocked: link.phase == .ready, offer: link.voiceOffer) {
                Label(line, systemImage: "info.circle")
            }
            pace
            pause
        } header: { Text(Self.exactly) } footer: {
            Text("Pace: \(Self.paceText)\nExtra pause: silence that your Mac adds between sentences.")
        }
        Section {
            Picker("Tone", selection: $marin.controls.tone) {
                ForEach(tones, id: \.self) { Text($0.title).tag($0) }
            }
            .disabled(offer?.tones.isEmpty ?? true || !isIdle)
            .accessibilityHint("Marin is asked for it and may not follow")
            if offer?.tones.isEmpty == true { notOffered }
        } header: { Text(Self.asked) } footer: {
            Text("Your Mac asks Marin for this tone. She may not follow it.")
        }
        compare
    }

    /// All while the control is off, so that the saved one shows.
    private var tones: [MarinControls.Tone] {
        MarinControls.Tone.allCases.filter { tone in
            tone == .today || tone == marin.controls.tone || offer?.tones.contains(tone) ?? true
        }
    }

    private var pace: some View {
        VStack(alignment: .leading) {
            Stepper(value: $marin.controls.pace, in: offer?.pace ?? MarinControls.paces, step: MarinControls.paceStep) {
                value("Pace", "\(marin.controls.pace) %")
            }
            .disabled(offer?.pace == nil || !isIdle)
            .accessibilityLabel("Pace")
            .accessibilityValue("\(marin.controls.pace) percent")
            .accessibilityHint("Faster or slower playback of the finished sound")
            if let offer, offer.pace == nil { notOffered }
        }
    }

    private var pause: some View {
        VStack(alignment: .leading) {
            Stepper(value: $marin.controls.pauseMs, in: offer?.pauseMs ?? MarinControls.pauses, step: MarinControls.pauseStep) {
                value("Extra pause", "\(marin.controls.pauseMs) ms")
            }
            .disabled(offer?.pauseMs == nil || !isIdle)
            .accessibilityLabel("Extra pause between sentences")
            .accessibilityValue("\(marin.controls.pauseMs) milliseconds")
            if let offer, offer.pauseMs == nil { notOffered }
        }
    }

    /// One above the other, so that large text has room beside the two buttons.
    private func value(_ title: String, _ value: String) -> some View {
        VStack(alignment: .leading) {
            Text(title)
            Text(value).foregroundStyle(.secondary)
        }
    }

    private var notOffered: some View { Text("Your Mac does not offer this setting.").font(.footnote) }

    private var compare: some View {
        Section {
            if isIdle {
                Button("Compare", systemImage: "play") { comparison.start(sent) }
                    .disabled(sent == .today || !comparison.isAllowed())
                    .accessibilityHint("Plays one phrase as today, then the same phrase with your settings")
            } else {
                Text(status)
                Button("Stop the comparison", systemImage: "stop.fill", action: comparison.stop)
            }
            if let problem = comparison.problem { Label(problem, systemImage: "exclamationmark.triangle") }
            Button("Reset all to today", systemImage: "arrow.counterclockwise") { marin.controls = .today }
                .disabled(marin.controls == .today || !isIdle)
        } footer: {
            Text("Compare plays one fixed phrase twice: as today, then with your settings. It is no turn for your assistant and does not open the microphone. Stop listening before you compare.")
        }
    }

    private var status: String {
        switch comparison.step {
        case .idle: ""
        case .loading: "Getting both sounds from your Mac."
        case .playing(let part): "Playing: \(part.title)"
        }
    }
}
