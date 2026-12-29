import AppKit
import AVFoundation
import os
import VoiceMacCore

/// Why: the user grants both permissions themselves, in System Settings.
/// Test: physical, checks 7 and 8 of the checks page.
@MainActor final class SystemPermissions: Permissions {
    enum Page: String { case microphone = "Privacy_Microphone", accessibility = "Privacy_Accessibility" }

    var microphone: Permission {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: .granted
        case .notDetermined: .notAsked
        default: .denied
        }
    }

    func askForMicrophone() async -> Bool { await AVCaptureDevice.requestAccess(for: .audio) }

    /// Reads the permission without asking for it.
    var accessibility: Bool { AXIsProcessTrusted() }

    /// Only after the user's click. macOS lists an app under Accessibility once the app has asked.
    func openSettings(_ page: Page) {
        if page == .accessibility, !accessibility {
            _ = AXIsProcessTrustedWithOptions(["AXTrustedCheckOptionPrompt": true] as CFDictionary)
        }
        guard let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(page.rawValue)") else { return }
        NSWorkspace.shared.open(url)
    }
}

/// `LogEvent` holds no text, so its description can be public.
@MainActor final class SystemLog: EventLog {
    private let logger = Logger(subsystem: "io.trusty.voice.mac", category: "dictation")
    func note(_ event: LogEvent) { logger.notice("\(String(describing: event), privacy: .public)") }
}
