extension FinalGroup {
    /// Why: the last pass puts words and borders elsewhere, and a text cut at the wrong place loses or doubles a word
    /// beside an edited segment.
    /// What: a border is safe only at one single place where the last pass has the same two words side by side. Segments
    /// without a safe border between them share a group. So each final word is in one group.
    /// Test: `FinalGroupTests`
    static func groups(of live: [LiveSegment], final words: [RollingWord]) -> [FinalGroup] {
        guard var first = live.first else { return [] }
        var groups: [FinalGroup] = [], ids = [first.segment.id], used = 0, from = 0
        for (left, right) in zip(live, live.dropFirst()) {
            // Words long before the border cannot be at it, nor at a later one.
            while from < words.count, words[from].end < left.last.start - 2 { from += 1 }
            var cuts: [Int] = [], index = max(from, used) + 1
            while index < words.count, words[index - 1].start <= left.last.end + 2 {
                if words[index - 1].isSame(as: left.last), words[index].isSame(as: right.first) { cuts.append(index) }
                index += 1
            }
            if cuts.count == 1 {
                groups.append(FinalGroup(liveIDs: ids, start: first.segment.start, end: left.segment.end,
                                         text: Array(words[used..<cuts[0]]).text))
                used = cuts[0]
                first = right
                ids = []
            }
            ids.append(right.segment.id)
        }
        groups.append(FinalGroup(liveIDs: ids, start: first.segment.start, end: live[live.count - 1].segment.end,
                                 text: Array(words[used...]).text))
        return groups
    }
}
