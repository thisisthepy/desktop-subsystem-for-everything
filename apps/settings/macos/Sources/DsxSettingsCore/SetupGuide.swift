import Combine
import Foundation

/// The first settings of something, step by step: the last step sums up what was chosen, and then all of it
/// is done, one thing after the other. It opens once by itself, can be left at any time, and is opened again
/// from the settings.
@MainActor
public final class SetupGuide: ObservableObject, Identifiable {
    private let texts: Texts
    private let all: [GuideStep]
    private let finish: String
    private let makeTasks: () -> [GuideTask]
    private let left: () -> Void
    private var furthest = 0
    private var isLeft = false

    public let title: String
    public private(set) var current: GuideStep
    /// Why the step cannot be left as it is, or nil.
    public private(set) var problem: String?
    public private(set) var tasks: [GuideTask] = []
    /// What was chosen is being done, or was.
    public private(set) var hasBegun = false
    public private(set) var isWorking = false
    /// What comes after it once all is done.
    public var following: () -> SetupGuide? = { nil }

    /// `finish` is what the last button says, `tasks` gives what is to be done by then, and `left` hears once
    /// that the guide need not open by itself again.
    public init(
        texts: Texts, title: String, steps: [GuideStep], finish: String, tasks: @escaping () -> [GuideTask],
        left: @escaping () -> Void
    ) {
        self.texts = texts
        self.title = title
        self.finish = finish
        self.left = left
        all = steps
        makeTasks = tasks
        current = steps.first { $0.isNeeded() } ?? steps[0]
    }

    /// The steps there are for what was chosen so far.
    public var steps: [GuideStep] { all.filter { $0.isNeeded() } }
    private var at: Int { steps.firstIndex { $0 === current } ?? 0 }
    public var isLast: Bool { at == steps.count - 1 }
    public var isDone: Bool { hasBegun && !isWorking && tasks.allSatisfy { $0.state == .done } }
    public var hasFailed: Bool { hasBegun && !isWorking && !isDone }
    public var canGoBack: Bool { !hasBegun && at > 0 }
    public var hasNext: Bool { !hasBegun || hasFailed }
    public var nextText: String {
        if hasFailed { return texts["Guide_Retry"] }
        return isLast ? finish : texts["Guide_Next"]
    }
    public var leaveText: String { texts[hasBegun ? "Guide_Close" : "Guide_Later"] }

    /// A step and what was chosen in it.
    public struct Line: Identifiable {
        public let title: String
        public let value: String
        public var id: String { title }
    }

    /// What was chosen in each step before the last one.
    public var summary: [Line] {
        guard isLast, !hasBegun else { return [] }
        return steps.dropLast().filter { $0.hasAnswer }.map { Line(title: $0.title, value: $0.answer(texts)) }
    }

    /// Whether a step was reached, and can be opened again.
    public func canOpen(_ step: GuideStep) -> Bool {
        guard !hasBegun, let place = steps.firstIndex(where: { $0 === step }) else { return false }
        return place <= furthest
    }

    public func open(_ step: GuideStep) {
        if canOpen(step) { go(to: step) }
    }

    public func back() {
        if canGoBack { go(to: steps[at - 1]) }
    }

    private func go(to step: GuideStep) {
        objectWillChange.send()
        current = step
        problem = nil
        furthest = max(furthest, at)
    }

    public func choose(_ choice: GuideChoice, _ on: Bool) {
        objectWillChange.send()
        if let step = all.first(where: { step in step.choices.contains { $0 === choice } }), step.isSingle {
            for other in step.choices { other.isChosen = other === choice }
        } else {
            choice.isChosen = on
        }
    }

    public func take(_ folder: String, for choice: GuideChoice) {
        objectWillChange.send()
        choice.folder = folder
    }

    /// Goes to the next step, or does what was chosen, or what of it failed.
    public func next() async {
        if isWorking || isDone { return }
        if !hasBegun {
            if let why = current.check() {
                objectWillChange.send()
                problem = why
                return
            }
            if !isLast {
                go(to: steps[at + 1])
                return
            }
            objectWillChange.send()
            tasks = makeTasks()
            hasBegun = true
            leave()
        }
        objectWillChange.send()
        isWorking = true
        for task in tasks where task.state != .done {
            await task.run { [weak self] in self?.objectWillChange.send() }
        }
        objectWillChange.send()
        isWorking = false
    }

    /// The user closed it or went through it. What is being done goes on.
    public func leave() {
        if !isLeft {
            isLeft = true
            left()
        }
    }
}

/// A step of a guide: what it is about, and what is chosen or typed there.
@MainActor
public final class GuideStep: Identifiable {
    public let title: String
    public let text: String
    /// Something to know before anything is answered.
    public var note = ""
    /// Whether what was chosen before leaves anything to be asked here.
    public var isNeeded: () -> Bool = { true }
    /// Boxes that stand for things, row by row. Those of the next row reach over all of these.
    public var picture: [[String]] = []
    /// One of the choices is chosen, and not any number of them.
    public var isSingle = false
    public var choices: [GuideChoice] = []
    public var fields: [GuideField] = []
    /// Why it cannot be left as it is, or nil.
    public var check: () -> String? = { nil }

    public init(_ title: String, _ text: String) {
        self.title = title
        self.text = text
    }

    public var hasAnswer: Bool { !choices.isEmpty || !fields.isEmpty }

    /// What was chosen here, in a line.
    public func answer(_ texts: Texts) -> String {
        let chosen = choices.filter { $0.isChosen }.map { $0.folder ?? $0.title }
        let typed = fields.filter { !$0.isSecret }.map { $0.value.trimmingCharacters(in: .whitespaces) }
        let all = chosen + typed
        return all.isEmpty ? texts["Guide_None"] : ListFormatter.localizedString(byJoining: all)
    }
}

/// Something that is chosen or not.
@MainActor
public final class GuideChoice: Identifiable {
    public let title: String
    public let text: String
    public let isRecommended: Bool
    public internal(set) var isChosen: Bool
    /// The user is asked for a folder when it is chosen.
    public let takesFolder: Bool
    /// The folder that the user named, or nil.
    public internal(set) var folder: String?

    public init(
        _ title: String, _ text: String = "", isRecommended: Bool = false, isChosen: Bool = false,
        takesFolder: Bool = false
    ) {
        self.title = title
        self.text = text
        self.isRecommended = isRecommended
        self.isChosen = isChosen
        self.takesFolder = takesFolder
    }
}

/// Something that is typed. What is typed as a secret is shown nowhere.
@MainActor
public final class GuideField: ObservableObject, Identifiable {
    public let title: String
    public let isSecret: Bool
    @Published public var value: String

    public init(_ title: String, isSecret: Bool, value: String = "") {
        self.title = title
        self.isSecret = isSecret
        self.value = value
    }
}

/// Something that is done once all was chosen.
@MainActor
public final class GuideTask: Identifiable {
    public enum State: Equatable {
        case waiting, working, done
        case failed(String)
    }

    /// Takes how far it is.
    public typealias Tell = @MainActor (String) -> Void

    public let title: String
    public private(set) var state = State.waiting
    /// What it says of how far it is, beside that it works.
    private var detail = ""
    /// What has to be done before.
    private let needs: GuideTask?
    /// It throws why it was not done.
    private let work: @MainActor (@escaping Tell) async throws -> Void

    public init(
        _ title: String, needs: GuideTask? = nil, work: @escaping @MainActor (@escaping Tell) async throws -> Void
    ) {
        self.title = title
        self.needs = needs
        self.work = work
    }

    public func text(_ texts: Texts) -> String {
        switch state {
        case .waiting: return texts["Guide_Waiting"]
        case .working: return detail.isEmpty ? texts["Guide_Working"] : detail
        case .done: return texts["Guide_Done"]
        case .failed(let why): return texts.fill("Notice", texts["Guide_Failed"], why)
        }
    }

    func run(_ changed: @escaping @MainActor () -> Void) async {
        // It waits: the one that failed says why.
        if let needs, needs.state != .done { return }
        changed()
        detail = ""
        state = .working
        let ended: State
        do {
            try await work { [weak self] text in
                changed()
                self?.detail = text
            }
            ended = .done
        } catch {
            ended = .failed(Failure.why(error))
        }
        changed()
        state = ended
    }
}
