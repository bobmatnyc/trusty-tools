import Foundation

/// Why: in Full the wave has the whole width of the window, so buttons and words cannot stand beside it.
/// What: the head of Full, above its modes: a row for the wave from edge to edge, and below it one row for the buttons and
/// the words. Both rows are always there and have a fixed height, so nothing jumps when a recording starts.
/// Below the head stand the list of the modes at the left and the page of the chosen one at the right. A message or a kept text
/// comes above the page, so the list does not move; what is higher than its room scrolls, so the page keeps its own.
/// A meeting goes first, from the choice of the app to its end: a kept text gets only the room that the longest notice leaves.
/// Test: `FullLayoutTests`
public enum FullLayout {
    /// Room between the wave and the edges of the window.
    public static let waveEdge: CGFloat = 0
    public static let waveHeight: CGFloat = 72
    /// Room between the buttons and the edges of the window.
    public static let edge: CGFloat = 16
    /// As high as the large button.
    public static let controlsHeight: CGFloat = 52
    /// Above the wave, and between the wave and the buttons.
    public static let gap: CGFloat = 4
    public static let bottom: CGFloat = 12

    /// The frame of the wave in a window of this width, from its upper left corner.
    public static func wave(width: CGFloat) -> CGRect {
        CGRect(x: waveEdge, y: gap, width: width - 2 * waveEdge, height: waveHeight)
    }

    public static func controls(width: CGFloat) -> CGRect {
        CGRect(x: edge, y: wave(width: width).maxY + gap, width: width - 2 * edge, height: controlsHeight)
    }

    /// The height of the head without a message.
    public static let height = controls(width: 0).maxY + bottom

    /// The smallest window, without its toolbar. The page has room for the widest of its views, a sound file.
    public static let windowWidth: CGFloat = 720
    public static let windowHeight: CGFloat = 560
    /// The most that messages take. A kept text with its reason and its buttons fits.
    public static let messagesHeight: CGFloat = 180

    /// What is left for the page below the line when the messages take the most.
    public static func partHeight(window: CGFloat) -> CGFloat { window - height - messagesHeight - 1 }

    /// The slider for the glass of Mini beside two small faces.
    public static let appearanceHeight: CGFloat = 78
    /// The width of such a face.
    public static let sampleFace: CGFloat = 60

    /// The page with the longest notice before a meeting and its buttons, in the smallest window: an estimate, on the high side.
    /// A running recording with its warnings and Stop needs less.
    public static let noticeHeight: CGFloat = 296
    /// A message of the meeting below its buttons, two lines.
    public static let noticeMessageHeight: CGFloat = 44

    /// The most that messages take in a window of this height.
    public static func messagesLimit(window: CGFloat, isMeetingFirst: Bool, hasMeetingMessage: Bool) -> CGFloat {
        guard isMeetingFirst else { return messagesHeight }
        let notice = noticeHeight + (hasMeetingMessage ? noticeMessageHeight : 0)
        return min(messagesHeight, max(window - height - 1 - notice, 0))
    }

    /// The kept text itself, which scrolls. It gets lower before its buttons leave the view: 83 is for its reason, its
    /// buttons and the gaps.
    public static func keptTextHeight(limit: CGFloat) -> CGFloat { min(64, max(24, limit - 83)) }

    // MARK: The list of the modes

    /// The letters of the list. The largest is for the largest text size.
    public static let listText: ClosedRange<CGFloat> = 11...22
    public static let listEdge: CGFloat = 8
    public static let listGap: CGFloat = 2

    /// Wide enough for the longest name with its symbol. It gets wider with larger letters.
    public static func listWidth(text: CGFloat) -> CGFloat { 176 + max(text - 13, 0) * 5 }
    public static func rowHeight(text: CGFloat) -> CGFloat { text + 15 }
    public static func headingHeight(text: CGFloat) -> CGFloat { text + 17 }

    /// All rows with the heading. It is lower than the smallest window leaves, so the list never scrolls.
    public static func listHeight(text: CGFloat) -> CGFloat {
        let rows = CGFloat(FullSection.allCases.count)
        return 2 * listEdge + rows * rowHeight(text: text) + headingHeight(text: text) + rows * listGap
    }

    /// The heading in the list and the version below it.
    public static func smallText(text: CGFloat) -> CGFloat { max(text - 2, 11) }

    /// The running version in the lower left corner of a window of this height, below the list. The list is always there, it does not
    /// move, and it leaves this room free, so no mode, recording or message needs the place.
    public static func version(window: CGFloat, text: CGFloat) -> CGRect {
        let height = text + 7
        return CGRect(x: listEdge, y: window - listEdge - height, width: listWidth(text: text) - 2 * listEdge, height: height)
    }

    /// The page beside the list and the line between them.
    public static func pageWidth(window: CGFloat, text: CGFloat) -> CGFloat { window - listWidth(text: text) - 1 }
}
