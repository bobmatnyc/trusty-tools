/// Why: how much of the desktop may shine through Mini is a matter of taste.
/// What: the choice of the user, at once in Mini and kept over a restart. Nothing else of the app depends on it.
/// Test: `FaceClearnessTests`
extension DictationController {
    /// In whole percent, so that the number beside the slider is the value.
    public func chooseClearness(_ value: Double) {
        let value = (FaceGlass.allowed(value) * 100).rounded() / 100
        guard value != clearness else { return }
        clearness = value
        ports.store.clearness = value
    }

    /// Nothing is saved then, so a later build can have another default.
    public func resetClearness() {
        clearness = FaceGlass.clearness
        ports.store.clearness = nil
    }

    public var isClearnessDefault: Bool { clearness == FaceGlass.clearness }

    /// Beside the slider, and what VoiceOver says for its value.
    public var clearnessWords: String { "\(Int((clearness * 100).rounded())) percent" }
}
