import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Why an image is not attached, in words for the user (#14350).
struct AttachmentProblem: LocalizedError {
    enum Reason: Equatable { case unreadable, tooLarge, metadata, notSmallEnough, embedded, unavailable }
    let reason: Reason
    var name = ""
    /// Tells items without a name apart when several arrive together, such as "2 of 3".
    var place: String?

    var errorDescription: String? {
        let word = reason == .unavailable ? "file" : "image"
        let subject = name.isEmpty ? place.map { word.capitalized + " " + $0 } ?? "This " + word : "“" + name + "”"
        return switch reason {
        case .unreadable: subject + " can’t be read as an image. Open it in another app, save it as a JPEG, then attach the new file."
        case .tooLarge: subject + " is too large. Attach an image up to 50 MB and 64 megapixels, or a screenshot of it."
        case .metadata: subject + " was not attached because its location data couldn’t be removed. Attach a screenshot of it."
        case .notSmallEnough: subject + " can’t be made small enough to send. Crop it, then attach it again."
        case .embedded: subject + " has a picture inside whose location data can’t be removed. Save the drawing as a PNG, then attach that."
        case .unavailable: subject + " can’t be opened. Check that it is still there, then attach it again."
        }
    }

    /// The sentence for any failure to attach. The system's own error text is never shown.
    static func text(for error: any Error, place: String? = nil) -> String {
        if let error = error as? ChatError { return error.localizedDescription }
        var problem = (error as? AttachmentProblem) ?? AttachmentProblem(reason: .unavailable)
        problem.place = place
        return problem.localizedDescription
    }
}

/// Why: the chat server refuses HEIC and large pictures, and a photo must not carry its location (#14350).
/// What: the one conversion for every image on iPhone and Mac. It checks the input size and the header's
/// dimensions, decodes no larger than needed, turns the picture upright and redraws it as plain sRGB
/// pixels. The new file is written from those pixels, so nothing of the source's metadata is in it; a
/// check of the result refuses it otherwise. It never returns the original bytes.
/// Test: `AttachmentImageTests`.
enum AttachmentImage {
    // The web chat uses the same numbers and rules.
    static let maxBytes = 3_750_000
    static let maxSide = 8_000.0
    /// An area and not a side, so the text of a long, narrow picture stays readable.
    static let maxPixels = 2_576.0 * 1_932
    static let inputBytes = 50 * 1024 * 1024
    /// A 48-megapixel phone photo fits. Decoded, this is 256 MB at 8 bits a channel and twice that at 16.
    static let inputPixels = 64_000_000.0
    /// Uncompressed clipboard screenshots of large displays; only for bytes already in memory.
    static let clipboardBytes = 256 * 1024 * 1024

    struct Output: Sendable {
        let data: Data
        let type: UTType
        /// The source is an animation and this is its first picture.
        var firstFrameOnly = false
    }

    /// The image type the bytes say, or nil for any other file. The name is not used.
    static func type(of data: Data) -> UTType? { type(of: CGImageSourceCreateWithData(data as CFData, uncached)) }
    static func type(of url: URL) -> UTType? { type(of: CGImageSourceCreateWithURL(url as CFURL, uncached)) }
    private static func type(of source: CGImageSource?) -> UTType? {
        guard let source, let id = CGImageSourceGetType(source), let type = UTType(id as String),
              type.conforms(to: .image), type != .svg else { return nil }
        return type
    }

    /// Suffixes of picture files, for a system that does not know one of them.
    static let suffixes: Set<String> = ["3fr", "arw", "avif", "cr2", "cr3", "crw", "dng", "erf", "gpr", "heic", "heics", "heif", "hif",
                                        "iiq", "j2k", "jp2", "jpf", "jpx", "jxl", "mrw", "nef", "nrw", "orf", "pef", "psb", "psd", "raf",
                                        "raw", "rw2", "rwl", "sr2", "srf", "srw", "tif", "tiff", "x3f"]

    /// Whether the first bytes are those of a picture format, also one that ImageIO does not name.
    /// Such a file is converted or refused, never sent as it is.
    static func hasPictureSignature(_ data: Data) -> Bool {
        let head = [UInt8](data.prefix(64))
        let marks: [[UInt8]] = [[0xFF, 0xD8, 0xFF], [0x89, 0x50, 0x4E, 0x47], Array("GIF8".utf8), Array("8BPS".utf8),
                                [0x49, 0x49, 0x2A, 0], [0x4D, 0x4D, 0, 0x2A], [0x49, 0x49, 0x2B, 0], [0x4D, 0x4D, 0, 0x2B], // TIFF and most RAW
                                Array("IIRO".utf8), Array("IIRS".utf8), Array("MMOR".utf8), [0x49, 0x49, 0x55, 0], // ORF, RW2
                                Array("FUJIFILMCCD-RAW".utf8), Array("FOVb".utf8), [0, 0x4D, 0x52, 0x4D], // RAF, X3F, MRW
                                [0, 0, 0, 0x0C, 0x6A, 0x50, 0x20, 0x20], [0xFF, 0x4F, 0xFF, 0x51], // JPEG 2000
                                [0, 0, 0, 0x0C, 0x4A, 0x58, 0x4C, 0x20], [0xFF, 0x0A]] // JPEG XL
        if marks.contains(where: { head.starts(with: $0) }) { return true }
        guard head.count >= 12 else { return false }
        if head.starts(with: Array("RIFF".utf8)), head[8..<12].elementsEqual("WEBP".utf8) { return true }
        guard head[4..<8].elementsEqual("ftyp".utf8) else { return false }
        let brands: Set<String> = ["heic", "heix", "heim", "heis", "hevc", "hevx", "mif1", "mif2", "msf1", "avif", "avis", "crx "]
        let end = min(head.count, Int(head[2]) << 8 | Int(head[3]))
        return stride(from: 8, to: max(8, end - 3), by: 4).contains { brands.contains(String(decoding: head[$0..<$0 + 4], as: UTF8.self)) }
    }

    /// An SVG goes up as text, so a photo stored inside it would keep its location.
    static func svgCarriesPicture(_ data: Data) -> Bool {
        if data.starts(with: [0x1F, 0x8B]) { return true } // compressed: its content cannot be seen
        let wide = data.starts(with: [0xFF, 0xFE]) || data.starts(with: [0xFE, 0xFF])
        guard let text = wide ? String(data: data, encoding: .utf16) : String(data: data, encoding: .utf8) ?? String(data: data, encoding: .isoLatin1)
        else { return true }
        return text.range(of: #"data:\s*(image|img|application/octet-stream|;)"#, options: [.regularExpression, .caseInsensitive]) != nil
    }

    /// Whether the file ends before its picture does. ImageIO draws the missing part grey and calls it complete.
    static func isCutOff(_ data: Data, _ type: UTType) -> Bool {
        data.withUnsafeBytes { bytes in
            let count = bytes.count
            func number(_ at: Int, _ length: Int) -> Int { bytes[at..<at + length].reduce(0) { $0 << 8 | Int($1) } }
            switch type {
            case .jpeg:
                var at = 2
                while at + 4 <= count, bytes[at] == 0xFF {
                    let mark = bytes[at + 1]
                    if mark == 0xFF { at += 1; continue }
                    if mark == 0x01 || (0xD0...0xD7).contains(mark) { at += 2; continue }
                    // The end mark cannot occur inside picture data; an embedded preview's lies before it.
                    if mark == 0xDA { return !(at..<count - 1).contains { bytes[$0] == 0xFF && bytes[$0 + 1] == 0xD9 } }
                    at += 2 + number(at + 2, 2)
                }
                return at + 4 > count
            case .png:
                var at = 8
                while at + 12 <= count {
                    if number(at + 4, 4) == 0x4945_4E44 { return false } // IEND
                    at += 12 + number(at, 4)
                }
                return true
            case .webP: return count < 12 || (0..<4).reduce(8) { $0 + Int(bytes[4 + $1]) << (8 * $1) } > count
            case .heic, .heif:
                var at = 0
                while at + 16 <= count {
                    let size = number(at, 4)
                    let length = size == 1 ? number(at + 8, 7) << 8 | Int(bytes[at + 15]) : size
                    guard length >= 8 else { return false } // 0: to the end of the file
                    let kind = number(at + 4, 4)
                    if length > count - at { return [0x6674_7970, 0x6D65_7461, 0x6D64_6174].contains(kind) } // ftyp, meta, mdat
                    at += length
                }
                return false
            default: return false
            }
        }
    }

    private static func animated(_ source: CGImageSource, _ type: UTType, _ header: [CFString: Any]) -> Bool {
        // A HEIC may hold several still pictures; its thumbnail and depth image are not counted.
        CGImageSourceGetCount(source) > 1 && ([.gif, .png, .webP].contains(type) || type.identifier == "public.heics"
                                             || header[kCGImagePropertyHEICSDictionary] != nil)
    }

    /// Long on a large image, so call it from `AttachmentWork`. A cancelled task ends it between steps.
    static func converted(_ data: Data, limit: Int = inputBytes, raw: UTType? = nil) throws -> Output {
        guard data.count <= limit else { throw AttachmentProblem(reason: .tooLarge) }
        var options: [CFString: Any] = [kCGImageSourceShouldCache: false]
        // Without the hint a camera RAW can pass for a TIFF that holds only its small preview.
        if let raw { options[kCGImageSourceTypeIdentifierHint] = raw.identifier }
        guard let source = CGImageSourceCreateWithData(data as CFData, options as CFDictionary), let type = type(of: source),
              CGImageSourceGetCount(source) > 0, !isCutOff(data, type) else { throw AttachmentProblem(reason: .unreadable) }
        let index = CGImageSourceGetPrimaryImageIndex(source)
        guard let header = CGImageSourceCopyPropertiesAtIndex(source, index, uncached) as? [CFString: Any],
              let width = (header[kCGImagePropertyPixelWidth] as? NSNumber)?.doubleValue,
              let height = (header[kCGImagePropertyPixelHeight] as? NSNumber)?.doubleValue,
              width >= 1, height >= 1 else { throw AttachmentProblem(reason: .unreadable) }
        guard width * height <= inputPixels else { throw AttachmentProblem(reason: .tooLarge) }
        try Task.checkCancellation()

        let firstOnly = animated(source, type, header)
        let picture = try decoded(source, index, side: fitted(width, height))
        try Task.checkCancellation()
        if ![UTType.jpeg, .heic, .heif, .rawImage].contains(where: { type.conforms(to: $0) }) {
            let alpha = (header[kCGImagePropertyHasAlpha] as? NSNumber)?.boolValue == true
            if let png = try autoreleasepool(invoking: {
                encoded(try redrawn(picture, alpha: alpha), as: .png)
            }), png.count <= maxBytes { return try checked(png, .png, firstOnly) }
        }
        for (scale, quality) in [(1.0, 0.85), (1, 0.7), (0.7, 0.7), (0.5, 0.6)] {
            try Task.checkCancellation()
            if let jpeg = try autoreleasepool(invoking: {
                encoded(try redrawn(picture, scale: scale, alpha: false), as: .jpeg, quality: quality)
            }), jpeg.count <= maxBytes { return try checked(jpeg, .jpeg, firstOnly) }
        }
        throw AttachmentProblem(reason: .notSmallEnough)
    }

    private static var uncached: CFDictionary { [kCGImageSourceShouldCache: false] as CFDictionary }

    /// The long side that keeps the picture's shape inside `maxPixels` and `maxSide`; never larger than it is.
    static func fitted(_ width: Double, _ height: Double) -> Int {
        let long = max(width, height)
        // 1 % below the limit: the short side is rounded after this.
        let area = width * height > maxPixels ? (maxPixels * 0.99 / (width * height)).squareRoot() : 1
        return max(1, Int(long * min(1, maxSide / long, area)))
    }

    private static func decoded(_ source: CGImageSource, _ index: Int, side: Int) throws -> CGImage {
        let options: [CFString: Any] = [kCGImageSourceCreateThumbnailFromImageAlways: true, // never the small embedded one
                                        kCGImageSourceCreateThumbnailWithTransform: true, // upright
                                        kCGImageSourceShouldCache: false,
                                        kCGImageSourceThumbnailMaxPixelSize: side]
        guard let image = CGImageSourceCreateThumbnailAtIndex(source, index, options as CFDictionary) else { throw AttachmentProblem(reason: .unreadable) }
        return image
    }

    /// New pixels, on white unless `alpha` is kept.
    private static func redrawn(_ image: CGImage, scale: Double = 1, alpha: Bool) throws -> CGImage {
        let size = CGRect(x: 0, y: 0, width: max(1, Int(Double(image.width) * scale)), height: max(1, Int(Double(image.height) * scale)))
        let info = alpha ? CGImageAlphaInfo.premultipliedLast : .noneSkipLast
        guard let space = CGColorSpace(name: CGColorSpace.sRGB),
              let canvas = CGContext(data: nil, width: Int(size.width), height: Int(size.height), bitsPerComponent: 8,
                                     bytesPerRow: 0, space: space, bitmapInfo: info.rawValue) else {
            throw AttachmentProblem(reason: .unreadable)
        }
        if !alpha {
            canvas.setFillColor(red: 1, green: 1, blue: 1, alpha: 1)
            canvas.fill(size)
        }
        canvas.interpolationQuality = .high
        canvas.draw(image, in: size)
        guard let result = canvas.makeImage() else { throw AttachmentProblem(reason: .unreadable) }
        return result
    }

    private static func encoded(_ image: CGImage, as type: UTType, quality: Double = 1) -> Data? {
        let output = NSMutableData()
        guard let file = CGImageDestinationCreateWithData(output, type.identifier as CFString, 1, nil) else { return nil }
        CGImageDestinationAddImage(file, image, [kCGImageDestinationLossyCompressionQuality: quality] as CFDictionary)
        return CGImageDestinationFinalize(file) ? output as Data : nil
    }

    /// The last look before an image may be sent.
    private static func checked(_ data: Data, _ type: UTType, _ firstFrameOnly: Bool) throws -> Output {
        guard let source = CGImageSourceCreateWithData(data as CFData, uncached), self.type(of: source) == type,
              let header = CGImageSourceCopyPropertiesAtIndex(source, 0, uncached) as? [CFString: Any],
              let width = (header[kCGImagePropertyPixelWidth] as? NSNumber)?.doubleValue,
              let height = (header[kCGImagePropertyPixelHeight] as? NSNumber)?.doubleValue else {
            throw AttachmentProblem(reason: .unreadable)
        }
        guard max(width, height) <= maxSide, width * height <= maxPixels else { throw AttachmentProblem(reason: .notSmallEnough) }
        guard !carriesSourceData(header) else { throw AttachmentProblem(reason: .metadata) }
        return Output(data: data, type: type, firstFrameOnly: firstFrameOnly)
    }

    /// Place, time, device and author; the size and colour values every encoder writes do not count.
    static func carriesSourceData(_ header: [CFString: Any]) -> Bool {
        if [kCGImagePropertyGPSDictionary, kCGImagePropertyIPTCDictionary, kCGImagePropertyMakerAppleDictionary,
            kCGImagePropertyExifAuxDictionary].contains(where: { header[$0] != nil }) { return true }
        let exif = header[kCGImagePropertyExifDictionary] as? [CFString: Any] ?? [:]
        let tiff = header[kCGImagePropertyTIFFDictionary] as? [CFString: Any] ?? [:]
        let png = header[kCGImagePropertyPNGDictionary] as? [CFString: Any] ?? [:]
        return [kCGImagePropertyExifDateTimeOriginal, kCGImagePropertyExifUserComment, kCGImagePropertyExifMakerNote,
                kCGImagePropertyExifBodySerialNumber].contains { exif[$0] != nil }
            || [kCGImagePropertyTIFFMake, kCGImagePropertyTIFFModel, kCGImagePropertyTIFFDateTime, kCGImagePropertyTIFFArtist,
                kCGImagePropertyTIFFImageDescription].contains { tiff[$0] != nil }
            || [kCGImagePropertyPNGAuthor, kCGImagePropertyPNGDescription, kCGImagePropertyPNGComment,
                kCGImagePropertyPNGTitle].contains { png[$0] != nil }
    }
}
