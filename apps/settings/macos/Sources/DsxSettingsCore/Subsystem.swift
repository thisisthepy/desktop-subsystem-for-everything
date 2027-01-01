import Foundation

/// A kind of system that DSX runs, any number of which may be installed. A kind that is added is
/// one more entry of `all`.
public struct Kind: Hashable, Sendable {
    public let tag: String
    public let program: String

    public static let all = [Kind(tag: "dsl", program: "dsl")]
}

/// A kind of system that is no more than its kernel yet. There is no installer of either for macOS.
public struct KernelKind: Hashable, Sendable {
    public let tag: String
    public let name: String

    public static let all = [KernelKind(tag: "dsw", name: "DSW"), KernelKind(tag: "dsg", name: "DSG")]
}

/// What went wrong, as the subsystem's program or the system says it.
public struct Failure: Error, Equatable {
    public let why: String
    public init(_ why: String) { self.why = why }

    /// What to say of any error.
    static func why(_ error: Error) -> String { (error as? Failure)?.why ?? error.localizedDescription }
}

/// A subsystem as the app speaks to it.
public protocol Subsystem: Sendable {
    /// Has it do something, and gives what it printed once it did. It throws a `Failure` with
    /// what it said. `line` is what nobody else may see, such as a password: the words a program is
    /// started with can be read by every other one.
    @discardableResult
    func run(_ words: [String], line: String?) async throws -> String
    /// Has it do something that takes a while: each line it prints of how far that is, until it did. It
    /// throws a `Failure` with what it said, and is stopped when the reader stops.
    func work(_ words: [String]) -> AsyncThrowingStream<String, Error>
    /// What it has, now and at each change, until the reader stops or the program ends.
    func follow() -> AsyncThrowingStream<String, Error>
}

extension Subsystem {
    @discardableResult
    public func run(_ words: [String]) async throws -> String { try await run(words, line: nil) }
}

/// Reads a pipe to its end on a thread of its own.
private final class Reading: @unchecked Sendable {
    let pipe = Pipe()
    private var data = Data()
    private let reading = DispatchGroup()

    func start() {
        DispatchQueue.global(qos: .userInitiated).async(group: reading) { [self] in
            data = pipe.fileHandleForReading.readDataToEndOfFile()
        }
    }

    func end() -> Data {
        reading.wait()
        return data
    }
}

/// A subsystem's own program, installed beside this app.
public struct SubsystemProgram: Subsystem {
    private let path: URL
    /// The folder of another state than the user's own.
    private let state: String?

    public init(folder: URL, kind: Kind, state: String?) {
        path = folder.appendingPathComponent(kind.program)
        self.state = state
    }

    private func process(_ words: [String]) -> Process {
        let process = Process()
        process.executableURL = path
        process.arguments = (state.map { ["--state", $0] } ?? []) + words
        return process
    }

    private func failure(_ error: Error) -> Failure {
        Failure("\(path.path): \(error.localizedDescription)")
    }

    @discardableResult
    public func run(_ words: [String], line: String?) async throws -> String {
        let process = self.process(words)
        let typed = Pipe()
        let printed = Reading()
        let said = Pipe()
        process.standardInput = typed
        process.standardOutput = printed.pipe
        process.standardError = said
        return try await withCheckedThrowingContinuation { (done: CheckedContinuation<String, Error>) in
            DispatchQueue.global(qos: .userInitiated).async {
                do {
                    try process.run()
                } catch {
                    done.resume(throwing: failure(error))
                    return
                }
                let input = typed.fileHandleForWriting
                // One that ended before it read the line says why, and does not end this app.
                _ = fcntl(input.fileDescriptor, F_SETNOSIGPIPE, 1)
                if let line { try? input.write(contentsOf: Data((line + "\n").utf8)) }
                try? input.close()
                // Both are read at once: a full pipe that nobody reads would stop the program.
                printed.start()
                let error = said.fileHandleForReading.readDataToEndOfFile()
                let output = printed.end()
                process.waitUntilExit()
                if process.terminationStatus == 0 {
                    done.resume(returning: String(decoding: output, as: UTF8.self))
                } else {
                    let why = String(decoding: error, as: UTF8.self)
                    done.resume(throwing: Failure(why.trimmingCharacters(in: .whitespacesAndNewlines)))
                }
            }
        }
    }

    public func follow() -> AsyncThrowingStream<String, Error> {
        lines(of: ["settings", "--json", "--watch"], fails: false)
    }

    public func work(_ words: [String]) -> AsyncThrowingStream<String, Error> {
        lines(of: words, fails: true)
    }

    /// Each line it prints. `fails` has one that ended with an error throw what it said.
    private func lines(of words: [String], fails: Bool) -> AsyncThrowingStream<String, Error> {
        AsyncThrowingStream { lines in
            let process = self.process(words)
            let input = Pipe()
            let output = Pipe()
            let said = Pipe()
            process.standardInput = input
            process.standardOutput = output
            if fails {
                process.standardError = said
            } else {
                process.standardError = FileHandle.nullDevice
            }
            do {
                try process.run()
            } catch {
                lines.finish(throwing: failure(error))
                return
            }
            // The program goes on until its input ends: when the reader stops, or when this app
            // is gone however that ended.
            lines.onTermination = { _ in _ = try? input.fileHandleForWriting.close() }
            Thread.detachNewThread {
                var pending = Data()
                while true {
                    let read = output.fileHandleForReading.availableData
                    if read.isEmpty { break }
                    pending.append(read)
                    while let end = pending.firstIndex(of: 0x0A) {
                        lines.yield(String(decoding: pending[pending.startIndex..<end], as: UTF8.self))
                        pending.removeSubrange(pending.startIndex...end)
                    }
                }
                let why = fails ? said.fileHandleForReading.readDataToEndOfFile() : Data()
                process.waitUntilExit()
                if fails && process.terminationStatus != 0 {
                    let text = String(decoding: why, as: UTF8.self)
                    lines.finish(throwing: Failure(text.trimmingCharacters(in: .whitespacesAndNewlines)))
                } else {
                    lines.finish()
                }
            }
        }
    }
}
