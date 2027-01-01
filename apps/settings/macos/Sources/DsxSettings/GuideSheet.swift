import DsxSettingsCore
import SwiftUI

/// Shows a guide over the settings window, and the one that follows it: the steps on the left, the open one
/// beside them, and the buttons below. Closing it leaves what is being done to go on.
struct GuideSheet: View {
    @EnvironmentObject private var model: SettingsModel
    @Environment(\.dismiss) private var dismiss
    @State private var guide: SetupGuide

    init(guide: SetupGuide) { _guide = State(initialValue: guide) }

    var body: some View {
        GuideView(guide: guide, texts: model.texts, close: { dismiss() }, follow: { guide = $0 })
            .id(guide.id)
            .frame(width: 760, height: 560)
    }
}

private struct GuideView: View {
    @ObservedObject var guide: SetupGuide
    let texts: Texts
    let close: () -> Void
    let follow: (SetupGuide) -> Void

    var body: some View {
        VStack(spacing: 0) {
            Text(guide.title).font(.headline).padding(12)
                .accessibilityAddTraits(.isHeader)
            Divider()
            HStack(alignment: .top, spacing: 0) {
                steps.frame(width: 200)
                Divider()
                ScrollView { page.frame(maxWidth: .infinity, alignment: .leading).padding(24) }
                    // The next step begins at its top.
                    .id(guide.current.id)
            }
            Divider()
            HStack {
                Button(guide.leaveText, action: close).keyboardShortcut(.cancelAction)
                Spacer()
                if guide.canGoBack { Button(texts["Guide_Back"]) { guide.back() } }
                if guide.hasNext {
                    Button(guide.nextText) { Task { await next() } }
                        .keyboardShortcut(.defaultAction)
                        .disabled(guide.isWorking)
                }
            }
            .padding(16)
        }
        .onDisappear { guide.leave() }
        .onChange(of: guide.current.id) { _ in say(texts.fill("Notice", guide.current.title, guide.current.text)) }
    }

    private func next() async {
        await guide.next()
        guard guide.isDone else { return }
        if let following = guide.following() {
            follow(following)
        } else if guide.tasks.isEmpty {
            close()
        }
    }

    private var steps: some View {
        VStack(alignment: .leading, spacing: 2) {
            ForEach(guide.steps) { step in
                let isCurrent = step === guide.current
                Button { guide.open(step) } label: {
                    Text(step.title)
                        .fontWeight(isCurrent ? .semibold : .regular)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 10).padding(.vertical, 6)
                        .background(isCurrent ? Color.accentColor.opacity(0.15) : .clear, in: RoundedRectangle(cornerRadius: 6))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(!guide.canOpen(step))
                .accessibilityAddTraits(isCurrent ? .isSelected : [])
            }
        }
        .padding(12)
    }

    @ViewBuilder private var page: some View {
        let step = guide.current
        VStack(alignment: .leading, spacing: 12) {
            Text(step.title).font(.title2).bold().accessibilityAddTraits(.isHeader)
            if guide.hasBegun {
                ForEach(guide.tasks) { TaskRow(title: $0.title, state: $0.state, text: $0.text(texts)) }
            } else {
                Words(step.text)
                if !step.note.isEmpty {
                    Label { Words(step.note) } icon: { Image(systemName: "info.circle.fill").foregroundStyle(.blue) }
                }
                Picture(rows: step.picture)
                ForEach(step.choices) { choice in
                    ChoiceRow(
                        guide: guide, choice: choice, isSingle: step.isSingle, isChosen: choice.isChosen,
                        folder: choice.folder, texts: texts)
                }
                ForEach(step.fields) { FieldRow(field: $0) }
                ForEach(guide.summary) { line in
                    LabeledContent(line.title) { Words(line.value).multilineTextAlignment(.trailing) }
                    Divider()
                }
                if let problem = guide.problem {
                    Label { Words(problem) } icon: {
                        Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.orange)
                    }
                    .onAppear { say(problem) }
                    .onChange(of: problem) { say($0) }
                }
            }
        }
    }
}

/// Boxes beside each other, and those of the next row under all of them.
private struct Picture: View {
    let rows: [[String]]

    var body: some View {
        VStack(spacing: 6) {
            ForEach(rows, id: \.self) { row in
                HStack(spacing: 6) {
                    ForEach(row, id: \.self) { name in
                        Words(name)
                            .multilineTextAlignment(.center)
                            .frame(maxWidth: .infinity)
                            .padding(10)
                            .background(.quaternary, in: RoundedRectangle(cornerRadius: 6))
                    }
                }
            }
        }
    }
}

private struct ChoiceRow: View {
    let guide: SetupGuide
    let choice: GuideChoice
    let isSingle: Bool
    // Given as values, so that the row is drawn again when they change.
    let isChosen: Bool
    let folder: String?
    let texts: Texts

    var body: some View {
        let mark = isSingle
            ? (isChosen ? "largecircle.fill.circle" : "circle")
            : (isChosen ? "checkmark.square.fill" : "square")
        Button {
            guide.choose(choice, isSingle || !isChosen)
            if choice.takesFolder {
                pickFolder(choice.title) { guide.take($0, for: choice) }
            }
        } label: {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Image(systemName: mark).foregroundStyle(isChosen ? Color.accentColor : .secondary)
                VStack(alignment: .leading, spacing: 2) {
                    HStack {
                        Text(verbatim: choice.title)
                        if choice.isRecommended {
                            Text(texts["Guide_Recommended"]).font(.caption).foregroundStyle(.secondary)
                        }
                    }
                    if !choice.text.isEmpty { Words(choice.text).font(.callout).foregroundStyle(.secondary) }
                    if let folder, isChosen {
                        Text(verbatim: folder).font(.callout).foregroundStyle(.secondary)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(10)
            .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 6))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(
            choice.isRecommended ? texts.fill("Item_Name", choice.title, texts["Guide_Recommended"]) : choice.title)
        .accessibilityHint(choice.text)
        .accessibilityValue(texts[isChosen ? "Toggle_On" : "Toggle_Off"])
        .accessibilityAddTraits(isChosen ? [.isButton, .isSelected] : .isButton)
        .accessibilityAction { guide.choose(choice, isSingle || !isChosen) }
    }
}

private struct FieldRow: View {
    @ObservedObject var field: GuideField

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(field.title)
            Group {
                if field.isSecret {
                    SecureField(field.title, text: $field.value)
                } else {
                    TextField(field.title, text: $field.value)
                }
            }
            .labelsHidden()
            .textFieldStyle(.roundedBorder)
            .frame(width: 280)
        }
    }
}

private struct TaskRow: View {
    let title: String
    let state: GuideTask.State
    let text: String

    var body: some View {
        HStack {
            RowLabel(title: title, detail: text)
            Spacer()
            switch state {
            case .waiting: EmptyView()
            case .working: ProgressView().controlSize(.small).accessibilityHidden(true)
            case .done: Image(systemName: "checkmark.circle.fill").foregroundStyle(.green).accessibilityHidden(true)
            case .failed: Image(systemName: "xmark.octagon.fill").foregroundStyle(.red).accessibilityHidden(true)
            }
        }
        .accessibilityElement(children: .combine)
        Divider()
    }
}
