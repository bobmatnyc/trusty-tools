import SwiftUI
import CoreImage.CIFilterBuiltins

struct MobileDevice: Decodable, Identifiable, Sendable {
    let id: String
    let fingerprint: String
    let workspace: Bool?
    /// #14438: the assistants whose knowledge it may read. An older gateway does not send it; its one switch for all is not shown.
    let okg_assistants: [String]?

    struct Access: Equatable, Identifiable {
        let name: String
        let operation: String
        var assistant: String?
        let on: Bool
        var note: String?
        var id: String { operation + "/" + (assistant ?? "") }
    }

    /// #14438: an older gateway may still have its one switch for all on, and it can't be turned off from here.
    var warning: String? {
        okg_assistants == nil ? "The mobile gateway on this Mac needs an update. Until then, this device may be able to read what every assistant knows." : nil
    }

    /// The switches of this device: only what the gateway sends. A name that is on is shown also when no assistant has it any more.
    func access(_ assistants: [String]) -> [Access] {
        let files = workspace.map { Access(name: "Read and edit workspace files", operation: "workspace", on: $0) }
        guard let okg_assistants else { return [files].compactMap(\.self) }
        let names = assistants.filter(ChatAPI.offersOKG)
        return [files].compactMap(\.self) + (names + okg_assistants.filter { !names.contains($0) }).map {
            // #14438: the switch belongs to the name. An empty list is one that is not read yet.
            let gone = !names.contains($0) && !assistants.isEmpty
            let shown = AssistantName.display($0) // #14907: `assistant:` keeps the id.
            return Access(name: "Read knowledge (OKG): \(shown)", operation: "okg", assistant: $0, on: okg_assistants.contains($0),
                          note: gone ? "No assistant has this name now. This device could read a new assistant with this name."
                              : "This device can browse and open what \(shown) knows, including text from your messages and files.")
        }
    }

    var displayFingerprint: String {
        stride(from: 0, to: min(fingerprint.count, 16), by: 4)
            .map { fingerprint.dropFirst($0).prefix(4).uppercased() }
            .joined(separator: " ")
    }
}

struct MobileStatus: Decodable, Sendable {
    let devices: [MobileDevice]
    let pending: [MobileDevice]
}

private struct MobileInvite: Decodable, Sendable {
    let url: String
    let expires: TimeInterval
}

extension ChatAPI {
    func pairingRequest(_ operation: String, id: String? = nil, assistant: String? = nil, enabled: Bool? = nil) async throws -> Data {
        struct Fields: Encodable {
            let id: String?
            let assistant: String?
            let enabled: Bool?
        }
        var request = URLRequest(url: session.base.appending(path: "paired-devices/\(operation)"),
                                 cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 125)
        request.httpMethod = "POST"
        request.httpBody = try JSONEncoder().encode(Fields(id: id, assistant: assistant, enabled: enabled))
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        let (data, response) = try await session.transport.data(for: session.signed(request))
        guard let http = response as? HTTPURLResponse, http.statusCode == 200 else {
            throw ChatError("The pairing service couldn’t complete the request. Check the gateway on your Mac.")
        }
        return data
    }
}

struct PairedDevicesView: View {
    let api: ChatAPI
    let assistants: [String]
    let dismiss: () -> Void
    @State private var devices: [MobileDevice] = []
    @State private var pending: [MobileDevice] = []
    @State private var invite: MobileInvite?
    @State private var qr: CGImage?
    @State private var problem: String?
    @State private var loading = true
    @State private var busy = false
    @State private var revokeTarget: MobileDevice?

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Paired Devices").font(.title2.bold())
                    Text(SettingScope.thisMac.label).font(.callout).foregroundStyle(Foundry.secondary)
                }
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction).disabled(busy)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if let invite, let qr {
                        VStack(spacing: 8) {
                            Image(decorative: qr, scale: 1).interpolation(.none).resizable()
                                .scaledToFit().frame(width: 190, height: 190)
                                .padding(13).background(.white, in: RoundedRectangle(cornerRadius: 10))
                                .accessibilityLabel("Device pairing QR code")
                            Text("Scan with the Camera app on your iPhone or iPad.")
                            Text("Expires at " + Date(timeIntervalSince1970: invite.expires).formatted(date: .omitted, time: .shortened))
                                .font(.caption).foregroundStyle(Foundry.secondary)
                        }.frame(maxWidth: .infinity)
                    }
                    if !pending.isEmpty {
                        Text("Waiting for approval").font(.headline)
                        Text("Match the fingerprint on your device before approving.")
                            .font(.callout).foregroundStyle(Foundry.secondary)
                        ForEach(pending) { device in
                            row(device) {
                                Button("Approve with Touch ID") {
                                    operate {
                                        _ = try await api.pairingRequest("approve", id: device.id)
                                        invite = nil
                                        qr = nil
                                    }
                                }.buttonStyle(.borderedProminent)
                            }
                        }
                    }
                    if !devices.isEmpty {
                        Text("Paired devices").font(.headline)
                        ForEach(devices) { device in
                            row(device) {
                                VStack(alignment: .trailing, spacing: 6) {
                                    ForEach(device.access(assistants)) { access in
                                        Toggle(access.name, isOn: Binding(
                                            get: { access.on },
                                            set: { enabled in
                                                operate { _ = try await api.pairingRequest(access.operation, id: device.id, assistant: access.assistant, enabled: enabled) }
                                            }
                                        )).toggleStyle(.switch)
                                        if let note = access.note {
                                            Text(note).font(.callout).foregroundStyle(Foundry.secondary)
                                                .multilineTextAlignment(.trailing).fixedSize(horizontal: false, vertical: true)
                                        }
                                    }
                                    if let warning = device.warning {
                                        Label(warning, systemImage: "exclamationmark.triangle").font(.callout)
                                            .multilineTextAlignment(.trailing).fixedSize(horizontal: false, vertical: true)
                                    }
                                }
                                Button("Revoke…") { revokeTarget = device }
                            }
                        }
                    } else if !loading && pending.isEmpty && invite == nil && problem == nil {
                        Text("Pair your iPhone or iPad to use this Mac’s assistants when you’re away.")
                            .foregroundStyle(Foundry.secondary)
                    }
                    if let problem {
                        Label(problem, systemImage: "exclamationmark.circle").font(.callout)
                            .foregroundStyle(Foundry.secondary).textSelection(.enabled)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: .infinity)
            HStack {
                Button("Pair device", systemImage: "qrcode") {
                    operate {
                        let next = try JSONDecoder().decode(MobileInvite.self, from: await api.pairingRequest("invite"))
                        let filter = CIFilter.qrCodeGenerator()
                        filter.message = Data(next.url.utf8)
                        guard let image = filter.outputImage,
                              let code = CIContext().createCGImage(image, from: image.extent) else {
                            throw ChatError("Couldn’t draw the pairing code.")
                        }
                        invite = next
                        qr = code
                    }
                }.buttonStyle(.borderedProminent).disabled(invite != nil)
                if busy || loading { ProgressView().controlSize(.small) }
                Spacer()
                if problem != nil { Button("Refresh") { operate {} } }
            }
        }
        .padding(22).frame(maxWidth: 680).frame(maxWidth: .infinity)
        .foregroundStyle(Foundry.text).background(Foundry.canvas).tint(Foundry.accent)
        .disabled(busy)
        .workspaceDecision("Revoke this device’s access?", active: revokeTarget != nil) {
            if let device = revokeTarget {
                Text("The device with fingerprint \(device.displayFingerprint) will need to pair again.")
                Button("Cancel") { revokeTarget = nil }
                Button("Revoke access", role: .destructive) {
                    revokeTarget = nil
                    operate { _ = try await api.pairingRequest("revoke", id: device.id) }
                }
            }
        }
        .task {
            while !Task.isCancelled {
                if !busy {
                    if let invite, Date(timeIntervalSince1970: invite.expires) <= .now {
                        self.invite = nil
                        qr = nil
                    }
                    await refresh()
                }
                do { try await Task.sleep(for: .seconds(invite == nil ? 8 : 2)) } catch { return }
            }
        }
    }

    private func row(_ device: MobileDevice, @ViewBuilder button: () -> some View) -> some View {
        HStack(spacing: 10) {
            Image(systemName: "iphone").font(.title2).foregroundStyle(Foundry.secondary)
            Text(device.displayFingerprint).font(.caption.monospaced()).textSelection(.enabled)
            Spacer()
            button()
        }
        .padding(10).background(Foundry.raised, in: RoundedRectangle(cornerRadius: 8))
    }

    private func operate(_ action: @escaping @MainActor () async throws -> Void) {
        guard !busy else { return }
        busy = true
        Task { @MainActor in
            defer { busy = false }
            do {
                try await action()
                problem = nil
                await refresh()
            } catch { problem = error.localizedDescription }
        }
    }

    private func refresh() async {
        defer { loading = false }
        do {
            let result = try JSONDecoder().decode(MobileStatus.self, from: await api.pairingRequest("status"))
            guard !Task.isCancelled else { return }
            devices = result.devices
            pending = result.pending
        } catch {
            if !Task.isCancelled { problem = error.localizedDescription }
        }
    }
}
