import LocalSpeech

/// Why: the user reads one plain line about what happened and what they can do.
/// Test: `everyReasonSaysWhereTheTextIs`
extension Reason {
    /// The first thing the user reads in the notice.
    public var title: String {
        switch self {
        case .unconfirmed: "Your text may not have arrived"
        case .tooQuiet: "Too quiet"
        default: "Your text was not inserted"
        }
    }

    public var line: String {
        switch self {
        case .accessibilityMissing: "Not inserted: Accessibility is off for Trusty Voice. You can copy the text."
        case .noField: "Not inserted: no text field was found. You can copy the text."
        case .focusMoved: "Not inserted: you moved to another field or app. You can copy the text."
        case .secureField: "Not inserted: this is a password field, or an app protects the keyboard. You can copy the text."
        case .clipboardUnreadable: "Not inserted: your clipboard could not be saved first, or it just changed. You can copy the text."
        case .pasteFailed: "Not inserted: macOS did not accept the paste key. You can copy the text."
        case .unconfirmed: "The text was sent, but the app did not confirm it. Look at the field first; you can copy the text."
        case .stoppedEarly: "Not inserted: recording ended early, for example because the Mac slept or was locked. The text may be incomplete. You can copy it."
        case .uncertain: "Not inserted: some words were very quiet or unclear. Check the text. You can copy it."
        case .tooQuiet: "Not inserted: the sound was very quiet. Check the text. You can copy it."
        case .noPause: "Not inserted: there was no silent pause for more than 30 seconds, so words may be missing. Check the text. You can copy it."
        case .tooLong: "Not inserted: the recording reached the limit of \(ModelTranscriber.maximumMinutes) minutes and ended. This is the text up to there. You can copy it."
        }
    }
}

/// Why: Mini has room for two short lines.
/// What: the same as `title` and `line`, in the words that fit there. The first line says what happened, the second what the
/// user can do.
/// Test: `HeldFaceTests`
extension Reason {
    var faceTitle: String {
        switch self {
        case .unconfirmed: "May have arrived"
        case .tooQuiet: "Too quiet"
        default: "Not inserted"
        }
    }

    var faceLine: String {
        switch self {
        case .accessibilityMissing: "Accessibility is off."
        case .noField: "No text field found."
        case .focusMoved: "You moved to another place."
        case .secureField: "It may be a password field."
        case .clipboardUnreadable: "Your clipboard was not ready."
        case .pasteFailed: "macOS refused the paste key."
        case .unconfirmed: "Look at the field first."
        case .stoppedEarly: "The recording ended early."
        case .tooLong: "It ended after \(ModelTranscriber.maximumMinutes) minutes."
        case .uncertain: "Some words were unclear."
        case .tooQuiet: "The sound was very quiet."
        case .noPause: "Words may be missing."
        }
    }

    /// While Insert is there.
    var faceStep: String {
        switch self {
        case .accessibilityMissing: "Allow it in Settings, or Copy."
        case .noField: "Click one, then Insert."
        case .stoppedEarly, .tooLong, .uncertain, .tooQuiet, .noPause: "Check the text, then Insert."
        case .focusMoved, .secureField, .clipboardUnreadable, .pasteFailed, .unconfirmed: "Click your field, then Insert."
        }
    }
}

extension MissingInsert {
    /// In Mini, in the place of the step.
    var faceLine: String {
        switch self {
        case .hidden: "No Insert: the text is hidden."
        case .mayHaveArrived: "No Insert: it may be there."
        case .shortcutIsEdited: "Insert waits for the shortcut."
        }
    }

    /// For VoiceOver.
    public var spoken: String {
        switch self {
        case .hidden: "There is no Insert, because the text is hidden."
        case .mayHaveArrived: "There is no Insert, because the text may have arrived already."
        case .shortcutIsEdited: "There is no Insert while the shortcut is edited."
        }
    }
}

extension Notice {
    /// `shortcut` starts a recording.
    public func line(shortcut: String) -> String {
        switch self {
        case .microphoneMissing: "Trusty Voice may not use the microphone."
        case .microphoneReady: "The microphone is allowed. Click your text field, then press \(shortcut)."
        case .microphoneFailed: "The microphone did not start. Check the input in Sound settings."
        case .languageUnsupported: "This speech engine does not support the language of your Mac. You can choose another engine below."
        case .modelReady: "The speech model is ready. Click your text field, then press \(shortcut)."
        case .notReady: "Nothing was recorded: the speech engine is not ready. See below."
        case .recognitionFailed: "Speech recognition failed. Nothing was inserted. Dictate again, or choose another engine below."
        case .nothingHeard: "No words were heard. Nothing was inserted."
        case .quitWaited: "Your text was inserted first, so Trusty Voice did not quit. You can quit now."
        }
    }
}

extension EngineProblem {
    /// Nothing changes the engine by itself, so each line says what the user can do.
    public var line: String {
        let name = engine.name
        return switch kind {
        case .downloadFailed: "The model for \(name) was not downloaded. Check the network and the free space, then download again."
        case .damaged: "The model files for \(name) were damaged and are not used. Download them again."
        case .prepareFailed: "\(name) could not be prepared. Press the shortcut to try again, or remove the model and download it again, or choose another engine."
        case .wrongFileList: "\(name) cannot run in this version of Trusty Voice: its list of model files is wrong. Choose another engine."
        case .removeFailed: "The model files for \(name) could not be removed. Quit Trusty Voice, open it and try again."
        }
    }
}

extension SpeechModel {
    /// Why the user should click Download, or nil when there is nothing to download.
    public func offer(for engine: EngineID) -> (line: String, button: String)? {
        guard case .needsDownload(let bytes) = self else { return nil }
        guard let bytes else {
            return ("\(engine.name) needs its speech model for your language. macOS downloads it and does not tell the size.",
                    "Download")
        }
        let languages = engine == .whisper ? "for \(WhisperModel.languages.count) languages; it writes the one of your Mac"
            : ParakeetModel.current.languages
        return ("\(engine.name) needs a model, \(languages). It comes from huggingface.co, once. "
                    + "Your speech stays on this Mac.", "Download \(megabytes(bytes))")
    }
}

public func megabytes(_ bytes: Int64) -> String { "\((bytes + 500_000) / 1_000_000) MB" }

extension Shortcut {
    /// macOS lets two apps register the same key and tells neither, so the app cannot see the clash.
    public var clashNote: String {
        "Superwhisper may react to \(spoken) too, or stop getting it. macOS does not tell apps about such a clash."
    }
}
