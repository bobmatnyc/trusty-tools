import AVFAudio
import Testing
@testable import VoiceMacCore

@Suite struct SoundForkTests {
    private actor Shown {
        private(set) var count = 0
        func add() { count += 1 }
    }

    /// The picture hangs from the first piece on. The recognition still gets every sample, bit for bit.
    @Test func aHangingPictureCostsTheRecognitionNothing() async throws {
        let format = try #require(AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 1))
        let buffer = try #require(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 4800))
        buffer.frameLength = 4800
        let channels = try #require(buffer.floatChannelData)
        let samples = channels[0]
        let (sound, output) = AsyncStream.makeStream(of: SoundPiece.self)
        let (gate, open) = AsyncStream.makeStream(of: Void.self)
        let shown = Shown()
        let fork = SoundFork(recognition: output) { _ in
            await shown.add()
            for await _ in gate {}
        }
        var random = SystemRandomNumberGenerator()
        var sent: [UInt32] = []
        for _ in 0..<50 {
            // The same buffer again and again, as the engine does it. All bit patterns, also the invalid ones.
            for index in 0..<4800 {
                let bits = random.next(upperBound: UInt32.max)
                samples[index] = Float(bitPattern: bits)
                sent.append(samples[index].bitPattern)
            }
            fork.send(buffer)
        }
        fork.finish()
        var received: [UInt32] = []
        for await piece in sound {
            let all = try #require(piece.buffer.floatChannelData)
            for index in 0..<Int(piece.buffer.frameLength) { received.append(all[0][index].bitPattern) }
        }
        #expect(received == sent)
        open.finish()
        await fork.drawing.value
        // One in work and two that waited.
        let count = await shown.count
        #expect((1...3).contains(count))
    }
}
