import Combine
import Foundation

/// A system that is being installed, or was not because of what it says.
@MainActor
public final class Installation: ObservableObject, Identifiable {
    private enum State: Equatable {
        case stopping, over
        /// How much of the download has come, in percent.
        case installing(Int)
        case failed(String)
    }

    public let kind: Kind
    public let offered: Offered
    /// The folder that the user named for systems, or nil for where they are kept.
    let folder: String?
    private let subsystem: Subsystem
    private let texts: Texts
    @Published private var state = State.installing(0)
    private var reading: Task<Void, Error>?

    init(kind: Kind, offered: Offered, folder: String?, subsystem: Subsystem, texts: Texts) {
        self.kind = kind
        self.offered = offered
        self.folder = folder
        self.subsystem = subsystem
        self.texts = texts
    }

    public var isInstalling: Bool {
        switch state {
        case .installing, .stopping: return true
        case .failed, .over: return false
        }
    }

    public var canCancel: Bool {
        if case .installing = state { return true }
        return false
    }

    public var hasFailed: Bool {
        if case .failed = state { return true }
        return false
    }

    /// How much of the download has come, from 0 to 1. Nil while nothing says how far it is: before the
    /// download, and once all has come.
    public var progress: Double? {
        if case .installing(let percent) = state, (1..<100).contains(percent) { return Double(percent) / 100 }
        return nil
    }

    public var text: String {
        switch state {
        case .installing(0): return texts["Install_Preparing"]
        case .installing(100): return texts["Install_Making"]
        case .installing(let percent): return texts.fill("Install_Coming", String(percent))
        case .stopping: return texts["Install_Stopping"]
        case .failed(let why): return texts.fill("Notice", texts["Install_Failed"], why)
        case .over: return ""
        }
    }

    /// Installs it, and hands `told` how far it is. It throws why it was not; one that was stopped was not.
    func run(_ told: @escaping GuideTask.Tell) async throws {
        state = .installing(0)
        told(text)
        var words = ["install", "--json"]
        if let folder { words += ["--location", offered.first.place(in: folder)] }
        let lines = subsystem.work(words + [offered.id])
        // The program ends once nobody reads its lines any more, which is how it is stopped.
        let reading = Task { @MainActor [weak self] in
            for try await line in lines {
                guard let self, self.canCancel, let percent = Installation.percent(line) else { continue }
                self.state = .installing(percent)
                told(self.text)
            }
        }
        self.reading = reading
        let ended = await reading.result
        self.reading = nil
        if reading.isCancelled {
            state = .over
            throw Failure(texts["Install_Stopped"])
        }
        if case .failure(let error) = ended {
            let why = Failure.why(error)
            state = .failed(why)
            throw Failure(why)
        }
        state = .over
    }

    /// Stops it. What has come is kept for the next one.
    public func cancel() {
        guard canCancel else { return }
        state = .stopping
        reading?.cancel()
    }

    private struct Line: Decodable { let percent: Int }

    /// Nil for a line that says nothing of how far it is, which changes nothing of what is shown.
    private static func percent(_ line: String) -> Int? {
        try? JSONDecoder().decode(Line.self, from: Data(line.utf8)).percent
    }
}
