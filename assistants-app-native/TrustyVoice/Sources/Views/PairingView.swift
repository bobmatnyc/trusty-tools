import AVFoundation
import SwiftUI
import VisionKit

/// The state of the link above the tabs, with the one next step. It shows only while a Mac is paired.
struct AssistantBar: View {
    let link: AssistantLink
    /// False while a message below says the same.
    let showsIssue: Bool

    var body: some View {
        if link.phase != .unpaired {
            VStack(alignment: .leading, spacing: 4) {
                ViewThatFits {
                    HStack {
                        state
                        Spacer()
                        action
                    }
                    VStack(alignment: .leading) {
                        state
                        action
                    }
                }
                if showsIssue, let issue = link.issue { Text(issue.localizedDescription).font(.footnote) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal)
            .padding(.vertical, 6)
        }
    }

    private var state: some View { Label(link.title, systemImage: link.symbol).font(.subheadline) }

    @ViewBuilder private var action: some View {
        if link.isAsking {
            Button("Cancel the request", systemImage: "xmark.circle", action: link.cancelTurn).buttonStyle(.bordered)
        } else if link.phase == .locked {
            UnlockButton(link: link)
        }
    }
}

private struct UnlockButton: View {
    let link: AssistantLink
    var body: some View {
        Button("Unlock", systemImage: "lock.open") { Task { await link.unlock() } }.buttonStyle(.bordered)
    }
}

extension AssistantLink {
    var title: String {
        if isAsking { return "The assistant is working" }
        return switch phase {
        case .unpaired: "No Mac paired"
        case .locked: "Mac locked"
        case .working(let step): step
        case .ready: "Connected to your Mac"
        case .revoked: "Access revoked on the Mac"
        }
    }

    var symbol: String {
        switch phase {
        case .unpaired: "desktopcomputer.trianglebadge.exclamationmark"
        case .locked: "lock"
        case .working: "ellipsis.circle"
        case .ready: "desktopcomputer"
        case .revoked: "xmark.shield"
        }
    }
}

/// Why: Trusty Assistants owns the `trustypair` links, so this app takes the code only on its own screen.
/// What: scan or paste the code, wait for approval, unlock, lock and remove the pairing. With Marin also how she reads.
struct PairingView: View {
    let link: AssistantLink
    @Bindable var marin: MarinSetting
    let comparison: MarinComparison
    static let privacyText = "The text of your turns goes to your Mac. The sound of your voice stays on this device. With the Marin voice, your Mac also sends the text of the answers to OpenAI."
    @State private var code = ""
    @State private var isScanning = false
    @State private var cameraDenied = false
    @State private var asksToRemove = false
    @Environment(\.openURL) private var openURL

    var body: some View {
        Form {
            Section {
                Label(link.title, systemImage: link.symbol)
                if let host = link.host { LabeledContent("Address", value: host) }
                if let fingerprint = link.fingerprint {
                    LabeledContent("This device") { Text(fingerprint).monospaced() }
                    Text("Approve on the Mac only if it shows the same characters.").font(.footnote)
                }
                if let issue = link.issue { Label(issue.localizedDescription, systemImage: "exclamationmark.triangle") }
            } footer: {
                Text(Self.privacyText)
            }
            switch link.phase {
            case .unpaired:
                if let offer = link.offer { confirmation(of: offer) } else { codeSection }
            case .locked:
                Section { UnlockButton(link: link) }
                removal
            case .ready:
                Section { Button("Lock", systemImage: "lock", action: link.lock) }
                removal
            case .working: Section { Button("Cancel", role: .cancel, action: link.lock) }
            case .revoked: removal
            }
            Section {
                Toggle("Marin voice", isOn: $marin.isOn)
            } header: { Text("Voice of the answers") } footer: { Text(MarinSetting.text + " A change counts from the next answer on.") }
            if marin.isOn, link.phase != .unpaired { MarinControlsSections(link: link, marin: marin, comparison: comparison) }
        }
        .task(id: canAsk) { if canAsk { link.askVoiceOffer(again: true) } }
        .onChange(of: canAsk) { _, canAsk in if !canAsk { comparison.stop() } }
        .navigationTitle("Your Mac")
        .navigationBarTitleDisplayMode(.inline)
        .onDisappear {
            isScanning = false
            link.dropOffer()
            comparison.stop()
        }
    }

    /// With the user's yes to Marin and an unlocked Mac.
    private var canAsk: Bool { marin.isOn && link.phase == .ready }

    private func confirmation(of offer: PairingOffer) -> some View {
        Section {
            Text("Pair with \(offer.address)?").font(.headline).textSelection(.enabled)
            Button("Pair") { Task { await link.pair(with: offer) } }
            Button("Cancel", role: .cancel, action: link.dropOffer)
        } footer: {
            Text("This address will get the text of your turns. Pair only if it is the address of your Mac and you have just made the code there.")
        }
    }

    @ViewBuilder private var codeSection: some View {
        Section {
            if isScanning {
                CodeScanner { text in
                    isScanning = false
                    link.read(code: text)
                }
                .frame(height: 280)
                .accessibilityLabel("Camera, looking for the pairing code")
                Button("Stop the camera") { isScanning = false }
            } else if DataScannerViewController.isSupported {
                Button("Scan the code", systemImage: "qrcode.viewfinder") { Task { await scan() } }
            }
            if cameraDenied {
                Text("The camera is not allowed for this app.")
                if let settings = URL(string: UIApplication.openSettingsURLString) {
                    Button("Open Settings") { openURL(settings) }
                }
            }
        } header: { Text("Pair with your Mac") } footer: {
            Text("On your Mac, open Paired Devices in Trusty Assistants and tap Pair device. Scan the code here, not with the Camera app: that would open Trusty Assistants.")
        }
        Section("Or paste the code") {
            TextField("trustypair://…", text: $code)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .keyboardType(.URL)
                .privacySensitive()
                .accessibilityLabel("Pairing code")
            Button("Continue") {
                link.read(code: code)
                code = ""
            }
            .disabled(code.isEmpty)
        }
    }

    private var removal: some View {
        Section {
            Button("Remove the pairing", systemImage: "trash", role: .destructive) { asksToRemove = true }
                .confirmationDialog("Remove the pairing?", isPresented: $asksToRemove, titleVisibility: .visible) {
                    Button("Remove", role: .destructive, action: link.unpair)
                } message: {
                    Text("This deletes the key on this device. To delete the device on the Mac too, revoke it in Paired Devices there.")
                }
        }
    }

    private func scan() async {
        cameraDenied = !(await AVCaptureDevice.requestAccess(for: .video))
        isScanning = !cameraDenied
    }
}

/// The camera, until it has read one QR code. It keeps no picture.
private struct CodeScanner: UIViewControllerRepresentable {
    let found: @MainActor (String) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(found: found) }

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let scanner = DataScannerViewController(recognizedDataTypes: [.barcode(symbologies: [.qr])], isHighlightingEnabled: true)
        scanner.delegate = context.coordinator
        return scanner
    }

    func updateUIViewController(_ scanner: DataScannerViewController, context: Context) {
        guard !scanner.isScanning, !context.coordinator.isDone else { return }
        try? scanner.startScanning()
    }

    static func dismantleUIViewController(_ scanner: DataScannerViewController, coordinator: Coordinator) {
        scanner.stopScanning()
    }

    @MainActor final class Coordinator: DataScannerViewControllerDelegate {
        private let found: @MainActor (String) -> Void
        private(set) var isDone = false
        init(found: @escaping @MainActor (String) -> Void) { self.found = found }

        func dataScanner(_ scanner: DataScannerViewController, didAdd items: [RecognizedItem], allItems: [RecognizedItem]) {
            for case .barcode(let code) in items where !isDone {
                guard let text = code.payloadStringValue else { continue }
                isDone = true
                scanner.stopScanning()
                found(text)
            }
        }
    }
}
