/// Why: the shortcut is chosen in the pane, also when the current one does not work.
/// What: while `draft` is set, no shortcut of this app is registered, so no key starts or stops
/// anything; the pane takes the keys itself. Only a click ends the editing: a key such as Return
/// could still be down when the target field gets the keyboard back.
/// Test: `ShortcutEditingTests`
extension DictationController {
    public func openPane() {
        isViewOpen = true
        openDetails()
        askForFull()
    }

    func openDetails() {
        isPaneOpen = true
        // Another app may have released the key meanwhile.
        if isShortcutRefused { syncHotKeys() }
    }

    public var canEditShortcut: Bool {
        switch phase {
        case .idle, .recording, .notice, .held: draft == nil
        case .starting, .preparing, .transcribing, .inserting: false
        }
    }

    public func editShortcut() {
        guard canEditShortcut else { return }
        draftProblem = nil
        draft = shortcut
    }

    public func toggleDraftModifier(_ modifier: Shortcut.Modifiers) {
        guard var next = draft else { return }
        next.modifiers.formSymmetricDifference(modifier)
        change(to: next)
    }

    /// A key pressed in the pane. Held modifiers replace the chosen ones; a key alone keeps them.
    public func pressDraftKey(_ keyCode: UInt16, label: String, modifiers: Shortcut.Modifiers) {
        guard let old = draft else { return }
        change(to: Shortcut(keyCode: keyCode, keyLabel: label, modifiers: modifiers.isEmpty ? old.modifiers : modifiers))
    }

    private func change(to next: Shortcut) {
        draft = next
        draftProblem = next.problem
    }

    public func saveDraft() {
        guard let draft, draft.problem == nil else { return }
        if use(draft) {
            self.draft = nil
        } else {
            draftProblem = Self.refusal(of: draft)
        }
    }

    public func cancelDraft() {
        draftProblem = nil
        draft = nil
    }

    /// The key offered in one click when the current one fails or clashes.
    public var suggestion: Shortcut { shortcut == .controlW ? .optionW : .controlW }

    public func useSuggestion() {
        guard canEditShortcut else { return }
        let next = suggestion
        if !use(next) {
            draft = next
            draftProblem = Self.refusal(of: next)
        }
    }

    private static func refusal(of key: Shortcut) -> String {
        "macOS refused \(key.spoken): another app holds it. Choose another one."
    }

    public func keepShortcut() { answerClashNote() }

    private func answerClashNote() {
        showsClashNote = false
        isPaneOpen = false
        ports.store.clashNoteAnswered = true
    }

    /// Registers the key and saves it only when macOS accepted it.
    private func use(_ next: Shortcut) -> Bool {
        guard registerToggle(next) else {
            registered = nil
            return false
        }
        shortcut = next
        registered = next
        isShortcutRefused = false
        ports.store.shortcut = next
        ports.log.note(.shortcutChanged)
        answerClashNote()
        return true
    }

    private func registerToggle(_ key: Shortcut) -> Bool {
        ports.hotKeys.register(.toggle, keyCode: key.keyCode, modifiers: key.modifiers) { [weak self] in self?.pressShortcut() }
    }

    /// Why: which keys belong to the app follows from its state, in one place.
    /// What: the shortcut always except while editing; Esc only while recording, and not while a quit question is there.
    func syncHotKeys() {
        let isEditing = draft != nil
        if isEditing, registered != nil {
            ports.hotKeys.unregister(.toggle)
            registered = nil
        } else if !isEditing, registered != shortcut {
            let accepted = registerToggle(shortcut)
            registered = accepted ? shortcut : nil
            if !accepted, !isShortcutRefused {
                ports.log.note(.shortcutRefused)
                isPaneOpen = true
            }
            isShortcutRefused = !accepted
        }
        let wantsEscape = phase == .recording && !isEditing && shownQuitQuestion == nil
        if wantsEscape, !isEscapeRegistered {
            isEscapeRegistered = ports.hotKeys.register(.cancel, keyCode: Shortcut.escapeKeyCode, modifiers: []) {
                [weak self] in self?.cancel()
            }
        } else if !wantsEscape, isEscapeRegistered {
            ports.hotKeys.unregister(.cancel)
            isEscapeRegistered = false
        }
    }
}
