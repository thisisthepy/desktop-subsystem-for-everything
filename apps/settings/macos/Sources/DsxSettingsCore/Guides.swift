import Foundation

/// The first settings: those of DSX, for who has no system yet, and those of a system of DSL. Each step asks
/// for something that can be set in the settings as well, and nothing is there that cannot be done.
@MainActor
struct Guides {
    let texts: Texts
    /// Writes a number of bytes.
    let size: (Int64) -> String

    /// What DSX is and which systems to have. No kind but DSL has an installer for macOS, so there is no other
    /// to choose. DSL's own guide follows, since which Linux it is and so what is downloaded is only known
    /// there: nothing is kept of a choice that was not made to its end.
    func ofDsx(system: @escaping (String?) -> SetupGuide?, left: @escaping () -> Void) -> SetupGuide {
        let about = GuideStep(texts["Dsx_Title"], texts["Dsx_Text"])
        about.picture = [["DSL\n" + texts["Dsx_dsl"], "DSW\n" + texts["Dsx_dsw"], "DSG\n" + texts["Dsx_dsg"]]]
        let built = GuideStep(texts["Systems_Title"], texts["Systems_Text"])
        built.picture = [
            ["GNOME", "KDE Plasma", "Android\n" + texts["Systems_Android"]], [texts["Systems_Shared"]],
            [texts["Systems_Own"]],
        ]
        let dsl = GuideChoice("DSL", texts["About_dsl"], isRecommended: true, isChosen: true)
        let choose = GuideStep(texts["Choose_Title"], texts["Choose_Text"])
        choose.choices = [dsl]
        choose.check = { dsl.isChosen ? nil : texts["Choose_Nothing"] }
        let usual = GuideChoice(texts["Place_Default"], texts["Place_DefaultText"], isRecommended: true, isChosen: true)
        let other = GuideChoice(texts["Place_Other"], texts["Place_OtherText"], takesFolder: true)
        let place = GuideStep(texts["Place_Title"], texts["Place_Text"])
        place.isSingle = true
        place.choices = [usual, other]
        place.check = { other.isChosen && other.folder == nil ? texts["Place_Nothing"] : nil }
        let guide = SetupGuide(
            texts: texts, title: texts.fill("Guide_Title", "DSX"),
            steps: [about, built, choose, place, GuideStep(texts["Guide_Check"], texts["Check_Dsx"])],
            finish: texts["Guide_Go"], tasks: { [] }, left: left)
        guide.following = { system(other.isChosen ? other.folder : nil) }
        return guide
    }

    /// A new system of DSL. Which one it is, is the first thing that is asked. `install` installs it.
    func ofNew(
        _ offers: [Offered], suggested: String, subsystem: Subsystem,
        install: @escaping @MainActor (Offered, @escaping GuideTask.Tell) async throws -> Void
    ) -> SetupGuide {
        let first = offers.firstIndex { $0.default } ?? 0
        let choices = offers.enumerated().map { at, offer in
            GuideChoice(
                offer.name, texts.fill("Install_Size", size(offer.download)), isRecommended: offer.default,
                isChosen: at == first)
        }
        let chosen = { choices.firstIndex { $0.isChosen } ?? 0 }
        let system = GuideStep(texts["Os_Title"], texts["Os_Text"])
        system.isSingle = true
        system.choices = choices
        system.note = note(of: offers[0].first)
        // Each system has questions of its own.
        let asked = offers.enumerated().map { at, offer in
            Questions(
                texts: texts, first: offer.first, inPieces: offer.inPieces, suggested: suggested,
                isAsked: { chosen() == at })
        }
        return SetupGuide(
            texts: texts, title: texts.fill("Guide_Title", "DSL"),
            steps: [system] + asked.flatMap { $0.steps } + [last], finish: texts["Start"],
            tasks: {
                let offer = offers[chosen()]
                let installs = GuideTask(texts.fill("Task_Install", offer.name)) { try await install(offer, $0) }
                return [installs] + asked[chosen()].tasks(subsystem, after: installs)
            }, left: {})
    }

    /// A system of DSL that is installed. A user who is there already is not asked for again.
    func of(_ instance: Instance, suggested: String, subsystem: Subsystem) -> SetupGuide {
        let asked = Questions(
            texts: texts, first: instance, inPieces: instance.features != nil, suggested: suggested, isAsked: { true })
        let steps = asked.steps + [last]
        steps.first(where: { $0.isNeeded() })?.note = note(of: instance)
        return SetupGuide(
            texts: texts, title: texts.fill("Guide_Title", instance.name), steps: steps, finish: texts["Start"],
            tasks: { asked.tasks(subsystem, after: nil) },
            left: { Task { try? await subsystem.run(["guided", instance.id]) } })
    }

    private var last: GuideStep { GuideStep(texts["Guide_Check"], texts["Check_Dsl"]) }

    /// That a system is a sandbox. Its own program says so, as it says what a sandbox begins with: which systems
    /// are, and what of the computer they see at first, is written there alone.
    private func note(of system: Instance) -> String { system.sandbox ? texts["Sandbox_Text"] : "" }
}

/// What is asked about one system.
@MainActor
private final class Questions {
    private struct Shared {
        let words: [String]
        let wasOn: Bool
        let choice: GuideChoice
    }

    let steps: [GuideStep]
    private let texts: Texts
    private let first: Instance
    private let name: GuideField
    private let password: GuideField
    private let again: GuideField
    private let desktops: [(Desktop?, GuideChoice)]
    private let shared: [Shared]
    private let all: GuideChoice
    private let needsUser: Bool

    init(texts: Texts, first: Instance, inPieces: Bool, suggested: String, isAsked: @escaping () -> Bool) {
        self.texts = texts
        self.first = first
        let needsUser = first.options.contains { $0.needsUser }
        self.needsUser = needsUser
        let name = GuideField(texts["User_Name"], isSecret: false, value: suggested)
        let password = GuideField(texts["User_Password"], isSecret: true)
        let again = GuideField(texts["User_PasswordAgain"], isSecret: true)
        (self.name, self.password, self.again) = (name, password, again)
        let user = GuideStep(texts["Page_User"], texts["User_GuideText"])
        user.isNeeded = { isAsked() && needsUser }
        user.fields = [name, password, again]
        user.check = {
            let typed = name.value.trimmingCharacters(in: .whitespaces)
            if typed.range(of: "^[a-z_][a-z0-9_-]{0,31}$", options: .regularExpression) == nil {
                return texts["User_BadName"]
            }
            if password.value.isEmpty { return texts["User_BadPassword"] }
            return password.value == again.value ? nil : texts["User_Differs"]
        }

        let none = GuideChoice(texts["Desk_None"], texts["Desk_NoneText"], isRecommended: true, isChosen: true)
        let others = (first.desktops ?? []).filter { !$0.added }
        let desktops = [(Desktop?.none, none)]
            + others.map { (Desktop?.some($0), GuideChoice($0.name, $0.about(texts))) }
        self.desktops = desktops
        let desk = GuideStep(texts["Desktops_Title"], texts["Desk_Text"])
        desk.isNeeded = { isAsked() && desktops.count > 1 }
        desk.isSingle = true
        desk.choices = desktops.map { $0.1 }

        // As the system's program says it begins: all of it, and of a sandbox nothing.
        let shared = first.shares.map { share in
            Shared(
                words: ["share", share.name], wasOn: share.on,
                choice: GuideChoice(texts["Share_\(share.name)"], isChosen: share.on))
        }
        self.shared = shared
        let computer = GuideStep(texts["Pc_Title"], texts["Pc_FoldersText"])
        computer.isNeeded = { isAsked() && !shared.isEmpty }
        computer.choices = shared.map { $0.choice }

        let isWhole = first.features?.offline.on == true
        let whenUsed = GuideChoice(
            texts["Bring_Use"], texts["Bring_UseText"], isRecommended: true, isChosen: !isWhole)
        let all = GuideChoice(texts["Bring_All"], texts["Bring_AllText"], isChosen: isWhole)
        self.all = all
        let bring = GuideStep(texts["Bring_Title"], texts["Bring_Text"])
        bring.isNeeded = { isAsked() && inPieces }
        bring.isSingle = true
        bring.choices = [whenUsed, all]
        steps = [user, desk, computer, bring]
    }

    /// What was chosen, as what the system's program is to do. What a start reads is before the first one that
    /// starts it.
    func tasks(_ subsystem: Subsystem, after install: GuideTask?) -> [GuideTask] {
        let (id, texts) = (first.id, self.texts)
        var tasks: [GuideTask] = []
        func add(_ title: String, _ words: [[String]], line: String? = nil) {
            tasks.append(GuideTask(title, needs: install) { _ in
                for one in words { try await subsystem.run(one, line: line) }
            })
        }
        let changed = shared.filter { $0.choice.isChosen != $0.wasOn }
        if !changed.isEmpty {
            add(texts["Pc_Title"], changed.map { [$0.words[0], id, $0.words[1], $0.choice.isChosen ? "on" : "off"] })
        }
        if needsUser {
            let user = name.value.trimmingCharacters(in: .whitespaces)
            add(texts.fill("Task_User", user), [["set-up-user", id, user]], line: password.value)
        }
        if let desktop = desktops.first(where: { $0.1.isChosen })?.0 {
            add(texts.fill("Task_Desktop", desktop.name), [["desktop", id, "add", desktop.id]])
        }
        if all.isChosen != (first.features?.offline.on == true) {
            add(texts[all.isChosen ? "Bring_All" : "Bring_Use"], [["option", id, "offline", all.isChosen ? "on" : "off"]])
        }
        let isNew = install != nil
        tasks.append(GuideTask(texts["Task_Terminal"], needs: install) { _ in
            // It was gone through before the system was there. Should this fail, it is offered once more.
            if isNew { _ = try? await subsystem.run(["guided", id]) }
            try await subsystem.run(["open-terminal", id])
        })
        return tasks
    }
}
