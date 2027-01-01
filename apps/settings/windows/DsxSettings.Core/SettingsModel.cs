using System.Collections.ObjectModel;
using System.Globalization;
using System.Text.Json;

namespace Dsx.Settings.Core;

/// <summary>What the window shows: every installed system of every kind and what can be installed, or the
/// pages of one.</summary>
public sealed class SettingsModel : Shown
{
    private readonly ITextSource _text;
    private readonly List<Source> _sources;
    private readonly Guides _guides;
    private CancellationTokenSource? _following;
    private bool _isGuided;

    private sealed class Source
    {
        public required Kind Kind { get; init; }
        public required ISubsystem Program { get; init; }
        public required UpdateRow Update { get; init; }
        public Report? Report { get; set; }
        public ObservableCollection<InstallRow> Offers { get; } = new();
        public bool Running { get; set; }
        public string? Missing { get; set; }
    }

    public SettingsModel(ITextSource text, IEnumerable<(Kind Kind, ISubsystem Program)> programs, IKernels kernels)
    {
        _text = text;
        _guides = new Guides(text);
        Kernels = KernelKind.All.Select(kind => new KernelRow(kind, kernels, text, Fail)).ToList();
        _sources = programs.Select(one => new Source
        {
            Kind = one.Kind,
            Program = one.Program,
            Update = new UpdateRow(one.Kind, one.Program, text),
        }).ToList();
        Updates = _sources.Select(source => source.Update).ToList();
    }

    public ObservableCollection<InstanceRow> Instances { get; } = new();

    /// <summary>The systems that are being installed, or were not because of what each says.</summary>
    public ObservableCollection<InstallRow> Coming { get; } = new();
    public bool IsInstalling => Coming.Any(one => one.IsInstalling);

    /// <summary>The kinds that are no more than their kernel yet.</summary>
    public IReadOnlyList<KernelRow> Kernels { get; }

    /// <summary>Another system of DSL can be installed, one at a time.</summary>
    public bool CanInstall => !IsInstalling && Offered is not null;
    public string InstallName => AccessibleText.ItemName(_text, _text.Get("Install"), "DSL");
    public string AboutDsl => _text.Get("About_dsl");

    private Source? Offered => _sources.FirstOrDefault(source => source.Offers.Count > 0);

    /// <summary>The version of each kind, and its update.</summary>
    public IReadOnlyList<UpdateRow> Updates { get; }

    /// <summary>The system whose page is open, or null for the list.</summary>
    public InstanceRow? Open { get; private set; }

    public bool IsList => Open is null;
    public bool IsInstance => Open is not null;
    public string Title => _text.Get("List_Title");

    /// <summary>What the window is called: a system's pages say whose they are.</summary>
    public string WindowTitle => Open is { } open
        ? string.Format(CultureInfo.CurrentCulture, _text.Get("Window_Title"), open.Name)
        : _text.Get("App_Title");

    /// <summary>Whether it is known that nothing is installed.</summary>
    public bool IsEmpty => Instances.Count == 0 && Coming.Count == 0 && _sources.All(source => source.Report is not null);

    public bool IsUnreachable => _sources.Any(source => source.Report?.Unreachable == true);
    public string? Missing => _sources.Select(source => source.Missing).FirstOrDefault(why => why is not null);
    public bool IsMissing => Missing is not null;
    public bool HasNotice => HasError || IsMissing || IsUnreachable;

    /// <summary>Why the last change was not made.</summary>
    public string? Error { get; private set; }

    public bool HasError
    {
        get => Error is not null;
        set
        {
            // The bar's close button.
            if (!value && Error is not null)
            {
                Error = null;
                Changed();
            }
        }
    }

    public void Show(InstanceRow instance)
    {
        Open = instance;
        Error = null;
        Changed();
    }

    /// <summary>The guide that opens by itself now, or null: DSX's for who has no system, and never
    /// twice.</summary>
    public SetupGuide? FirstGuide()
    {
        if (_isGuided || !IsEmpty || Offered is not { Report.Guided: false })
        {
            return null;
        }
        return GuideAgain();
    }

    /// <summary>DSX's guide, as often as the user asks for it.</summary>
    public SetupGuide GuideAgain()
    {
        _isGuided = true;
        return _guides.OfDsx(Kernels, folder => NewSystem(folder), () => _ = Offered?.Program.DoAsync("guided"));
    }

    /// <summary>The guide that opens as <paramref name="instance"/> is opened for the first time, or
    /// null.</summary>
    public SetupGuide? FirstGuide(InstanceRow instance) => instance.Value.Guided ? null : GuideAgain(instance);

    public SetupGuide GuideAgain(InstanceRow instance) =>
        _guides.OfInstance(instance, SourceOf(instance).Report?.OfferedUser ?? "");

    /// <summary>The guide that installs another system, or null when there is none to install.</summary>
    public SetupGuide? NewSystem(string? folder = null) => CanInstall && Offered is { } source
        ? _guides.OfNew(source.Offers.ToList(), source.Report?.OfferedUser ?? "", folder)
        : null;

    private Source SourceOf(InstanceRow instance) => _sources.First(source => source.Kind == instance.Kind);

    /// <summary>An installation began or ended.</summary>
    private void ShowComing()
    {
        // One that is there already is let go of, whether or not its program ended yet.
        bool IsThere(InstallRow offer) =>
            Instances.Any(instance => instance.Kind == offer.Kind && instance.Value.Id == offer.Value.Id);
        var wanted = _sources.SelectMany(source => source.Offers).Concat(Coming).Distinct()
            .Where(one => one.IsListed && !IsThere(one)).ToList();
        if (!Coming.SequenceEqual(wanted))
        {
            Coming.Clear();
            wanted.ForEach(Coming.Add);
        }
        Changed();
    }

    public void Back()
    {
        Open = null;
        Error = null;
        Changed();
    }

    private void Fail(string why)
    {
        Error = why;
        Changed();
    }

    /// <summary>Follows every subsystem until <see cref="Rest"/>. One whose program ended, as it
    /// does when it is updated, is followed again by the next call: the window calls this when it
    /// is shown and each time it comes to the front.</summary>
    public void Follow()
    {
        _following ??= new CancellationTokenSource();
        foreach (var kernel in Kernels)
        {
            kernel.Look();
        }
        foreach (var source in _sources.Where(source => !source.Running))
        {
            source.Running = true;
            _ = FollowAsync(source, _following);
        }
    }

    /// <summary>Follows nothing while nobody sees the window.</summary>
    public void Rest()
    {
        _following?.Cancel();
        _following = null;
        foreach (var source in _sources)
        {
            source.Running = false;
        }
    }

    private async Task FollowAsync(Source source, CancellationTokenSource following)
    {
        var why = await source.Program.FollowAsync(line =>
        {
            if (_following == following)
            {
                source.Missing = null;
                Tell(source, line);
            }
        }, following.Token);
        if (_following == following)
        {
            source.Running = false;
            if (source.Missing != why)
            {
                source.Missing = why;
                Changed();
            }
        }
    }

    private void Tell(Source source, string line)
    {
        try
        {
            source.Report = Report.Parse(line);
        }
        catch (JsonException)
        {
            // A line that is no report changes nothing of what is shown.
            return;
        }
        source.Update.Tell(source.Report);
        source.Offers.Show(source.Report.Offered ?? Array.Empty<Offered>(), offer => offer.Id,
            offer => new InstallRow(source.Kind, source.Program, _text, ShowComing, offer));
        var all = _sources.SelectMany(one => (one.Report?.Instances ?? Array.Empty<Instance>())
            .Select(instance => (Source: one, Instance: instance))).ToList();
        // A kind's systems stand together, each kind by its own names.
        for (var i = Instances.Count - 1; i >= 0; i--)
        {
            if (!all.Any(one => Is(Instances[i], one.Source, one.Instance)))
            {
                if (Open == Instances[i])
                {
                    Open = null;
                }
                Instances.RemoveAt(i);
            }
        }
        for (var i = 0; i < all.Count; i++)
        {
            var (from, instance) = all[i];
            var row = Instances.FirstOrDefault(row => Is(row, from, instance));
            if (row is null)
            {
                Instances.Insert(i, new InstanceRow(from.Kind, from.Program, _text, Fail, from.Update, instance));
                continue;
            }
            var at = Instances.IndexOf(row);
            if (at != i)
            {
                Instances.Move(at, i);
            }
            row.Value = instance;
        }
        ShowComing();
    }

    private static bool Is(InstanceRow row, Source source, Instance instance) =>
        row.Kind == source.Kind && row.Value.Id == instance.Id;
}
