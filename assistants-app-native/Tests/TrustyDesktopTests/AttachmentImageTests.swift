import CoreGraphics
import CoreText
import ImageIO
import UniformTypeIdentifiers
import XCTest
#if os(iOS)
@testable import Trusty
#else
@testable import TrustyDesktop
#endif

/// Why: every image must reach the server upright, small enough and without its location (#14350).
/// What: pictures drawn here, with coordinates of an ocean point; runs in the Mac and the iPhone suite.
/// Test: this file.
final class AttachmentImageTests: XCTestCase {
    /// Left half red, right half blue, so a turn or a mirror shows.
    private func canvas(_ width: Int, _ height: Int, alpha: Bool = false, draw: ((CGContext) -> Void)? = nil) throws -> CGImage {
        let info: CGImageAlphaInfo = alpha ? .premultipliedLast : .noneSkipLast
        let context = try XCTUnwrap(CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
                                              space: XCTUnwrap(CGColorSpace(name: CGColorSpace.sRGB)), bitmapInfo: info.rawValue))
        if let draw { draw(context) } else {
            context.setFillColor(red: 1, green: 0, blue: 0, alpha: 1)
            context.fill(CGRect(x: 0, y: 0, width: width / 2, height: height))
            context.setFillColor(red: 0, green: 0, blue: 1, alpha: 1)
            context.fill(CGRect(x: width / 2, y: 0, width: width - width / 2, height: height))
        }
        return try XCTUnwrap(context.makeImage())
    }

    private var camera: [CFString: Any] {
        [kCGImagePropertyGPSDictionary: [kCGImagePropertyGPSLatitude: 0.0, kCGImagePropertyGPSLatitudeRef: "N",
                                         kCGImagePropertyGPSLongitude: 0.0, kCGImagePropertyGPSLongitudeRef: "E"] as [CFString: Any],
         kCGImagePropertyExifDictionary: [kCGImagePropertyExifDateTimeOriginal: "2001:01:01 00:00:00",
                                          kCGImagePropertyExifUserComment: "sample-comment"] as [CFString: Any],
         kCGImagePropertyTIFFDictionary: [kCGImagePropertyTIFFMake: "sample-maker",
                                          kCGImagePropertyTIFFModel: "sample-model"] as [CFString: Any]]
    }

    private func file(_ image: CGImage, _ type: UTType, orientation: Int = 1, metadata: Bool = false, quality: Double = 0.9) throws -> Data {
        let output = NSMutableData()
        guard let target = CGImageDestinationCreateWithData(output, type.identifier as CFString, 1, nil) else {
            if type == .heic { throw XCTSkip("this machine has no HEIC encoder") }
            throw ChatError("no encoder")
        }
        var properties: [CFString: Any] = metadata ? camera : [:]
        properties[kCGImagePropertyOrientation] = orientation
        properties[kCGImageDestinationLossyCompressionQuality] = quality
        CGImageDestinationAddImage(target, image, properties as CFDictionary)
        guard CGImageDestinationFinalize(target) else {
            if type == .heic { throw XCTSkip("this machine has no HEIC encoder") }
            throw ChatError("not encoded")
        }
        return output as Data
    }

    private func header(_ data: Data) throws -> [CFString: Any] {
        let source = try XCTUnwrap(CGImageSourceCreateWithData(data as CFData, nil))
        return try XCTUnwrap(CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any])
    }

    private func size(_ data: Data) throws -> CGSize {
        let values = try header(data)
        return CGSize(width: try XCTUnwrap(values[kCGImagePropertyPixelWidth] as? Int), height: try XCTUnwrap(values[kCGImagePropertyPixelHeight] as? Int))
    }

    /// Red, green, blue and alpha at a point given as parts of the width and height, from the top left.
    private func colour(_ data: Data, _ x: Double, _ y: Double) throws -> [Int] {
        let source = try XCTUnwrap(CGImageSourceCreateWithData(data as CFData, nil))
        let image = try XCTUnwrap(CGImageSourceCreateImageAtIndex(source, 0, nil))
        let spot = try XCTUnwrap(image.cropping(to: CGRect(x: Int(Double(image.width) * x), y: Int(Double(image.height) * y), width: 1, height: 1)))
        var pixel = [UInt8](repeating: 0, count: 4)
        try pixel.withUnsafeMutableBytes { bytes in
            let context = try XCTUnwrap(CGContext(data: bytes.baseAddress, width: 1, height: 1, bitsPerComponent: 8, bytesPerRow: 4,
                                                  space: XCTUnwrap(CGColorSpace(name: CGColorSpace.sRGB)),
                                                  bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
            context.draw(spot, in: CGRect(x: 0, y: 0, width: 1, height: 1))
        }
        return pixel.map(Int.init)
    }

    /// The server's own limits, from `ask_attachments.py`, and no trace of the source's metadata.
    private func assertSendable(_ item: DraftAttachment, _ suffix: String, line: UInt = #line) throws {
        XCTAssertLessThanOrEqual(item.data.count, 3_750_000, line: line)
        let pixels = try size(item.data)
        XCTAssertLessThanOrEqual(max(pixels.width, pixels.height), 8_000, line: line)
        XCTAssertLessThanOrEqual(pixels.width * pixels.height, 2_576 * 1_932, line: line)
        XCTAssertTrue(item.name.hasSuffix(suffix), item.name, line: line)
        XCTAssertTrue(item.data.starts(with: suffix.hasSuffix(".png") ? [0x89, 0x50, 0x4E, 0x47] : [0xFF, 0xD8, 0xFF]), line: line)
        let values = try header(item.data)
        XCTAssertNil(values[kCGImagePropertyGPSDictionary], line: line)
        XCTAssertFalse(AttachmentImage.carriesSourceData(values), line: line)
        XCTAssertEqual(values[kCGImagePropertyOrientation] as? Int ?? 1, 1, line: line)
        for word in ["sample-maker", "sample-model", "sample-comment", "2001:01:01"] {
            XCTAssertNil(item.data.range(of: Data(word.utf8)), word, line: line)
        }
    }

    private func problem(_ work: () throws -> Void) -> AttachmentProblem? {
        do { try work() } catch { return error as? AttachmentProblem }
        return nil
    }

    func testAHEICPhotoBecomesAJPEGWithoutItsLocation() throws {
        let source = try file(canvas(4032, 3024), .heic, metadata: true)
        XCTAssertTrue(AttachmentImage.carriesSourceData(try header(source)), "the sample has a location")
        let item = try RawAttachment(name: "IMG_1.HEIC", data: source).prepared()
        try assertSendable(item, "IMG_1.jpg")
        XCTAssertEqual(try size(item.data).width / size(item.data).height, 4.0 / 3, accuracy: 0.01)
        XCTAssertGreaterThan(try size(item.data).width, 2_500, "no smaller than reading needs")
    }

    func testA24MegapixelJPEGIsMadeSmaller() throws {
        let source = try file(canvas(5712, 4284), .jpeg, metadata: true)
        try assertSendable(try RawAttachment(name: "large.jpeg", data: source).prepared(), "large.jpg")
    }

    /// A small file is under every limit and must still lose its location.
    func testSmallFilesLoseTheirMetadataToo() throws {
        for (type, name) in [(UTType.jpeg, "small.jpg"), (.png, "small.png")] {
            let source = try file(canvas(64, 48), type, metadata: true)
            XCTAssertTrue(AttachmentImage.carriesSourceData(try header(source)), name)
            let item = try RawAttachment(name: name, data: source).prepared()
            try assertSendable(item, name)
            XCTAssertEqual(try size(item.data), CGSize(width: 64, height: 48))
            XCTAssertNotEqual(item.data, source)
        }
    }

    func testAPNGTextNoteIsRemoved() throws {
        let output = NSMutableData()
        let target = try XCTUnwrap(CGImageDestinationCreateWithData(output, UTType.png.identifier as CFString, 1, nil))
        let note = [kCGImagePropertyPNGDescription: "sample-comment", kCGImagePropertyPNGAuthor: "sample-maker"] as [CFString: Any]
        CGImageDestinationAddImage(target, try canvas(40, 40), [kCGImagePropertyPNGDictionary: note] as CFDictionary)
        XCTAssertTrue(CGImageDestinationFinalize(target))
        XCTAssertNotNil((output as Data).range(of: Data("sample-comment".utf8)))
        try assertSendable(try RawAttachment(name: "note.png", data: output as Data).prepared(), "note.png")
    }

    func testATurnedPhotoArrivesUpright() throws {
        // Orientation 6: the camera was turned; the stored left edge is the top of the picture.
        let item = try RawAttachment(name: "turned.jpg", data: file(canvas(400, 200), .jpeg, orientation: 6)).prepared()
        try assertSendable(item, "turned.jpg")
        XCTAssertEqual(try size(item.data), CGSize(width: 200, height: 400))
        let (top, bottom) = (try colour(item.data, 0.5, 0.1), try colour(item.data, 0.5, 0.9))
        XCTAssertGreaterThan(top[0], 200); XCTAssertLessThan(top[2], 60)
        XCTAssertGreaterThan(bottom[2], 200); XCTAssertLessThan(bottom[0], 60)
    }

    func testATransparentImageStaysAPNGOrGetsAWhiteGround() throws {
        let small = try canvas(200, 200, alpha: true) { context in
            context.setFillColor(red: 0, green: 0, blue: 0, alpha: 1)
            context.fill(CGRect(x: 80, y: 80, width: 40, height: 40))
        }
        let kept = try RawAttachment(name: "mark.png", data: file(small, .png)).prepared()
        try assertSendable(kept, "mark.png")
        XCTAssertEqual(try colour(kept.data, 0.05, 0.05)[3], 0)

        // Noise does not compress, so this PNG cannot fit.
        var state: UInt64 = 7
        let side = 1600
        var bytes = [UInt8](repeating: 0, count: side * side * 4)
        for y in side / 4..<side {
            for x in 0..<side {
                state = state &* 6_364_136_223_846_793_005 &+ 1
                let i = (y * side + x) * 4
                (bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]) = (UInt8(state >> 56), UInt8(state >> 48 & 255), UInt8(state >> 40 & 255), 255)
            }
        }
        let noise = try bytes.withUnsafeMutableBytes { raw in
            try XCTUnwrap(CGContext(data: raw.baseAddress, width: side, height: side, bitsPerComponent: 8, bytesPerRow: side * 4,
                                    space: XCTUnwrap(CGColorSpace(name: CGColorSpace.sRGB)),
                                    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)?.makeImage())
        }
        let flat = try RawAttachment(name: "noise.png", data: file(noise, .png)).prepared()
        try assertSendable(flat, "noise.jpg")
        XCTAssertGreaterThan(try colour(flat.data, 0.5, 0.05).prefix(3).min() ?? 0, 240, "white, not black")
    }

    func testAScreenshotKeepsItsPixels() throws {
        let screen = try canvas(1179, 2556) { context in
            context.setFillColor(red: 1, green: 1, blue: 1, alpha: 1)
            context.fill(CGRect(x: 0, y: 0, width: 1179, height: 2556))
            let font = CTFontCreateWithName("Helvetica" as CFString, 24, nil)
            for row in 0..<60 {
                let text = NSAttributedString(string: "Sample line \(row) with small text", attributes: [.init(kCTFontAttributeName as String): font])
                context.textPosition = CGPoint(x: 40, y: 40 + row * 40)
                CTLineDraw(CTLineCreateWithAttributedString(text), context)
            }
        }
        let item = try RawAttachment(name: "screen.png", data: file(screen, .png)).prepared()
        try assertSendable(item, "screen.png")
        XCTAssertEqual(try size(item.data), CGSize(width: 1179, height: 2556))
    }

    func testALongScreenshotKeepsAReadableWidth() {
        let side = AttachmentImage.fitted(1170, 12_000)
        XCTAssertGreaterThan(1170.0 * Double(side) / 12_000, 650)
        XCTAssertLessThanOrEqual(side, 8_000)
    }

    func testADamagedImageIsRefusedByNameAndNeverSentAsItIs() throws {
        let good = try file(canvas(800, 600), .jpeg)
        var samples = [("broken.jpg", Data("not an image".utf8)), ("cut.jpg", good.prefix(good.count / 3)),
                       ("header.png", Data([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) + Data(repeating: 1, count: 40))]
        for (name, type) in [("cut.png", UTType.png), ("cut.tiff", .tiff), ("cut.heic", .heic)] {
            let whole = try file(canvas(800, 600), type)
            XCTAssertNoThrow(try RawAttachment(name: name, data: whole).prepared(), name)
            samples.append((name, whole.prefix(whole.count * 2 / 3)))
        }
        for (name, data) in samples {
            let issue = problem { _ = try RawAttachment(name: name, data: Data(data)).prepared() }
            XCTAssertEqual(issue?.reason, .unreadable, name)
            XCTAssertTrue(issue?.localizedDescription.contains(name) == true, name)
        }
    }

    /// Tiny PNGs whose headers promise 9,000 and 60,000 pixels a side.
    func testADimensionBombIsRefusedFromItsHeader() throws {
        for side in [9_000, 60_000] {
            var data = try file(canvas(8, 8), .png)
            let claimed = [UInt8(side >> 24 & 255), UInt8(side >> 16 & 255), UInt8(side >> 8 & 255), UInt8(side & 255)]
            data.replaceSubrange(16..<24, with: claimed + claimed)
            var crc: UInt32 = 0xFFFF_FFFF
            for byte in data[12..<29] {
                crc ^= UInt32(byte)
                for _ in 0..<8 { crc = crc & 1 == 1 ? (crc >> 1) ^ 0xEDB8_8320 : crc >> 1 }
            }
            crc ^= 0xFFFF_FFFF
            data.replaceSubrange(29..<33, with: [24, 16, 8, 0].map { UInt8(crc >> UInt32($0) & 255) })
            let issue = problem { _ = try RawAttachment(name: "bomb.png", data: data).prepared() }
            XCTAssertNotNil(issue, "\(side)") // ImageIO itself finds this header implausible
        }
    }

    func testAPictureOver64MegapixelsIsRefused() throws {
        let gray = try XCTUnwrap(CGContext(data: nil, width: 9_000, height: 9_000, bitsPerComponent: 8, bytesPerRow: 0,
                                           space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue)?.makeImage())
        let data = try file(gray, .png)
        XCTAssertEqual(problem { _ = try RawAttachment(name: "huge.png", data: data).prepared() }?.reason, .tooLarge)
    }

    func testInputBytesAreLimitedBeforeDecoding() throws {
        let data = try file(canvas(64, 48), .jpeg)
        XCTAssertEqual(problem { _ = try AttachmentImage.converted(data, limit: data.count - 1) }?.reason, .tooLarge)
    }

    func testAnImageInDisguiseIsConverted() throws {
        let source = try file(canvas(64, 48), .jpeg, metadata: true)
        for name in ["notes.txt", "notes.svg"] {
            try assertSendable(try RawAttachment(name: name, data: source).prepared(), "notes.jpg")
        }
    }

    private func frames(_ count: Int, _ type: UTType, _ properties: [CFString: Any] = [:]) throws -> Data {
        let output = NSMutableData()
        guard let target = CGImageDestinationCreateWithData(output, type.identifier as CFString, count, nil) else {
            throw XCTSkip("this machine has no encoder for " + type.identifier)
        }
        for i in 0..<count { CGImageDestinationAddImage(target, try canvas(40, 40) { context in
            context.setFillColor(red: 1, green: Double(i) / 4, blue: 0, alpha: 1)
            context.fill(CGRect(x: 0, y: 0, width: 40, height: 40))
        }, properties as CFDictionary) }
        guard CGImageDestinationFinalize(target) else { throw XCTSkip("this machine cannot encode " + type.identifier) }
        return output as Data
    }

    func testAnAnimationSaysThatOnlyItsFirstPictureIsSent() throws {
        let delays: [CFString: Any] = [kCGImagePropertyGIFDictionary: [kCGImagePropertyGIFDelayTime: 0.2],
                                       kCGImagePropertyPNGDictionary: [kCGImagePropertyAPNGDelayTime: 0.2]]
        for (type, name) in [(UTType.gif, "moving.gif"), (.png, "moving.png")] {
            let item = try RawAttachment(name: name, data: frames(3, type, delays)).prepared()
            try assertSendable(item, "moving.png")
            XCTAssertTrue(item.firstFrameOnly, name)
            XCTAssertTrue(AttachmentAnimationNote.shows(for: [DraftAttachment(name: "a", data: Data([1])), item]))
            let still = try RawAttachment(name: name, data: frames(1, type)).prepared()
            XCTAssertFalse(still.firstFrameOnly, name)
            XCTAssertFalse(AttachmentAnimationNote.shows(for: [still]))
        }
    }

    func testAMovingHEICSSaysSo() throws {
        let type = try XCTUnwrap(UTType("public.heics"))
        XCTAssertTrue(try RawAttachment(name: "moving.heics", data: frames(3, type)).prepared().firstFrameOnly)
    }

    func testAHEICWithAThumbnailIsAStillPicture() throws {
        let source = try frames(1, .heic, [kCGImageDestinationEmbedThumbnail: true])
        XCTAssertFalse(try RawAttachment(name: "still.heic", data: source).prepared().firstFrameOnly)
    }

    /// Under a known suffix, and without any name, a picture nobody can read is refused, not sent.
    func testUnusualPictureFormatsAreNeverSentAsTheyAre() throws {
        let filler = Data(repeating: 1, count: 80)
        let samples: [(String, Data)] = [
            ("cr3", Data([0, 0, 0, 0x18]) + Data("ftypcrx ".utf8)), ("rw2", Data([0x49, 0x49, 0x55, 0])), ("orf", Data("IIRO".utf8)),
            ("raf", Data("FUJIFILMCCD-RAW ".utf8)), ("jp2", Data([0, 0, 0, 0x0C, 0x6A, 0x50, 0x20, 0x20])), ("psd", Data("8BPS".utf8)),
            ("jxl", Data([0xFF, 0x0A])), ("heic", Data([0, 0, 0, 0x18]) + Data("ftypabcd".utf8) + Data([0, 0, 0, 0]) + Data("mif1".utf8))]
        for (suffix, mark) in samples {
            for name in ["sample." + suffix, "", "sample.bin"] {
                XCTAssertNotNil(problem { _ = try RawAttachment(name: name, data: mark + filler).prepared() }, suffix + " as " + name)
            }
            XCTAssertNotNil(problem { _ = try RawAttachment(name: "sample." + suffix, data: Data("no mark".utf8)).prepared() }, suffix)
        }
        let video = Data([0, 0, 0, 0x18]) + Data("ftypmp42".utf8) + Data([0, 0, 0, 0]) + Data("mp42isom".utf8)
        XCTAssertEqual(try RawAttachment(name: "clip.mp4", data: video).prepared().data, video)
    }

    func testAJPEG2000WithMetadataIsConvertedOrRefused() throws {
        let output = NSMutableData()
        guard let target = CGImageDestinationCreateWithData(output, "public.jpeg-2000" as CFString, 1, nil) else {
            throw XCTSkip("this machine has no JPEG 2000 encoder")
        }
        CGImageDestinationAddImage(target, try canvas(64, 48), camera as CFDictionary)
        guard CGImageDestinationFinalize(target) else { throw XCTSkip("not encoded") }
        let item = try RawAttachment(name: "photo.jp2", data: output as Data).prepared()
        try assertSendable(item, "photo.png")
    }

    func testAnSVGWithAPictureInsideIsRefused() throws {
        func svg(_ link: String) -> Data { Data("<svg xmlns=\"http://www.w3.org/2000/svg\"><image href=\"\(link)\"/></svg>".utf8) }
        for link in ["data:image/jpeg;base64,AAAA", "DATA:Image/png;base64,AAAA", "data:;base64,AAAA"] {
            for name in ["plan.svg", ""] {
                XCTAssertEqual(problem { _ = try RawAttachment(name: name, data: svg(link)).prepared() }?.reason, .embedded, link + " as " + name)
            }
        }
        let linked = svg("data:image/jpeg;base64,AAAA")
        XCTAssertEqual(problem { _ = try RawAttachment(name: "Site v1.2", data: linked, type: .svg).prepared() }?.reason, .embedded)
        for name in ["plan.txt", "plan.md", "plan.html", "plan.xml"] {
            XCTAssertEqual(try RawAttachment(name: name, data: linked, type: .svg).prepared().data, linked, name + " is told by its ending")
        }
        XCTAssertEqual(problem { _ = try RawAttachment(name: "plan.svgz", data: Data([0x1F, 0x8B, 8, 0])).prepared() }?.reason, .embedded)
        let plain = svg("#shape")
        XCTAssertEqual(try RawAttachment(name: "plan.svg", data: plain).prepared().data, plain)
    }

    func testHTMLMarkdownAndJSONAreNeverLookedInto() throws {
        let data = Data("<svg><image href=\"data:image/jpeg;base64,AAAA\"/></svg>".utf8)
        for name in ["page.html", "notes.md", "data.json"] {
            XCTAssertEqual(try RawAttachment(name: name, data: data).prepared().data, data, name)
        }
        XCTAssertEqual(try RawAttachment(name: "", data: data, type: .html).prepared().data, data, "told by its type")
    }

    func testAMissingFileIsToldInPlainWords() {
        let url = FileManager.default.temporaryDirectory.appending(path: "sample-missing.jpg")
        let issue = problem { _ = try RawAttachment(file: url) }
        XCTAssertEqual(issue?.localizedDescription, "“sample-missing.jpg” can’t be opened. Check that it is still there, then attach it again.")
    }

    func testOtherFilesAreUntouchedAndKeepTheirLimit() throws {
        let text = Data("Plain words.".utf8)
        let item = try RawAttachment(name: "notes.txt", data: text).prepared()
        XCTAssertEqual(item.data, text)
        XCTAssertEqual(item.name, "notes.txt")
        XCTAssertThrowsError(try RawAttachment(name: "big.txt", data: Data(repeating: 65, count: DraftAttachment.maxBytes + 1)).prepared())
        XCTAssertThrowsError(try RawAttachment(name: "none.txt", data: Data()).prepared())
    }

    func testAPhotoOver5MBIsReadAndTheFileOnDiskIsNotChanged() throws {
        let photo = try file(canvas(64, 48), .jpeg)
        // Bytes after the end mark are ignored by decoders.
        let source = photo + Data(repeating: 0, count: DraftAttachment.maxBytes)
        let url = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString + ".jpg")
        try source.write(to: url)
        defer { try? FileManager.default.removeItem(at: url) }
        try assertSendable(try RawAttachment(file: url).prepared(), ".jpg")
        XCTAssertEqual(try Data(contentsOf: url), source)
    }

    func testACancelledConversionEndsWithoutAResult() async throws {
        let source = try file(canvas(4032, 3024), .jpeg)
        let work = Task {
            while !Task.isCancelled { await Task.yield() }
            return try AttachmentImage.converted(source)
        }
        work.cancel()
        do {
            _ = try await work.value
            XCTFail("a cancelled conversion gave an image")
        } catch { XCTAssertTrue(error is CancellationError) }
    }
}
