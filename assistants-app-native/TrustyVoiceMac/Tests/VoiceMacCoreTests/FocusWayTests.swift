import Testing
@testable import VoiceMacCore

struct FocusWayTests {
    @Test(arguments: [
        (7, true, .accessibility), (7, false, .accessibility),
        (1, true, .ownWindow),
        // Spotlight has the keyboard, but this app still counts as the one in front.
        (1, false, .accessibility),
        (nil, true, .accessibility), (nil, false, .accessibility)
    ] as [(Int32?, Bool, FocusWay)])
    func theOwnWayNeedsAnOwnWindowWithTheKeyboard(front: Int32?, hasKeyWindow: Bool, way: FocusWay) {
        #expect(FocusWay.choose(frontApp: front, ownApp: 1, hasKeyWindow: hasKeyWindow) == way)
    }
}
