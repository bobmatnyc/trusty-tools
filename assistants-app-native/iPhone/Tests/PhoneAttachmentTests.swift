import UIKit
import UniformTypeIdentifiers
import XCTest
@testable import Trusty

/// Pasted and dropped items on the phone (#14329, #14350).
@MainActor final class PhoneAttachmentTests: XCTestCase {
    func testATypeWithoutAnExtensionAttachesAndWordsStayText() {
        let unknown = "org.example.sample-type"
        let pick = { PhoneAttachmentImport.identifier(in: $0, named: false) }
        XCTAssertEqual(pick([unknown]), unknown)
        XCTAssertEqual(pick([UTType.data.identifier]), UTType.data.identifier)
        XCTAssertEqual(pick([unknown, UTType.png.identifier]), UTType.png.identifier, "a known type wins")
        XCTAssertNil(pick([unknown, UTType.utf8PlainText.identifier]))
        XCTAssertNil(pick([UTType.utf8PlainText.identifier]))
        XCTAssertNil(pick([UTType.url.identifier]))
        XCTAssertNil(pick([]))
    }

    func testWordsOnTheClipboardWinOverAnUnknownType() {
        let unknown = "org.example.sample-type"
        let words = UTType.utf8PlainText.identifier
        XCTAssertEqual(PhoneAttachmentImport.identifiers(in: [([unknown], false), ([words], false)]), [nil, nil])
        XCTAssertEqual(PhoneAttachmentImport.identifiers(in: [([unknown], false)]), [unknown])
        XCTAssertEqual(PhoneAttachmentImport.identifiers(in: [([UTType.png.identifier], false), ([words], false)]), [UTType.png.identifier, nil])
    }

    func testAnUnnamedItemOfAnUnknownTypeLoads() async throws {
        let provider = NSItemProvider()
        provider.registerDataRepresentation(forTypeIdentifier: "org.example.sample-type", visibility: .all) { finish in
            finish(Data("sample".utf8), nil)
            return nil
        }
        let item = try await PhoneAttachmentImport.load(provider)
        XCTAssertEqual(item.data, Data("sample".utf8))
        XCTAssertEqual(item.name, "")
        XCTAssertEqual(item.uploadName, "attachment")
    }

    func testAnUnnamedPastedImageIsConverted() async throws {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        let source = UIGraphicsImageRenderer(size: CGSize(width: 60, height: 40), format: format).jpegData(withCompressionQuality: 0.9) { context in
            UIColor.red.setFill()
            context.fill(CGRect(x: 0, y: 0, width: 60, height: 40))
        }
        let provider = NSItemProvider(item: source as NSData, typeIdentifier: UTType.jpeg.identifier)
        let item = try await PhoneAttachmentImport.load(provider)
        XCTAssertEqual(item.uploadName, "image.jpg")
        XCTAssertEqual(item.label, "Image attachment")
        XCTAssertNotEqual(item.data, source)
        XCTAssertEqual(UIImage(data: item.data)?.size, CGSize(width: 60, height: 40))
    }
}
