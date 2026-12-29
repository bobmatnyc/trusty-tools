import SwiftUI

/// Why: the user must see which engine makes the text, and only the user may start the large download (#14631).
/// What: the engine row, the reason when it is Apple's, and the download. Empty in a build without a model.
/// Test: `DictationSettingsTests`.
struct DictationSettings: View {
    var model: (any SpeechModel)? = SpeechModels.builtIn

    /// The one step that the state of the model allows.
    enum Step: Equatable {
        case download(String), prepare(String), cancel(part: Double, String), wait, nothing

        init(_ state: SpeechModelState, bytes: Int64) {
            let size = bytes.formatted(.byteCount(style: .file))
            self = switch state {
            case .notDownloaded: .download("Download (\(size))")
            case .damaged: .download("Download again (\(size))")
            case .failed(_, downloaded: false): .download("Try again (\(size))")
            case .failed(_, downloaded: true): .prepare("Try again")
            case .downloading(let part): .cancel(part: min(1, max(0, part)), "\(DictationEngine.percent(part)) of \(size)")
            case .preparing: .wait
            case .unknown, .released, .ready: .nothing
            }
        }
    }

    var body: some View {
        if let model {
            let engine = DictationEngine.choose(for: model)
            Section {
                LabeledContent("Dictation", value: engine.settingsValue)
                LabeledContent("Hands-free conversation", value: DictationEngine.appleName)
                if let reason = engine.reason { Text(reason).font(.callout).foregroundStyle(Foundry.secondary) }
                switch Step(model.state, bytes: model.downloadBytes) {
                case .download(let title):
                    Button(title) { model.download() }
                case .prepare(let title):
                    Button(title) { model.prepare() }
                case .cancel(let part, let progress):
                    ProgressView(value: part) { Text("Downloading \(model.name)") } currentValueLabel: { Text(progress) }
                    Button("Cancel download") { model.cancelDownload() }
                case .wait:
                    ProgressView("Preparing \(model.name)…")
                case .nothing:
                    EmptyView()
                }
                Text(model.about).font(.callout).foregroundStyle(Foundry.secondary)
            } header: { SettingHeader(title: "Speech recognition", scope: .thisMac) }
        }
    }
}
