import AppKit
import Testing
@testable import VoiceMacCore

@MainActor struct TextInsertionTests {
    let mac = FakeMac(), permissions = FakePermissions()

    private func insert(_ text: String = "new", into target: Field? = nil) async -> Reason? {
        let insertion = TextInsertion(focus: mac, clipboard: mac, pasteKey: mac, permissions: permissions,
                                      pause: { _ in await Task.yield() })
        return await insertion.insert(text, into: target ?? mac.focusedField())
    }

    @Test func theClipboardComesBackWithAllTypes() async {
        #expect(await insert() == nil)
        #expect(mac.fields[1]?.text == "new")
        #expect(mac.hasOldClipboard)
        #expect(mac.transient == ["new"])
    }

    @Test func aClipboardChangedBySomebodyElseStays() async {
        mac.whenPressed = { [mac] in mac.put([[("public.utf8-plain-text", Data("theirs".utf8))]]) }
        #expect(await insert() == nil)
        #expect(mac.clipboardText == "theirs")
    }

    @Test func aSecureFieldGetsNothing() async {
        mac.fields[1]?.isSecure = true
        #expect(await insert() == .secureField)
        #expect(mac.presses == 0)
        #expect(mac.changeCount == 5)
    }

    @Test func aFieldThatBecameSecureGetsNothing() async {
        let target = mac.focusedField()
        mac.fields[1]?.isSecure = true
        #expect(await insert(into: target) == .secureField)
        #expect(mac.presses == 0)
    }

    @Test func aFocusMoveWhileTheClipboardIsReadStopsTheInsertion() async {
        mac.whenRead = { [mac] in mac.focused = 2 }
        #expect(await insert() == .focusMoved)
        #expect(mac.presses == 0)
        #expect(mac.hasOldClipboard)
    }

    @Test func aFocusMoveAfterTheClipboardWasWrittenStopsTheInsertion() async {
        mac.fields[2]?.isSecure = true
        mac.whenWritten = { [mac] in mac.focused = 2 }
        #expect(await insert() == .secureField)
        #expect(mac.presses == 0)
        #expect(mac.hasOldClipboard)
    }

    /// An app that is busy gives no answer to the first look, or to the one before the key press (`isLast`).
    private func leaveLooksEmpty(_ count: Int, isLast: Bool) {
        mac.looks = 0
        if isLast { mac.whenWritten = { [mac] in mac.emptyLooks = count } } else { mac.emptyLooks = count }
    }

    @Test(arguments: [false, true]) func aLookThatFailsBeforeThePasteIsRepeated(isLast: Bool) async {
        let target = mac.focusedField()
        leaveLooksEmpty(3, isLast: isLast)
        #expect(await insert(into: target) == nil)
        #expect(mac.fields[1]?.text == "new")
        #expect(mac.presses == 1)
        #expect(mac.transient == ["new"])
        #expect(mac.hasOldClipboard)
    }

    @Test(arguments: [false, true]) func aFieldThatStaysUnreadableIsHeldWithoutAPaste(isLast: Bool) async {
        let target = mac.focusedField()
        leaveLooksEmpty(1_000, isLast: isLast)
        #expect(await insert(into: target) == .focusMoved)
        #expect(mac.looks > 2 && mac.looks <= 22, "asked again, and not for ever")
        #expect(mac.presses == 0)
        #expect(mac.hasOldClipboard)
    }

    @Test(arguments: [false, true]) func anotherFieldAfterAFailedLookIsHeld(isLast: Bool) async {
        let target = mac.focusedField()
        leaveLooksEmpty(1, isLast: isLast)
        let insertion = TextInsertion(focus: mac, clipboard: mac, pasteKey: mac, permissions: permissions,
                                      pause: { [mac] _ in mac.focused = 2 })
        #expect(await insertion.insert("new", into: target) == .focusMoved)
        #expect(mac.looks == (isLast ? 3 : 2), "the other field ends the search")
        #expect(mac.presses == 0)
        #expect(mac.hasOldClipboard)
    }

    @Test(arguments: [false, true]) func aSecureFieldAfterAFailedLookGetsNothing(isLast: Bool) async {
        let target = mac.focusedField()
        mac.fields[2]?.isSecure = true
        leaveLooksEmpty(1, isLast: isLast)
        let insertion = TextInsertion(focus: mac, clipboard: mac, pasteKey: mac, permissions: permissions,
                                      pause: { [mac] _ in mac.focused = 2 })
        #expect(await insertion.insert("new", into: target) == .secureField)
        #expect(mac.presses == 0)
        #expect(mac.hasOldClipboard)
    }

    /// The clipboard no longer has our text then, so Command-V would paste theirs.
    @Test func aCopyByAnotherAppWhileTheFieldIsAskedAgainIsKept() async {
        let target = mac.focusedField()
        leaveLooksEmpty(1, isLast: true)
        let insertion = TextInsertion(focus: mac, clipboard: mac, pasteKey: mac, permissions: permissions,
                                      pause: { [mac] _ in mac.put([[("public.utf8-plain-text", Data("theirs".utf8))]]) })
        #expect(await insertion.insert("new", into: target) == .clipboardUnreadable)
        #expect(mac.presses == 0)
        #expect(mac.clipboardText == "theirs")
    }

    @Test func aCopyMadeJustBeforeTheInsertionIsKept() async {
        mac.afterRead = { [mac] in mac.put([[("public.utf8-plain-text", Data("theirs".utf8))]]) }
        #expect(await insert() == .clipboardUnreadable)
        #expect(mac.presses == 0)
        #expect(mac.clipboardText == "theirs")
    }

    @Test func withoutAccessibilityNothingIsTouched() async {
        permissions.accessibility = false
        #expect(await insert() == .accessibilityMissing)
        #expect(mac.presses == 0)
        #expect(mac.changeCount == 5)
    }

    @Test func withoutATextFieldNothingIsInserted() async {
        mac.fields[1]?.isEditable = false
        #expect(await insert() == .noField)
        mac.focused = nil
        #expect(await insert() == .noField)
        #expect(mac.presses == 0)
    }

    @Test func aClipboardThatCannotBeSavedIsNotTouched() async {
        mac.isReadable = false
        #expect(await insert() == .clipboardUnreadable)
        #expect(mac.presses == 0)
        #expect(mac.hasOldClipboard)
    }

    @Test func aRefusedKeyRestoresTheClipboard() async {
        mac.acceptsKey = false
        #expect(await insert() == .pasteFailed)
        #expect(mac.hasOldClipboard)
    }

    @Test func anInsertionWithoutAnswerIsNeverRepeated() async {
        mac.ignoresPaste = true
        #expect(await insert() == .unconfirmed)
        #expect(mac.presses == 1)
        #expect(mac.hasOldClipboard)
        mac.ignoresPaste = false
        mac.fields[1]?.isReadable = false
        #expect(await insert() == .unconfirmed)
        #expect(mac.presses == 2)
        #expect(mac.fields[1]?.text == "new")
    }

    @Test func lineBreaksAreNeverInserted() {
        #expect(singleLine(" one\ntwo\r\n\u{2028}three\u{3}  four\t") == "one two three four")
    }

    @Test func allTypesOfAllItemsComeBack() throws {
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let clipboard = PasteboardClipboard(board)
        let first = NSPasteboardItem(), second = NSPasteboardItem()
        first.setString("old", forType: .string)
        first.setData(Data([7, 8]), forType: .init("com.example.private"))
        second.setData(Data([1, 2, 3]), forType: .png)
        board.clearContents()
        #expect(board.writeObjects([first, second]))
        let old = try #require(clipboard.content())
        #expect(clipboard.writeTransient("new"))
        #expect(board.string(forType: .string) == "new")
        clipboard.restore(old)
        let items = try #require(board.pasteboardItems)
        #expect(items.count == 2)
        #expect(items[0].string(forType: .string) == "old")
        #expect(items[0].data(forType: .init("com.example.private")) == Data([7, 8]))
        #expect(items[1].data(forType: .png) == Data([1, 2, 3]))
        #expect(!(board.types ?? []).contains(PasteboardClipboard.transientType))
    }

    /// The transient marker is an empty type; it must not count as unreadable.
    @Test func dictationWorksAfterCopyAndAfterAnEarlierDictation() async {
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let clipboard = PasteboardClipboard(board)
        let insertion = TextInsertion(focus: mac, clipboard: clipboard, pasteKey: mac, permissions: permissions,
                                      pause: { _ in await Task.yield() })
        #expect(clipboard.writeTransient("copied"))
        for _ in 0..<2 {
            #expect(await insertion.insert("new", into: mac.focusedField()) == nil)
            #expect(board.string(forType: .string) == "copied")
        }
        #expect(mac.presses == 2)
    }

    @Test func theTextIsMarkedAsTransient() {
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        #expect(PasteboardClipboard(board).writeTransient("new"))
        #expect((board.types ?? []).contains(PasteboardClipboard.transientType))
    }
}
