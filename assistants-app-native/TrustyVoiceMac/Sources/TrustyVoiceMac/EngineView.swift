import SwiftUI
import VoiceMacCore

/// Why: the user compares engines, and decides themselves about a large download.
/// What: the engine as segments, which open no menu, and below it only what the chosen engine needs now.
/// Test: physical, checks 18 to 24 of the checks page; its rules in `EngineTests`.
struct EngineView: View {
    let app: DictationController

    var body: some View {
        Picker("Engine", selection: Binding(get: { app.engine }, set: { app.chooseEngine($0) })) {
            ForEach(EngineID.allCases, id: \.self) { Text($0.name).tag($0) }
        }
        .pickerStyle(.segmented)
        .disabled(!app.canChooseEngine)
        // The pane is never the active window, so each click on it is a first click.
        .allowsWindowActivationEvents()
        .help(app.engineLockLine ?? "Speech engine")
        if let reason = app.engineLockLine { line(reason).foregroundStyle(.secondary) }
        if let download = app.download {
            ProgressView(value: download.fraction) {
                Text("Downloading the model for \(download.engine.name), \(Int(download.fraction * 100)) %").font(.callout)
            }
            Button("Cancel Download") { app.cancelDownload() }
        }
        if app.isPreparing {
            HStack {
                ProgressView().controlSize(.small)
                line("Preparing \(app.engine.name). The first time can take minutes.")
            }
        }
        if let problem = app.engineProblem { line(problem.line).foregroundStyle(.orange) }
        if app.download == nil, let offer = app.model?.offer(for: app.engine) {
            line(offer.line)
            Button(offer.button) { app.downloadModel() }
        }
        if let bytes = app.removableBytes {
            Button("Remove the \(app.engine.name) model, frees \(megabytes(bytes))") { app.removeModel() }
                .buttonStyle(.link)
                .font(.callout)
        }
    }

    private func line(_ text: String) -> some View {
        Text(text).font(.callout).fixedSize(horizontal: false, vertical: true)
    }
}
