import Foundation

/// Why: in Full the wave has the whole width of the window, so buttons and words cannot stand beside it.
/// What: the head of Full, above its parts: a row for the wave from edge to edge, and below it one row for the buttons and
/// the words. Both rows are always there and have a fixed height, so nothing jumps when a recording starts.
/// A message or a kept text comes below them; what is higher than its room scrolls, so the part below keeps its own.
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

    /// The smallest window, without its toolbar.
    public static let windowHeight: CGFloat = 560
    /// The most that messages take. A kept text with its reason and its buttons fits.
    public static let messagesHeight: CGFloat = 180

    /// What is left for the part below the line when the messages take the most.
    public static func partHeight(window: CGFloat) -> CGFloat { window - height - messagesHeight - 1 }

    /// The slider for the glass of Mini beside two small faces.
    public static let appearanceHeight: CGFloat = 78
    /// The width of such a face.
    public static let sampleFace: CGFloat = 60

    /// The Beta section with the longest notice before a meeting and its buttons: an estimate, on the high side.
    /// A running recording with its warnings and Stop needs less.
    public static let noticeHeight: CGFloat = 317
    /// A message of the meeting below its buttons, two lines.
    public static let noticeMessageHeight: CGFloat = 44

    /// The most that messages take in a window of this height.
    public static func messagesLimit(window: CGFloat, isMeetingFirst: Bool, hasMeetingMessage: Bool) -> CGFloat {
        guard isMeetingFirst else { return messagesHeight }
        let notice = noticeHeight + (hasMeetingMessage ? noticeMessageHeight : 0)
        return min(messagesHeight, max(window - height - 1 - notice, 0))
    }

    /// The kept text itself, which scrolls. It gets lower before its buttons leave the view: 73 is for its reason, its
    /// buttons and the gaps.
    public static func keptTextHeight(limit: CGFloat) -> CGFloat { min(64, max(24, limit - 73)) }
}
