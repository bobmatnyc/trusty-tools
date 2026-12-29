import Foundation

/// Why: in Full the wave has the whole width of the window, so buttons and words cannot stand beside it.
/// What: the head of Full, above its parts: a row for the wave from edge to edge, and below it one row for the buttons and
/// the words. Both rows are always there and have a fixed height, so nothing jumps when a recording starts.
/// A message or a kept text comes below them; what is higher than its room scrolls, so the part below keeps its own.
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
}
