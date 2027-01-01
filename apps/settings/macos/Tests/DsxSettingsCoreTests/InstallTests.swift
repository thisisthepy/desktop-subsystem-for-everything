import Combine
import XCTest

@testable import DsxSettingsCore

/// What is installed, started, moved and removed from the app, and its first settings.
@MainActor
final class InstallTests: XCTestCase {
    private let texts = Texts(
        folder: URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent("texts"),
        language: "en")

    private static func system(
        _ id: String, user: String = "", state: String = "stopped", sandbox: Bool = false, guided: Bool = false
    ) -> String {
        """
        {"id":"\(id)","name":"\(id.uppercased())","sandbox":\(sandbox),"default":false,"state":"\(state)","problem":"",\
        "options":[{"name":"default-user","switch":false,"value":"\(user)"},{"name":"boot-command","switch":false,"value":""},\
        {"name":"host-name","switch":false,"value":"\(id)"}],\
        "shares":[{"name":"drives","on":\(!sandbox)},{"name":"Documents","on":\(!sandbox)}],"folders":[],"ports":[],\
        "desktops":[{"id":"wildos-0.1","name":"Wild OS","recommended":false,"added":false,"keeps_programs":false,\
        "state":"","problem":"","notice":{"en":"A beta.","ko":"b"}}],\
        "location":"/distros/\(id)","limit":53687091200,"guided":\(guided)}
        """
    }

    private static func offer(_ id: String, isDefault: Bool, inPieces: Bool = true) -> String {
        """
        {"id":"\(id)","name":"\(id.uppercased())","default":\(isDefault),"download":209715200,\
        "in_pieces":\(inPieces),"first":\(system(id))}
        """
    }

    private static func report(guided: Bool = true, _ instances: [String], _ offered: [String] = []) -> String {
        """
        {"version":"0.1.0","unreachable":false,"instances":[\(instances.joined(separator: ","))],\
        "offered":[\(offered.joined(separator: ","))],"guided":\(guided),"offered_user":"ana"}
        """
    }

    private func model(_ subsystem: FakeSubsystem) async -> SettingsModel {
        let model = SettingsModel(
            texts: texts, subsystems: [(Kind.all[0], subsystem)], size: { "\($0 >> 20) MB" })
        let known = expectation(description: "the subsystem said what it has")
        let watch = model.$known.filter { $0 }.first().sink { _ in known.fulfill() }
        model.follow()
        await fulfillment(of: [known], timeout: 10)
        watch.cancel()
        return model
    }

    private func step(_ guide: SetupGuide, _ title: String) throws -> GuideStep {
        try XCTUnwrap(guide.steps.first { $0.title == title }, title)
    }

    private func fillIn(_ guide: SetupGuide) throws {
        for field in try step(guide, "User").fields where field.isSecret { field.value = "secret word" }
    }

    /// Goes to the last step, and does what it does.
    private func finish(_ guide: SetupGuide) async {
        while !guide.isLast {
            await guide.next()
            if let problem = guide.problem { return XCTFail(problem) }
        }
        await guide.next()
    }

    /// Waits until what was asked last is this, which another task does.
    private func wait(_ subsystem: FakeSubsystem, for count: Int) async {
        while subsystem.asked.count < count { await Task.yield() }
    }

    func test_x_fr20_dsls_guide_installs_and_does_what_was_chosen_in_the_order_it_needs() async throws {
        let subsystem = FakeSubsystem([Self.report([], [Self.offer("ubuntu", isDefault: true), Self.offer("other", isDefault: false, inPieces: false)])])
        let model = await self.model(subsystem)
        XCTAssertTrue(model.isEmpty && model.canInstall)
        let guide = try XCTUnwrap(model.newSystem(in: "/linux"))
        XCTAssertEqual(guide.steps.map(\.title), [
            "Operating system", "User", "Desktops", "Use it with this computer", "Getting features", "Check",
        ])
        XCTAssertEqual(guide.steps[0].choices.map(\.text), ["Downloads 200 MB", "Downloads 200 MB"])
        guide.choose(guide.steps[0].choices[1], true)
        XCTAssertFalse(guide.steps.contains { $0.title == "Getting features" })
        guide.choose(guide.steps[0].choices[0], true)
        try fillIn(guide)
        // Everything of this computer is chosen, as the distribution begins with it.
        let shared = try step(guide, "Use it with this computer").choices
        XCTAssertEqual(shared.map(\.isChosen), [true, true])
        guide.choose(shared[0], false)
        let desktops = try step(guide, "Desktops").choices
        XCTAssertTrue(desktops[1].text.hasSuffix("\nA beta."))
        guide.choose(desktops[1], true)
        XCTAssertFalse(desktops[0].isChosen)

        let done = Task { await finish(guide) }
        await wait(subsystem, for: 1)
        XCTAssertEqual(subsystem.asked, [["install", "--json", "--location", "/linux/ubuntu", "ubuntu"]])
        let coming = try XCTUnwrap(model.coming.first)
        XCTAssertFalse(model.isEmpty || model.canInstall)
        XCTAssertNil(coming.progress)
        subsystem.works?.yield(#"{"percent":42}"#)
        while coming.progress == nil { await Task.yield() }
        XCTAssertEqual(coming.text, "Downloading, 42% done")
        subsystem.works?.finish()
        await done.value

        XCTAssertTrue(guide.isDone)
        XCTAssertTrue(model.coming.isEmpty)
        XCTAssertEqual(Array(subsystem.asked.dropFirst()), [
            ["share", "ubuntu", "drives", "off"], ["set-up-user", "ubuntu", "ana"],
            ["desktop", "ubuntu", "add", "wildos-0.1"], ["guided", "ubuntu"], ["open-terminal", "ubuntu"],
        ])
        // The password is in none of the words.
        XCTAssertEqual(subsystem.typed, ["secret word"])
    }

    func test_x_fr20_an_install_fails_with_its_reason_is_tried_again_and_cancelled() async throws {
        let subsystem = FakeSubsystem([Self.report([], [Self.offer("ubuntu", isDefault: true)])])
        let model = await self.model(subsystem)
        let guide = try XCTUnwrap(model.newSystem())
        try fillIn(guide)
        let done = Task { await finish(guide) }
        await wait(subsystem, for: 1)
        subsystem.works?.finish(throwing: Failure("no room"))
        await done.value
        XCTAssertEqual(model.coming.first?.text, "It was not installed: no room")
        XCTAssertEqual(guide.tasks.first?.text(texts), "Failed: no room")
        // Nothing was asked of a system that is not there.
        XCTAssertTrue(guide.tasks.dropFirst().allSatisfy { $0.state == .waiting })
        XCTAssertTrue(guide.hasFailed && guide.nextText == "Try again")

        let failed = try XCTUnwrap(model.coming.first)
        let again = Task { await model.installAgain(failed) }
        await wait(subsystem, for: 2)
        let coming = try XCTUnwrap(model.coming.first)
        XCTAssertTrue(model.coming.count == 1 && coming.isInstalling)
        coming.cancel()
        await again.value
        XCTAssertTrue(model.isEmpty && model.canInstall)
        XCTAssertEqual(subsystem.asked, [["install", "--json", "ubuntu"], ["install", "--json", "ubuntu"]])
    }

    func test_l_fr11_the_guide_asks_for_a_user_that_the_distribution_takes_and_once() async throws {
        let subsystem = FakeSubsystem([Self.report([Self.system("a"), Self.system("b", user: "bo", guided: true)])])
        let model = await self.model(subsystem)
        let guide = try XCTUnwrap(model.firstGuide(of: model.items[0]))
        XCTAssertEqual(guide.current.title, "User")
        let fields = guide.current.fields
        XCTAssertEqual(fields[0].value, "ana")
        for (name, password, again, says) in [
            ("Ana", "a", "a", "A username starts with"), ("ana", "", "", "Type a password."),
            ("ana", "a", "b", "The two passwords are not the same."),
        ] {
            (fields[0].value, fields[1].value, fields[2].value) = (name, password, again)
            await guide.next()
            XCTAssertTrue(guide.problem?.hasPrefix(says) == true, says)
        }
        XCTAssertTrue(subsystem.asked.isEmpty)
        // Whoever was here before the guide was is not stopped by it, and can open it.
        XCTAssertNil(model.firstGuide(of: model.items[1]))
        let later = try XCTUnwrap(model.guideAgain(of: model.items[1]))
        XCTAssertFalse(later.steps.contains { $0.title == "User" })
    }

    func test_x_fr20_dsxs_guide_opens_once_and_for_who_has_no_system() async throws {
        let offers = [Self.offer("ubuntu", isDefault: true)]
        let subsystem = FakeSubsystem([Self.report(guided: false, [], offers)])
        let model = await self.model(subsystem)
        let guide = try XCTUnwrap(model.firstGuide())
        XCTAssertNil(model.firstGuide())
        // Nothing is there to choose that has no installer for this computer.
        XCTAssertEqual(try step(guide, "Choose systems").choices.map(\.title), ["DSL"])
        await finish(guide)
        guide.leave()
        await wait(subsystem, for: 1)
        XCTAssertEqual(subsystem.asked, [["guided"]])
        // Which Linux it is, is asked next, and nothing was downloaded until then.
        XCTAssertEqual(guide.following()?.current.title, "Operating system")

        // Somebody who updated, or has a system.
        for line in [Self.report([], offers), Self.report(guided: false, [Self.system("a")], offers)] {
            let model = await self.model(FakeSubsystem([line]))
            XCTAssertNil(model.firstGuide())
        }
    }

    func test_x_fr21_a_sandbox_says_so_first_and_begins_with_nothing_of_the_computer() async throws {
        let model = await self.model(FakeSubsystem([Self.report([Self.system("a", sandbox: true), Self.system("b")])]))
        let guide = try XCTUnwrap(model.firstGuide(of: model.items[0]))
        XCTAssertTrue(guide.current.note.hasPrefix("This is the same operating system"))
        XCTAssertFalse(try step(guide, "Use it with this computer").choices.contains(where: \.isChosen))
        XCTAssertEqual(model.firstGuide(of: model.items[1])?.current.note, "")
    }

    func test_l_fr13_l_fr15_a_system_is_started_stopped_moved_and_removed_alone() async {
        let subsystem = FakeSubsystem([Self.report([Self.system("a"), Self.system("b", state: "running")])])
        let model = await self.model(subsystem)
        let (off, on) = (model.items[0], model.items[1])
        await model.start(off)
        await model.start(on)
        await model.stop(on)
        XCTAssertEqual(off.instance.limitText, "50GB")
        await model.limit(off, to: " 50GB ")
        await model.limit(off, to: "")
        await model.move(off, to: "/linux")
        await model.backUp(off, to: "/a.tar.gz")
        await model.backUp(off, to: "/a.tar")
        await model.remove(off)
        XCTAssertEqual(subsystem.asked, [
            ["start", "a"], ["stop", "b"], ["start", "b"], ["stop", "b"], ["limit", "a", "none"],
            ["move", "a", "/linux/a"], ["export", "a", "/a.tar.gz", "--stop", "--gzip"], ["export", "a", "/a.tar", "--stop"],
            ["remove", "a"],
        ])
        // One that did not end is not started a second time.
        subsystem.refusal = "busy"
        await model.start(on)
        XCTAssertEqual(subsystem.asked.last, ["stop", "b"])
        XCTAssertTrue(model.busy.isEmpty)
    }

    func test_x_nfr2_what_a_system_takes_is_read() async throws {
        let subsystem = FakeSubsystem([Self.report([Self.system("a", state: "running")])])
        let model = await self.model(subsystem)
        subsystem.answer = """
            {"distributions":[{"disk_bytes":3221225472,\
            "memory":{"private_kb":200,"shared_kb":100,"anonymous_kb":250,"file_kb":50},\
            "desktops":[{"name":"Zorin","disk_bytes":1,"memory":null}]}]}
            """
        let answer = await model.usage(of: model.items[0])
        let usage = try XCTUnwrap(answer)
        XCTAssertEqual(usage.disk, 3_221_225_472)
        XCTAssertEqual(usage.memory?.all, 300)
        XCTAssertNil(usage.desktops[0].memory)
        subsystem.answer = "DSL 0.1.0\na A\nkernel 6.18.2-dsl\n"
        let kernel = await model.kernel(of: model.items[0])
        XCTAssertEqual(kernel, "6.18.2-dsl")
        XCTAssertEqual(subsystem.asked, [["status", "a", "--json"], ["--version"]])
    }

    func test_x_fr20_every_setting_is_on_one_page() async {
        let model = await self.model(FakeSubsystem([Self.report([Self.system("a")])]))
        let instance = model.items[0].instance
        XCTAssertEqual(instance.generalOptions.map(\.name), ["boot-command"])
        XCTAssertEqual(instance.userOptions.map(\.name), ["default-user"])
        XCTAssertEqual(instance.networkOptions.map(\.name), ["host-name"])
    }

    func test_l_fr8_the_cuda_runtime_is_a_setting_of_the_gpu() async {
        let system = Self.system("a").replacingOccurrences(of: "boot-command", with: "cuda-runtime")
        let model = await self.model(FakeSubsystem([Self.report([system])]))
        XCTAssertEqual(model.items[0].instance.gpuOptions.map(\.name), ["cuda-runtime"])
        XCTAssertTrue(model.items[0].instance.generalOptions.isEmpty)
    }

    /// The line goes in as the program's input, which ends after it; and a failure says why.
    func test_l_fr11_a_line_is_read_by_the_program_and_is_in_none_of_its_words() async throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let script = folder.appendingPathComponent(Kind.all[0].program)
        try "#!/bin/sh\necho \"$@\"\n[ \"$1\" = work ] && { echo no >&2; exit 3; }\ncat\n"
            .write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)
        let program = SubsystemProgram(folder: folder, kind: Kind.all[0], state: nil)
        let printed = try await program.run(["set-up-user", "a"], line: "a pass word")
        XCTAssertEqual(printed, "set-up-user a\na pass word\n")
        do {
            for try await line in program.work(["work"]) { XCTAssertEqual(line, "work") }
            XCTFail("a program that failed is told")
        } catch {
            XCTAssertEqual(error as? Failure, Failure("no"))
        }
    }
}
