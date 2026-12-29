import SwiftUI

/// The part of an entry's relations that is drawn (#14439).
///
/// Why: an entry can have several hundred relations; more than a few dozen on one page cannot be read.
/// What: the loaded relations in groups of one label and direction, `most` of them at most. Each group gets one in turn, first
/// of one direction, then of the other, so that neither a large group nor many labels push the others out. `hidden` counts all others, also those that are not loaded.
/// Test: `PhoneOKGGraphTests`.
struct OKGGraph: Equatable {
    struct Node: Equatable, Identifiable { let id: Int; let link: OKGLink }
    struct Group: Equatable, Identifiable {
        let label: String
        let incoming: Bool
        var nodes: [Node] = []
        var id: String { (incoming ? "in " : "out ") + label }
    }
    static let most = 24

    let groups: [Group]
    let hidden: Int

    var outgoing: [Group] { groups.filter { !$0.incoming } }
    var incoming: [Group] { groups.filter(\.incoming) }
    var drawn: Int { groups.reduce(0) { $0 + $1.nodes.count } }

    /// `total` is the count of the Mac.
    init(_ links: [OKGLink], total: Int) {
        var all: [Group] = [], place: [String: Int] = [:]
        for (at, link) in links.enumerated() {
            let empty = Group(label: link.label, incoming: link.incoming)
            let group = place[empty.id] ?? all.count
            if group == all.count { all.append(empty) }
            place[empty.id] = group
            all[group].nodes.append(Node(id: at, link: link))
        }
        // The first group of each direction, then the second of each, and so on.
        let ranks = all.indices.map { at in all[..<at].filter { $0.incoming == all[at].incoming }.count }
        let order = all.indices.sorted { (ranks[$0], $0) < (ranks[$1], $1) }
        var shares = all.map { _ in 0 }, left = min(Self.most, links.count)
        while left > 0 {
            for group in order where left > 0 && shares[group] < all[group].nodes.count {
                shares[group] += 1
                left -= 1
            }
        }
        for group in all.indices { all[group].nodes = Array(all[group].nodes.prefix(shares[group])) }
        groups = all.filter { !$0.nodes.isEmpty }
        hidden = max(0, max(total, links.count) - min(Self.most, links.count))
    }

    var hiddenText: String? {
        guard hidden > 0 else { return nil }
        return (drawn == 1 ? "1 relation is drawn." : "\(drawn) relations are drawn.") + (hidden == 1 ? " 1 more is not drawn." : " \(hidden.formatted()) more are not drawn.")
    }
}

extension OKGLink {
    /// The other entry holds the link.
    var incoming: Bool { direction == "in" }
    var name: String { OKGWords.name(label) }

    /// Why no single entry stands at the end of the link.
    var missing: String? {
        guard entry == nil else { return nil }
        return candidates_total > 0 ? "\(candidates_total) entries have this name" : "There is no entry with this name."
    }

    /// For VoiceOver: relation, direction, entry.
    var spoken: String {
        let end = entry.map { $0.title + ", " + OKGWords.type($0.type) } ?? link + ", " + (missing ?? "")
        return name + (incoming ? ", from " : ", to ") + end
    }
}

/// What a line of the graph can begin or end at.
enum OKGSpot: Hashable { case centre, group(String), node(Int) }

/// One line of the graph. Its arrow stands where the relation points to: for an incoming one that is the side of the centre.
/// Test: `PhoneOKGGraphTests.testEveryArrowPointsWhereTheRelationPoints`.
struct OKGWire: Equatable {
    let path: Path
    let tip: CGPoint
    /// The direction of the arrow, one point long.
    let heading: CGVector

    var arrow: Path {
        let back = CGPoint(x: tip.x - heading.dx * 9, y: tip.y - heading.dy * 9)
        return Path { path in
            path.move(to: tip)
            path.addLine(to: CGPoint(x: back.x - heading.dy * 5, y: back.y + heading.dx * 5))
            path.addLine(to: CGPoint(x: back.x + heading.dy * 5, y: back.y - heading.dx * 5))
            path.closeSubpath()
        }
    }

    /// `wide`: the incoming ones stand at the left of the centre, the outgoing at its right. Else both stand under it.
    static func all(_ graph: OKGGraph, _ frames: [OKGSpot: CGRect], wide: Bool) -> [OKGWire] {
        guard let centre = frames[.centre] else { return [] }
        return graph.groups.flatMap { group -> [OKGWire] in
            guard let chip = frames[.group(group.id)] else { return [] }
            let ends = group.nodes.compactMap { frames[.node($0.id)] }
            return [wide ? side(centre, chip, incoming: group.incoming) : under(centre, chip, incoming: group.incoming)]
                + ends.map { branch(chip, $0, incoming: group.incoming, mirrored: wide && group.incoming) }
        }
    }

    private static func side(_ centre: CGRect, _ chip: CGRect, incoming: Bool) -> OKGWire {
        let from = incoming ? CGPoint(x: chip.maxX, y: chip.midY) : CGPoint(x: centre.maxX, y: centre.midY)
        let to = incoming ? CGPoint(x: centre.minX, y: centre.midY) : CGPoint(x: chip.minX, y: chip.midY)
        let half = (from.x + to.x) / 2
        return OKGWire(path: Path { path in
            path.move(to: from)
            path.addCurve(to: to, control1: CGPoint(x: half, y: from.y), control2: CGPoint(x: half, y: to.y))
        }, tip: to, heading: CGVector(dx: 1, dy: 0))
    }

    /// Two lines down the leading edge, one for each direction.
    private static func under(_ centre: CGRect, _ chip: CGRect, incoming: Bool) -> OKGWire {
        let x = centre.minX + (incoming ? 8 : 24)
        let top = CGPoint(x: x, y: centre.maxY), end = CGPoint(x: chip.minX, y: chip.midY)
        return OKGWire(path: corner(top, CGPoint(x: x, y: end.y), end), tip: incoming ? top : end,
                       heading: incoming ? CGVector(dx: 0, dy: -1) : CGVector(dx: 1, dy: 0))
    }

    private static func branch(_ chip: CGRect, _ node: CGRect, incoming: Bool, mirrored: Bool) -> OKGWire {
        let x = mirrored ? chip.maxX - 10 : chip.minX + 10
        let top = CGPoint(x: x, y: chip.maxY), end = CGPoint(x: mirrored ? node.maxX : node.minX, y: node.midY)
        return OKGWire(path: corner(top, CGPoint(x: x, y: end.y), end), tip: incoming ? top : end,
                       heading: incoming ? CGVector(dx: 0, dy: -1) : CGVector(dx: 1, dy: 0))
    }

    private static func corner(_ a: CGPoint, _ b: CGPoint, _ c: CGPoint) -> Path {
        Path { path in
            path.move(to: a)
            path.addLine(to: b)
            path.addLine(to: c)
        }
    }
}
