import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// Why: the Explorer is judged from pictures (#14391).
/// What: the real settings page with the Explorer open, a stub gateway and invented knowledge.
/// Test: this file fails when a page does not get its data or a picture is one flat colour. It does not judge the look.
@MainActor final class PhoneOKGPictureTests: PictureCase {
    private func picture(_ name: String, _ place: Place, _ look: Look, assistant: String = "sample", atEnd: Bool = false, _ act: (OKGBrowser) throws -> Void = { _ in }) async throws {
        SettingsMac.reset()
        let browser = OKGBrowser(api: PhoneOKGTests.api(), assistant: assistant, session: nil)
        let store = SettingsMac.store()
        _ = try await show(PhoneSettings(store: store, assistant: assistant, picture: AvatarPicture(file: .temporaryDirectory.appending(path: "none.jpg")),
                                         systemSize: look.size, offset: .constant(0), exploring: browser, lock: {}, close: {}), place, look)
        try act(browser)
        try await Task.sleep(for: .milliseconds(1200))
        if atEnd {
            for list in lists(in: try XCTUnwrap(window)) { list.setContentOffset(CGPoint(x: 0, y: max(0, list.contentSize.height - list.bounds.height)), animated: false) }
            try await Task.sleep(for: .milliseconds(600))
        }
        try save("okg-\(name)-\(place.name)-\(look.name)")
    }

    private func lists(in view: UIView) -> [UICollectionView] {
        view.subviews.flatMap { ($0 as? UICollectionView).map { [$0] } ?? lists(in: $0) }
    }

    private func river() throws -> OKGEntry { try JSONDecoder().decode(OKGEntry.self, from: Data(OKGMac.river.utf8)) }
    private func fern() throws -> OKGEntry { try JSONDecoder().decode(OKGEntry.self, from: Data(OKGMac.fern.utf8)) }

    func testThePages() async throws {
        OKGMac.reset()
        for place in Self.places {
            for look in Self.looks {
                try await picture("types", place, look)
                try await picture("titles", place, look) { $0.query = "riv" }
                try await picture("results", place, look) { $0.query = "river"; $0.search() }
                try await picture("list", place, look) { $0.open(type: "person") }
                try await picture("entry", place, look) { $0.open(type: "person"); $0.open(try river()) }
                try await picture("deeper", place, look) { $0.open(type: "person"); $0.open(try river()); $0.follow(try fern()) }
            }
        }
    }

    /// The whole entry in one high window, so that relations, text and sources are seen too.
    func testTheWholeEntry() async throws {
        OKGMac.reset()
        for look in Self.looks {
            let place = Place(name: "whole", size: CGSize(width: Self.isPad ? 700 : 402, height: 1200), narrow: true)
            try await picture("entry", place, look) { $0.open(try river()) }
            try await picture("end", place, look, atEnd: true) { $0.open(try river()) }
        }
    }

    /// #14438: some, none, and a check that failed, each also for an assistant without the reads.
    func testTheAllowedAssistants() async throws {
        let some: OKGMac.Answer = { $0.path.contains("/sample/") ? OKGMac.refusal(403, "okg_off") : OKGMac.garden($0) }
        let none: OKGMac.Answer = { _ in OKGMac.refusal(403, "okg_off") }
        let failed: OKGMac.Answer = { $0.raw == "{}" ? OKGMac.refusal(503, "unavailable") : OKGMac.garden($0) }
        for (name, answer) in [("some", some), ("none", none), ("failed", failed)] {
            for place in Self.places {
                for look in Self.looks {
                    OKGMac.reset(answer)
                    try await picture("allowed-\(name)", place, look, assistant: name == "some" ? "second" : "sample")
                }
            }
            OKGMac.reset(answer)
            try await picture("allowed-\(name)-current-off", Self.places[0], Self.looks[0])
            try await picture("allowed-\(name)-no-route", Self.places[0], Self.looks[0], assistant: "writer.two")
        }
    }

    func testTheStates() async throws {
        let place = Self.places[0], light = Self.looks[0], largest = Self.looks[2]
        for (name, status, kind) in [("off", 403, "okg_off"), ("damaged", 500, "unreadable"), ("outdated", 503, "outdated"), ("away", 0, "")] {
            OKGMac.reset { _ in OKGMac.refusal(status, kind) }
            try await picture(name, place, light)
            if name == "off" { try await picture(name, place, largest) }
        }
        OKGMac.reset { request in OKGMac.page(request, []) }
        try await picture("empty", place, light)
        try await picture("nothing-found", place, light) { $0.query = "river"; $0.search() }
        OKGMac.reset()
        try await picture("not-offered", place, light, assistant: "writer.two")
    }
}
