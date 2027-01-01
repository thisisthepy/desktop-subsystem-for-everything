using System.Collections.ObjectModel;
using System.Globalization;

namespace Dsx.Settings.Core;

/// <summary>The first settings of something, step by step: the last step sums up what was chosen, and then
/// all of it is done, one thing after the other. It opens once by itself, can be left at any time, and is
/// opened again from the settings. A settings app fills it with its own steps, and GuideWindow shows
/// it.</summary>
public sealed class SetupGuide : Shown
{
    private readonly ITextSource _text;
    private readonly IReadOnlyList<GuideStep> _all;
    private readonly Func<IReadOnlyList<GuideTask>> _tasks;
    private readonly string _finish;
    private readonly Action _left;
    private int _furthest;
    private bool _isLeft;

    /// <summary><paramref name="finish"/> is what the last button says, <paramref name="tasks"/> gives what
    /// is to be done by then, and <paramref name="left"/> hears once that the guide need not open by itself
    /// again.</summary>
    public SetupGuide(ITextSource text, string title, IReadOnlyList<GuideStep> steps, string finish,
        Func<IReadOnlyList<GuideTask>> tasks, Action left)
    {
        _text = text;
        _all = steps;
        _tasks = tasks;
        _finish = finish;
        _left = left;
        Title = title;
        Current = Steps[0];
        foreach (var step in steps)
        {
            step.PropertyChanged += (_, _) => Changed();
        }
    }

    public string Title { get; }

    /// <summary>The steps there are for what was chosen so far.</summary>
    public IReadOnlyList<GuideStep> Steps => _all.Where(step => step.IsNeeded()).ToList();
    public GuideStep Current { get; private set; }
    private int At => Steps.ToList().IndexOf(Current);
    public bool IsLast => At == Steps.Count - 1;

    /// <summary>The steps as the list beside them shows them. One that was not reached cannot be
    /// opened.</summary>
    public IReadOnlyList<Entry> Entries =>
        Steps.Select((step, at) => new Entry(step, step == Current, at <= _furthest && !HasBegun)).ToList();

    public sealed record Entry(GuideStep Step, bool IsCurrent, bool CanOpen)
    {
        public string Title => Step.Title;
    }

    /// <summary>What was chosen in each step before the last one.</summary>
    public IReadOnlyList<Line> Summary => IsLast && !HasBegun
        ? Steps.Take(At).Where(step => step.HasAnswer).Select(step => new Line(step.Title, step.Answer(_text))).ToList()
        : Array.Empty<Line>();

    public sealed record Line(string Title, string Value);

    /// <summary>Why the step cannot be left as it is, or null.</summary>
    public string? Problem { get; private set; }
    public bool HasProblem => Problem is not null;

    public ObservableCollection<GuideTask> Tasks { get; } = new();

    /// <summary>What was chosen is being done, or was.</summary>
    public bool HasBegun { get; private set; }
    public bool IsWorking { get; private set; }
    public bool IsDone => HasBegun && !IsWorking && Tasks.All(task => task.IsDone);
    public bool HasFailed => HasBegun && !IsWorking && !IsDone;
    public bool IsChoosing => !HasBegun;
    public bool CanGoBack => IsChoosing && At > 0;
    public string NextText => HasFailed ? _text.Get("Guide_Retry") : IsLast ? _finish : _text.Get("Guide_Next");
    public bool HasNext => IsChoosing || HasFailed;
    public string LeaveText => _text.Get(IsChoosing ? "Guide_Later" : "Guide_Close");

    /// <summary>What comes after it once all is done, or null.</summary>
    public Func<SetupGuide?>? Following { get; init; }

    public void Open(GuideStep step)
    {
        if (Entries.Any(entry => entry.Step == step && entry.CanOpen))
        {
            To(step);
        }
    }

    public void Back()
    {
        if (CanGoBack)
        {
            To(Steps[At - 1]);
        }
    }

    private void To(GuideStep step)
    {
        Current = step;
        Problem = null;
        _furthest = Math.Max(_furthest, At);
        Changed();
    }

    /// <summary>Goes to the next step, or does what was chosen, or what of it failed.</summary>
    public async Task NextAsync()
    {
        if (IsWorking || IsDone)
        {
            return;
        }
        if (!HasBegun)
        {
            Problem = Current.Check();
            if (HasProblem)
            {
                Changed();
                return;
            }
            if (!IsLast)
            {
                To(Steps[At + 1]);
                return;
            }
            foreach (var task in _tasks())
            {
                Tasks.Add(task);
            }
            HasBegun = true;
            Leave();
        }
        IsWorking = true;
        Changed();
        foreach (var task in Tasks.Where(task => !task.IsDone).ToList())
        {
            await task.RunAsync();
        }
        IsWorking = false;
        Changed();
    }

    /// <summary>The user closed it or went through it. What is being done goes on.</summary>
    public void Leave()
    {
        if (!_isLeft)
        {
            _isLeft = true;
            _left();
        }
    }
}

/// <summary>A step of a guide: what it is about, and what is chosen or typed there.</summary>
public sealed class GuideStep : Shown
{
    public GuideStep(string title, string text)
    {
        Title = title;
        Text = text;
    }

    public string Title { get; }
    public string Text { get; }

    /// <summary>Something to know before anything is answered, or an empty text.</summary>
    public string Note { get; set; } = "";
    public bool HasNote => Note.Length > 0;

    /// <summary>Whether what was chosen before leaves anything to be asked here.</summary>
    public Func<bool> IsNeeded { get; init; } = () => true;

    /// <summary>Boxes that stand for things and how they belong together, row by row.</summary>
    public IReadOnlyList<GuideBoxes> Picture { get; init; } = Array.Empty<GuideBoxes>();

    /// <summary>One of the choices is chosen, and not any number of them.</summary>
    public bool IsSingle { get; init; }
    public IReadOnlyList<GuideChoice> Choices { get; init; } = Array.Empty<GuideChoice>();
    public IReadOnlyList<GuideField> Fields { get; init; } = Array.Empty<GuideField>();

    /// <summary>Why it cannot be left as it is, or null.</summary>
    public Func<string?> Check { get; init; } = () => null;

    public IEnumerable<GuideChoice> Chosen => Choices.Where(choice => choice.IsChosen);
    public bool HasAnswer => Choices.Count > 0 || Fields.Count > 0;

    /// <summary>What was chosen here, in a line.</summary>
    public string Answer(ITextSource text)
    {
        var all = Chosen.Select(choice => choice.Folder ?? choice.Title)
            .Concat(Fields.Where(field => !field.IsSecret).Select(field => field.Value.Trim())).ToList();
        return all.Count == 0
            ? text.Get("Guide_None")
            : string.Join(CultureInfo.CurrentUICulture.TextInfo.ListSeparator + " ", all);
    }

    public void Choose(GuideChoice choice, bool on)
    {
        foreach (var other in Choices.Where(other => IsSingle && other != choice))
        {
            other.IsChosen = false;
        }
        choice.IsChosen = on || IsSingle;
        Changed();
    }
}

/// <summary>Boxes beside each other. Those of the next row reach over all of these.</summary>
public sealed record GuideBoxes(params string[] Names);

/// <summary>Something that is chosen or not.</summary>
public sealed class GuideChoice : Shown
{
    private bool _isChosen;

    public GuideChoice(string title, string text = "")
    {
        Title = title;
        Text = text;
    }

    public string Title { get; }
    public string Text { get; }
    public bool HasText => Text.Length > 0;
    public bool IsRecommended { get; init; }

    public bool IsChosen
    {
        get => _isChosen;
        set
        {
            if (_isChosen != value)
            {
                _isChosen = value;
                Changed();
            }
        }
    }

    /// <summary>The user is asked for a folder when it is chosen.</summary>
    public bool TakesFolder { get; init; }

    /// <summary>The folder that the user named, or null.</summary>
    public string? Folder { get; private set; }
    public bool HasFolder => Folder is not null;

    public void Take(string folder)
    {
        Folder = folder;
        Changed();
    }
}

/// <summary>Something that is typed. What is typed as a secret is shown nowhere.</summary>
public sealed class GuideField
{
    public GuideField(string title, bool isSecret, string value = "")
    {
        Title = title;
        IsSecret = isSecret;
        Value = value;
    }

    public string Title { get; }
    public bool IsSecret { get; }
    public bool IsPlain => !IsSecret;
    public string Value { get; set; }
}

/// <summary>Something that is done once all was chosen.</summary>
public sealed class GuideTask : Shown
{
    private enum Step { Waiting, Working, Done, Failed }

    private readonly ITextSource _text;
    private readonly Func<GuideTask, Task<string?>> _work;
    private Step _step;
    private string _problem = "";

    /// <summary><paramref name="work"/> gives why it was not done, or null.</summary>
    public GuideTask(ITextSource text, string title, Func<GuideTask, Task<string?>> work)
    {
        _text = text;
        _work = work;
        Title = title;
    }

    public string Title { get; }

    /// <summary>What has to be done before, or null.</summary>
    public GuideTask? Needs { get; init; }
    public bool IsWorking => _step == Step.Working;
    public bool IsDone => _step == Step.Done;
    public bool HasFailed => _step == Step.Failed;

    /// <summary>What it says of how far it is, beside that it works.</summary>
    public string Detail { get; private set; } = "";

    public string StateText => _step switch
    {
        Step.Waiting => _text.Get("Guide_Waiting"),
        Step.Working => Detail.Length > 0 ? Detail : _text.Get("Guide_Working"),
        Step.Done => _text.Get("Guide_Done"),
        _ => AccessibleText.Notice(_text, _text.Get("Guide_Failed"), _problem),
    };

    public void Say(string detail)
    {
        Detail = detail;
        Changed();
    }

    internal async Task RunAsync()
    {
        if (Needs is { IsDone: false })
        {
            // It waits: the one that failed says why.
            return;
        }
        Detail = "";
        To(Step.Working);
        var why = await _work(this);
        _problem = why ?? "";
        To(why is null ? Step.Done : Step.Failed);
    }

    private void To(Step step)
    {
        _step = step;
        Changed();
    }
}
