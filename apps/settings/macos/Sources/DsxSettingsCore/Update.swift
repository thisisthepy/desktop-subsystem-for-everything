import Foundation

/// A subsystem's version, and how the app has it updated. The app never looks for an update by
/// itself.
public struct Update: Equatable, Sendable {
    /// What `update --check --json` prints.
    private struct Answer: Decodable {
        let newer: String?
        /// An update shuts something down, which may be another user's.
        let stops: Bool?
    }

    private enum Step: Equatable, Sendable {
        case unasked, checking, newest, updating
        case newer(String)
        /// What failed, by its text's key, and why.
        case failed(String, String)
    }

    public let kind: Kind
    public private(set) var version = ""
    private var step = Step.unasked
    /// Distributions run, which an update shuts down.
    private var runs = false
    /// The program said that an update shuts something down.
    private var stops = false
    private var shutsDown: Bool { runs || stops }

    init(kind: Kind) { self.kind = kind }

    public var isBusy: Bool { step == .checking || step == .updating }

    /// `DSL 0.1.0`.
    public var title: String { "\(kind.tag.uppercased()) \(version)" }

    public func text(_ texts: Texts) -> String {
        switch step {
        case .unasked: return ""
        case .checking: return texts["Update_Checking"]
        case .newest: return texts["Update_None"]
        case .updating: return texts["Update_Doing"]
        case .newer(let version):
            let newer = texts.fill("Update_New", version)
            return shutsDown ? newer + "\n" + texts["Update_Stops"] : newer
        case .failed(let what, let why): return texts.fill("Notice", texts[what], why)
        }
    }

    /// What the button does. It says so when it shuts distributions down.
    public func button(_ texts: Texts) -> String {
        switch step {
        case .newer, .updating: return texts[shutsDown ? "Update_StopDo" : "Update_Do"]
        default: return texts["Update_Check"]
        }
    }

    mutating func told(_ report: Report) {
        // What was known of another version says nothing of this one.
        if version != report.version {
            version = report.version
            step = .unasked
        }
        runs = report.unreachable || report.instances.contains { $0.state != "stopped" }
    }

    /// The words the button has the subsystem's program run, or nil while it does something.
    mutating func press() -> [String]? {
        if isBusy { return nil }
        if case .newer = step {
            step = .updating
            // Should a distribution have started meanwhile, the program refuses.
            return shutsDown ? ["update", "--stop"] : ["update"]
        }
        step = .checking
        return ["update", "--check", "--json"]
    }

    /// The program ended, with what it printed or why it failed.
    mutating func done(_ ended: Result<String, Failure>) {
        switch (step, ended) {
        case (.checking, .success(let printed)):
            do {
                let answer = try JSONDecoder().decode(Answer.self, from: Data(printed.utf8))
                step = answer.newer.map(Step.newer) ?? .newest
                stops = answer.stops ?? false
            } catch {
                step = .failed("Update_Unchecked", error.localizedDescription)
            }
        case (.checking, .failure(let failure)): step = .failed("Update_Unchecked", failure.why)
        case (.updating, .failure(let failure)): step = .failed("Update_Failed", failure.why)
        // The version that is told next says that it is installed.
        case (.updating, .success): step = .unasked
        default: break
        }
    }
}
