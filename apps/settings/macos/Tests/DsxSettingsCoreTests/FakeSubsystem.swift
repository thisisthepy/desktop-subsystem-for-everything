import Foundation

@testable import DsxSettingsCore

/// A subsystem that says what a test has it say, and keeps what it was asked.
final class FakeSubsystem: Subsystem, @unchecked Sendable {
    let lines: [String]
    var refusal: String?
    var answer = ""
    private(set) var asked: [[String]] = []
    /// What it was told besides the words.
    private(set) var typed: [String] = []
    private(set) var followed = 0
    /// What takes a while says and ends through this.
    private(set) var works: AsyncThrowingStream<String, Error>.Continuation?

    init(_ lines: [String]) { self.lines = lines }

    func run(_ words: [String], line: String?) async throws -> String {
        asked.append(words)
        if let line { typed.append(line) }
        if let refusal { throw Failure(refusal) }
        return answer
    }

    func work(_ words: [String]) -> AsyncThrowingStream<String, Error> {
        asked.append(words)
        return AsyncThrowingStream { works = $0 }
    }

    /// It says its lines and ends.
    func follow() -> AsyncThrowingStream<String, Error> {
        followed += 1
        return AsyncThrowingStream { stream in
            lines.forEach { stream.yield($0) }
            stream.finish()
        }
    }
}
